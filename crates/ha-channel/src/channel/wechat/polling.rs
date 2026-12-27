use std::sync::Arc;
use std::time::Duration;

use chrono::{TimeZone, Utc};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use ha_core::channel::types::{ChannelId, ChatType, InboundEvent, MsgContext};

use super::api::{
    GetUpdatesResponse, MessageItem, WeChatApi, WeChatMessage, MESSAGE_ITEM_TYPE_TEXT,
    MESSAGE_ITEM_TYPE_VOICE, MESSAGE_TYPE_BOT,
};
use super::{WeChatSharedState, QUOTED_TEXT_KEY};

const RETRY_DELAY: Duration = Duration::from_secs(2);
const BACKOFF_DELAY: Duration = Duration::from_secs(30);

pub(crate) async fn run_polling_loop(
    api: Arc<WeChatApi>,
    shared: Arc<WeChatSharedState>,
    account_id: String,
    inbound_tx: mpsc::Sender<InboundEvent>,
    cancel: CancellationToken,
) {
    let mut next_timeout_ms = 35_000;
    let mut consecutive_failures = 0usize;
    let mut sync_buf = shared.load_sync_buf(&account_id).unwrap_or_default();

    app_info!(
        "channel",
        "wechat::polling",
        "Started WeChat polling for account '{}'",
        account_id
    );

    loop {
        let response = tokio::select! {
            _ = cancel.cancelled() => {
                app_info!(
                    "channel",
                    "wechat::polling",
                    "WeChat polling cancelled for account '{}'",
                    account_id
                );
                break;
            }
            result = tokio::time::timeout(
                std::time::Duration::from_millis(next_timeout_ms + 15_000),
                api.get_updates(&sync_buf, Some(next_timeout_ms))
            ) => match result {
                Ok(inner) => inner,
                Err(_timeout) => {
                    app_warn!("channel", "wechat::polling", "WeChat poll timed out for '{}', reconnecting", account_id);
                    continue;
                }
            },
        };

        match response {
            Ok(resp) => {
                if let Some(timeout_ms) = resp.longpolling_timeout_ms.filter(|v| *v > 0) {
                    next_timeout_ms = timeout_ms.clamp(5_000, 60_000);
                }

                if is_api_error(&resp) {
                    consecutive_failures += 1;
                    app_warn!(
                        "channel",
                        "wechat::polling",
                        "WeChat getUpdates failed for '{}' (ret={:?} errcode={:?} errmsg={:?}, consec={})",
                        account_id,
                        resp.ret,
                        resp.errcode,
                        resp.errmsg,
                        consecutive_failures,
                    );

                    // OpenClaw types.ts 注释：errcode=-14 表示 session timeout。
                    // 但网络抖动 / sync 漂移也可能瞬时返回 -14；要求 3 次连续才
                    // 熔断（is_api_error=false 时 consecutive_failures 已重置）
                    // 否则偶发抖动会让用户整小时收不到回复。
                    if should_stop_for_expired_session(&resp) {
                        if consecutive_failures < 3 {
                            app_warn!(
                                "channel",
                                "wechat::polling",
                                "WeChat session expired marker for '{}' (consec={}); not pausing yet, retrying after backoff",
                                account_id,
                                consecutive_failures
                            );
                        } else {
                            app_warn!(
                                "channel",
                                "wechat::polling",
                                "WeChat session expired for '{}' after {} consecutive errors; pausing API calls for 1 hour",
                                account_id,
                                consecutive_failures
                            );
                            shared.pause_account(&account_id).await;
                            if sleep_or_cancel(&cancel, Duration::from_secs(3600)).await {
                                break;
                            }
                            shared.clear_pause(&account_id).await;
                            consecutive_failures = 0;
                            continue;
                        }
                    }

                    let delay = if consecutive_failures >= 3 {
                        consecutive_failures = 0;
                        BACKOFF_DELAY
                    } else {
                        RETRY_DELAY
                    };
                    if sleep_or_cancel(&cancel, delay).await {
                        break;
                    }
                    continue;
                }

                consecutive_failures = 0;

                if let Some(buf) = resp.get_updates_buf.as_deref().filter(|v| !v.is_empty()) {
                    sync_buf = buf.to_string();
                    if let Err(err) = shared.save_sync_buf(&account_id, &sync_buf) {
                        app_warn!(
                            "channel",
                            "wechat::polling",
                            "Failed to persist sync buffer for '{}': {}",
                            account_id,
                            err
                        );
                    }
                }

                for update in resp.msgs {
                    if update.message_type == Some(MESSAGE_TYPE_BOT) {
                        continue;
                    }

                    let Some(sender_id) = update.from_user_id.as_deref().filter(|v| !v.is_empty())
                    else {
                        continue;
                    };

                    if let Some(context_token) =
                        update.context_token.as_deref().filter(|v| !v.is_empty())
                    {
                        if let Err(err) = shared
                            .set_context_token(&account_id, sender_id, context_token)
                            .await
                        {
                            app_warn!(
                                "channel",
                                "wechat::polling",
                                "Failed to cache context token for '{}': {}",
                                account_id,
                                err
                            );
                        }
                    }

                    if let Some(msg) = convert_update(&account_id, update) {
                        if let Err(err) = inbound_tx.send(InboundEvent::Message(msg)).await {
                            app_error!(
                                "channel",
                                "wechat::polling",
                                "Failed to forward WeChat inbound message: {}",
                                err
                            );
                            break;
                        }
                    }
                }
            }
            Err(err) => {
                consecutive_failures += 1;
                app_warn!(
                    "channel",
                    "wechat::polling",
                    "WeChat polling error for '{}': {}",
                    account_id,
                    err
                );
                let delay = if consecutive_failures >= 3 {
                    consecutive_failures = 0;
                    BACKOFF_DELAY
                } else {
                    RETRY_DELAY
                };
                if sleep_or_cancel(&cancel, delay).await {
                    break;
                }
            }
        }
    }
}

fn convert_update(account_id: &str, update: WeChatMessage) -> Option<MsgContext> {
    let sender_id = update.from_user_id.filter(|id| !id.is_empty())?;
    let chat_id = sender_id.clone();
    let message_id = update
        .message_id
        .map(|value| value.to_string())
        .or(update.client_id)
        .unwrap_or_else(|| Uuid::new_v4().to_string());

    // Only top-level items belong to the current message. A reference is
    // context for a new turn and must never become the incoming user text.
    let text = update
        .item_list
        .iter()
        .find_map(item_text)
        .map(str::to_owned);
    let pending = super::inbound_media::parse_message_items(&update.item_list, &message_id);
    if text.is_none() && pending.is_empty() {
        return None;
    }
    let quote = update
        .item_list
        .iter()
        .filter_map(|item| item.ref_msg.as_ref()?.message_item.as_deref())
        .find_map(item_text)
        .and_then(ha_core::channel::types::bounded_quoted_text);
    let mut raw = quote
        .map(|quote| serde_json::json!({ (QUOTED_TEXT_KEY): quote }))
        .unwrap_or_default();
    crate::channel::inbound_media_common::embed_pending_refs(&mut raw, pending);

    let timestamp = update
        .create_time_ms
        .and_then(|millis| Utc.timestamp_millis_opt(millis).single())
        .unwrap_or_else(Utc::now);

    Some(MsgContext {
        channel_id: ChannelId::WeChat,
        account_id: account_id.to_string(),
        sender_id,
        sender_name: None,
        sender_username: None,
        sender_tenant_id: None,
        chat_id,
        chat_type: ChatType::Dm,
        chat_title: None,
        thread_id: None,
        message_id,
        text,
        media: Vec::new(),
        reply_to_message_id: None,
        timestamp,
        was_mentioned: false,
        raw,
    })
}

fn item_text(item: &MessageItem) -> Option<&str> {
    let text = match item.item_type {
        MESSAGE_ITEM_TYPE_TEXT => item.text_item.as_ref()?.text.as_deref(),
        MESSAGE_ITEM_TYPE_VOICE => item.voice_item.as_ref()?.text.as_deref(),
        _ => None,
    }?
    .trim();
    (!text.is_empty()).then_some(text)
}

fn is_api_error(response: &GetUpdatesResponse) -> bool {
    response.ret.unwrap_or(0) != 0 || response.errcode.unwrap_or(0) != 0
}

fn should_stop_for_expired_session(response: &GetUpdatesResponse) -> bool {
    response.ret == Some(-14) || response.errcode == Some(-14)
}

async fn sleep_or_cancel(cancel: &CancellationToken, delay: Duration) -> bool {
    tokio::select! {
        _ = cancel.cancelled() => true,
        _ = tokio::time::sleep(delay) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn inbound(items: Value) -> Option<MsgContext> {
        let payload = json!({
            "from_user_id": "wechat-user",
            "message_id": 18,
            "context_token": "test-only",
            "item_list": items
        });
        convert_update("wechat-account", serde_json::from_value(payload).unwrap())
    }

    #[test]
    fn private_setup_in_a_quote_is_omitted_without_losing_the_new_reply() {
        for text in [
            "/ha_pair test-only",
            "说明\n/ha_activate test-only",
            "ha_private_activate:fixture",
        ] {
            let message = inbound(json!([{
                "type":1, "text_item":{"text":"这条提醒是什么意思？"},
                "ref_msg":{"message_item":{"type":1, "text_item":{"text":text}}}
            }]))
            .unwrap();
            assert_eq!(message.text.as_deref(), Some("这条提醒是什么意思？"));
            assert!(crate::channel::wechat::inbound_quote(&message).is_none());
            assert!(message.raw.get(QUOTED_TEXT_KEY).is_none());
        }
    }

    #[test]
    fn quoted_reply_keeps_the_users_new_text_and_the_original_as_context() {
        let message = inbound(json!([
            {"type": 1, "ref_msg": {"message_item": {
                "type": 1, "text_item": {"text":"先准备三条新闻"}
            }}},
            {"type": 1, "text_item": {"text":"  先写两条  "}}
        ]))
        .unwrap();

        assert_eq!(message.text.as_deref(), Some("先写两条"));
        assert_eq!(
            crate::channel::wechat::inbound_quote(&message),
            Some("先准备三条新闻")
        );
        assert_eq!(message.message_id, "18");
        assert!(message.raw.get("context_token").is_none());
    }

    #[test]
    fn a_reference_alone_does_not_enter_the_dispatcher() {
        assert!(inbound(json!([{
            "type": 1, "text_item": {"text": " "},
            "ref_msg": {"message_item":{"type": 1, "text_item":{"text":"好"}}}
        }]))
        .is_none());
        assert!(inbound(json!([{
            "type": 2,
            "ref_msg": {"message_item":{"type": 2, "image_item":{
                "media":{"encrypt_query_param":"test-only", "aes_key":"test-only"}
            }}}
        }]))
        .is_none());
    }

    #[test]
    fn real_voice_and_media_stay_attached_to_the_reply() {
        let message = inbound(json!([
            {"type": 3, "voice_item": {"text": "  实际语音  "}},
            {"type": 4, "file_item": {"file_name":"notes.txt",
                "media":{"encrypt_query_param":"test-only", "aes_key":"test-only"}}},
            {"type": 1, "ref_msg":{"message_item":{
                "type": 1, "text_item":{"text":"日报第七条"}
            }}}
        ]))
        .unwrap();
        assert_eq!(message.text.as_deref(), Some("实际语音"));
        assert_eq!(
            crate::channel::wechat::inbound_quote(&message),
            Some("日报第七条")
        );
        assert!(crate::channel::inbound_media_common::has_pending_refs(
            &message
        ));
    }
}
