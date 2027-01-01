use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::api::TelegramBotApi;
use crate::channel::worker::ask_user::{
    callback_unavailable, handle_interactive_callback, CallbackFeedback, InteractiveCallbackSource,
};
use ha_core::channel::types::*;

const MEDIA_CAPTION_KEY: &str = "telegram_media_caption";

pub(crate) fn inbound_caption(msg: &MsgContext) -> Option<&str> {
    if msg.channel_id != ChannelId::Telegram {
        return None;
    }
    msg.raw.get(MEDIA_CAPTION_KEY)?.as_str()
}

/// Run the Telegram long-polling loop.
///
/// Continuously calls `getUpdates` and converts each update into a `MsgContext`,
/// sending it to the inbound channel for processing by the worker.
pub async fn run_polling_loop(
    api: Arc<TelegramBotApi>,
    account_id: String,
    bot_id: i64,
    bot_username: String,
    inbound_tx: mpsc::Sender<InboundEvent>,
    cancel: CancellationToken,
) {
    let mut offset: i32 = 0;
    let poll_timeout: u32 = 30; // seconds
    let mut consecutive_errors: u32 = 0;
    let mut consecutive_timeouts: u32 = 0;
    const MAX_CONSECUTIVE_TIMEOUTS: u32 = 10;
    let max_backoff_secs: u64 = 30;

    app_info!(
        "channel",
        "telegram::polling",
        "Polling loop started for account '{}'",
        account_id
    );

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                app_info!("channel", "telegram::polling", "Polling cancelled for account '{}'", account_id);
                break;
            }
            result = tokio::time::timeout(
                std::time::Duration::from_secs(poll_timeout as u64 + 15),
                // capabilities 声明 ChatType::Channel；getUpdates 默认不返回
                // channel_post，必须在 allowed_updates 显式声明，否则 channel
                // 帖子永远不进 inbound。
                api.get_updates(offset, poll_timeout, &["message", "edited_message", "callback_query", "channel_post"])
            ) => {
                match result {
                    Err(_timeout) => {
                        consecutive_timeouts += 1;
                        if consecutive_timeouts <= 3 || consecutive_timeouts % 10 == 0 {
                            app_warn!("channel", "telegram::polling",
                                "Poll timed out for account '{}' (timeout #{}/{}), reconnecting",
                                account_id, consecutive_timeouts, MAX_CONSECUTIVE_TIMEOUTS);
                        }
                        if consecutive_timeouts >= MAX_CONSECUTIVE_TIMEOUTS {
                            app_error!("channel", "telegram::polling",
                                "Account '{}': {} consecutive timeouts — possible network issue. Pausing 60s before retry.",
                                account_id, consecutive_timeouts);
                            tokio::select! {
                                _ = cancel.cancelled() => break,
                                _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => {}
                            }
                            consecutive_timeouts = 0;
                        }
                        continue;
                    }
                    Ok(result) => match result {
                        Ok(updates) => {
                            consecutive_errors = 0;
                            consecutive_timeouts = 0;

                            for update in updates {
                                offset = update.id.0 as i32 + 1;

                                if let Some(msg_ctx) = convert_update(&api, &update, &account_id, bot_id, &bot_username, &inbound_tx).await {
                                    if let Err(e) = inbound_tx.send(InboundEvent::Message(msg_ctx)).await {
                                        app_error!("channel", "telegram::polling", "Failed to send inbound message: {}", e);
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            consecutive_errors += 1;
                            let backoff = std::cmp::min(
                                2u64.pow(consecutive_errors.min(5)),
                                max_backoff_secs,
                            );
                            // Log first 3 errors as warn, then only every 10th to avoid spam
                            if consecutive_errors <= 3 || consecutive_errors % 10 == 0 {
                                app_warn!("channel", "telegram::polling",
                                    "Poll error (attempt {}): {}. Retrying in {}s",
                                    consecutive_errors, e, backoff);
                            } else {
                                app_debug!("channel", "telegram::polling",
                                    "Poll error (attempt {}): {}. Retrying in {}s",
                                    consecutive_errors, e, backoff);
                            }

                            tokio::select! {
                                _ = cancel.cancelled() => break,
                                _ = tokio::time::sleep(std::time::Duration::from_secs(backoff)) => {}
                            }
                        }
                    }
                }
            }
        }
    }

    app_info!(
        "channel",
        "telegram::polling",
        "Polling loop stopped for account '{}'",
        account_id
    );
}

/// Convert a teloxide Update into our MsgContext.
/// Returns None if the update doesn't contain a processable message.
///
/// `inbound_tx` is threaded through for the `slash:` callback branch so the
/// shared [`crate::channel::worker::slash_callback::inject_slash_callback`]
/// helper can synthesize `MsgContext` and forward it asynchronously, matching
/// the path taken by Feishu / Discord / Slack / QQ Bot / LINE / Google Chat.
async fn convert_update(
    api: &TelegramBotApi,
    update: &teloxide::types::Update,
    account_id: &str,
    bot_id: i64,
    bot_username: &str,
    inbound_tx: &mpsc::Sender<InboundEvent>,
) -> Option<MsgContext> {
    use teloxide::types::UpdateKind;

    match &update.kind {
        UpdateKind::Message(msg) => convert_message(msg, account_id, bot_id, bot_username).await,
        UpdateKind::EditedMessage(msg) => {
            convert_message(msg, account_id, bot_id, bot_username).await
        }
        // Telegram broadcast channel (ChatType::Channel) post —— polling
        // allowed_updates 中已声明，必须在 convert 端配套，否则更新被静默丢弃
        UpdateKind::ChannelPost(msg) => {
            convert_message(msg, account_id, bot_id, bot_username).await
        }
        UpdateKind::EditedChannelPost(msg) => {
            convert_message(msg, account_id, bot_id, bot_username).await
        }
        UpdateKind::CallbackQuery(cb) => {
            if let Some(data) = cb.data.as_deref() {
                if let Some(rest) = data.strip_prefix("slash:") {
                    let sent =
                        inject_slash_callback_from_query(cb, account_id, rest, inbound_tx).await;
                    answer_query(api, cb, (!sent).then(callback_unavailable)).await;
                } else if crate::channel::worker::approval::is_approval_callback(data)
                    || crate::channel::worker::ask_user::is_ask_user_callback(data)
                {
                    let source = cb
                        .message
                        .as_ref()
                        .and_then(|m| m.regular_message())
                        .map(|msg| {
                            InteractiveCallbackSource::new(
                                ChannelId::Telegram,
                                account_id,
                                msg.chat.id.0.to_string(),
                                msg.thread_id.map(|tid| tid.to_string()).as_deref(),
                            )
                            .with_sender(cb.from.id.0.to_string())
                        });
                    let result =
                        handle_interactive_callback(data, source, "telegram::polling").await;
                    present_callback(api, cb, result).await;
                }
            }
            None
        }
        _ => None,
    }
}

async fn convert_message(
    msg: &teloxide::types::Message,
    account_id: &str,
    bot_id: i64,
    bot_username: &str,
) -> Option<MsgContext> {
    let caption = msg.caption();
    // Check before the caption becomes part of a deferred-media payload.
    if [msg.text(), caption]
        .into_iter()
        .flatten()
        .any(ha_core::personal_assistant_im::contains_setup_material)
    {
        return None;
    }
    // Broadcast channel post 通常没有 msg.from（频道身份发的，无个人 sender），
    // 普通 group/dm 必有 from。from 缺失时用 chat.id 作 sender_id（与频道
    // 等价），sender_name 取 chat.title。bot 自己发的消息仍只能靠 from.id 过滤。
    let from = msg.from.as_ref();

    if let Some(f) = from {
        if f.id.0 as i64 == bot_id {
            return None;
        }
    }

    // Determine chat type
    let chat_type = match msg.chat.kind {
        teloxide::types::ChatKind::Private(_) => ChatType::Dm,
        teloxide::types::ChatKind::Public(ref public) => match public.kind {
            teloxide::types::PublicChatKind::Supergroup(ref sg) => {
                if sg.is_forum {
                    ChatType::Forum
                } else {
                    ChatType::Group
                }
            }
            teloxide::types::PublicChatKind::Group => ChatType::Group,
            teloxide::types::PublicChatKind::Channel(_) => ChatType::Channel,
        },
    };

    // Check if bot was mentioned or replied to (for groups).
    // Instead of filtering here, we pass the flag downstream so the worker
    // can decide based on per-group `requireMention` configuration.
    let was_mentioned = match chat_type {
        ChatType::Dm => true, // DMs are always "addressed"
        ChatType::Group | ChatType::Forum | ChatType::Channel => {
            is_bot_addressed(msg, bot_id, bot_username)
        }
    };

    // Extract text
    let text = msg.text().map(|t| t.to_string());

    let pending_media = super::inbound_media::parse_message_media(msg);
    let had_media = !pending_media.is_empty();

    // Skip if no text and no media
    if text.is_none() && !had_media {
        return None;
    }

    // Thread ID for forum topics
    let thread_id = msg.thread_id.map(|tid| tid.to_string());

    // Reply-to message ID
    let reply_to = msg.reply_to_message().map(|r| r.id.0.to_string());

    // sender_id / sender_name fallback：channel_post 没有 from，用 chat.id +
    // chat.title 等价表达"频道身份"。普通群/私聊有 from 时用 from.id +
    // first_name (+ last_name)
    let (sender_id, sender_name, sender_username) = match from {
        Some(f) => {
            let mut name = f.first_name.clone();
            if let Some(ref last) = f.last_name {
                name.push(' ');
                name.push_str(last);
            }
            (f.id.0.to_string(), Some(name), f.username.clone())
        }
        None => (
            msg.chat.id.0.to_string(),
            msg.chat.title().map(|t| t.to_string()),
            None,
        ),
    };

    let mut raw = serde_json::json!({ "update_id": 0 }); // minimal raw payload
    if had_media {
        if let Some(caption) = caption.filter(|caption| !caption.trim().is_empty()) {
            // A caption accompanies the attachment. Keep it out of `text`,
            // which is also used for control messages such as approvals.
            raw[MEDIA_CAPTION_KEY] = serde_json::Value::String(caption.to_string());
        }
    }
    crate::channel::inbound_media_common::embed_pending_refs(&mut raw, pending_media);

    Some(MsgContext {
        channel_id: ChannelId::Telegram,
        account_id: account_id.to_string(),
        sender_id,
        sender_name,
        sender_username,
        sender_tenant_id: None,
        chat_id: msg.chat.id.0.to_string(),
        chat_type,
        chat_title: msg.chat.title().map(|t| t.to_string()),
        thread_id,
        message_id: msg.id.0.to_string(),
        text,
        media: Vec::new(),
        reply_to_message_id: reply_to,
        timestamp: msg.date,
        was_mentioned,
        raw,
    })
}

async fn answer_query(
    api: &TelegramBotApi,
    cb: &teloxide::types::CallbackQuery,
    label: Option<&str>,
) {
    if let Err(e) = api.answer_callback_query(&cb.id.0, label).await {
        app_warn!(
            "channel",
            "telegram::polling",
            "Failed to acknowledge button: {}",
            e
        );
    }
}

/// Acknowledge every click, but retire the original keyboard only after the
/// source-bound request was actually resolved. A stale click must not edit it.
pub(super) async fn present_callback(
    api: &TelegramBotApi,
    cb: &teloxide::types::CallbackQuery,
    result: anyhow::Result<CallbackFeedback>,
) {
    let Ok(feedback) = result else {
        app_warn!(
            "channel",
            "telegram::polling",
            "Button action was not applied"
        );
        answer_query(api, cb, Some(callback_unavailable())).await;
        return;
    };
    answer_query(api, cb, Some(feedback.label())).await;
    if let CallbackFeedback::Resolved { label, detail } = feedback {
        if let Some(msg) = cb.message.as_ref().and_then(|m| m.regular_message()) {
            // Approval callbacks retain their original prompt. Questions use
            // the bounded receipt containing only previously displayed labels.
            let text = if detail.is_empty() {
                format!("{}\n\n{label}", msg.text().unwrap_or_default())
            } else {
                format!("{label}\n\n{detail}")
            };
            if let Err(e) = api.finish_interaction(msg.chat.id.0, msg.id.0, &text).await {
                app_warn!(
                    "channel",
                    "telegram::polling",
                    "Failed to update resolved prompt: {}",
                    e
                );
            }
        }
    }
}

/// Re-inject a `slash:<cmd> <arg>` Telegram CallbackQuery as a synthetic
/// inbound `/cmd arg` via the shared helper, so all 7 button-capable channels
/// share one synthesis path. Telegram is one of the few channels that can
/// derive `chat_type` directly from the teloxide `Message` envelope (no
/// channel_db lookup needed) — but the helper signature accepts that loss
/// gracefully (DB lookup falls back to whatever `Message` would have given
/// us, then `Dm`).
async fn inject_slash_callback_from_query(
    cb: &teloxide::types::CallbackQuery,
    account_id: &str,
    rest: &str,
    inbound_tx: &mpsc::Sender<InboundEvent>,
) -> bool {
    let Some(msg) = cb.message.as_ref().and_then(|m| m.regular_message()) else {
        app_warn!(
            "channel",
            "telegram::polling",
            "[{}] slash callback dropped: callback has no regular message",
            account_id
        );
        return false;
    };

    let chat_id = msg.chat.id.0.to_string();
    let thread_id = msg.thread_id.map(|tid| tid.to_string());
    let sender_id = cb.from.id.0.to_string();
    let message_id = msg.id.0.to_string();

    crate::channel::worker::slash_callback::inject_slash_callback(
        ChannelId::Telegram,
        account_id,
        &chat_id,
        thread_id.as_deref(),
        &sender_id,
        &message_id,
        rest,
        inbound_tx,
        "telegram::polling",
    )
    .await
}

/// Check if the bot is addressed in a group message.
///
/// Returns true if:
/// - The message is a reply to the bot's message
/// - Telegram marked @bot_username in the message text or media caption
/// - The message text starts with a / command
fn is_bot_addressed(msg: &teloxide::types::Message, bot_id: i64, bot_username: &str) -> bool {
    // Reply to bot's message
    if let Some(reply) = msg.reply_to_message() {
        if let Some(from) = reply.from.as_ref() {
            if from.id.0 as i64 == bot_id {
                return true;
            }
        }
    }

    // Commands are accepted only as message text. A caption belongs to the
    // attachment, even when it starts with a slash.
    if msg.text().is_some_and(|text| text.starts_with('/')) {
        return true;
    }
    if bot_username.is_empty() {
        return false;
    }
    let Some((text, entities)) = msg
        .text()
        .zip(msg.entities())
        .or_else(|| msg.caption().zip(msg.caption_entities()))
    else {
        return false;
    };
    let mention = format!("@{bot_username}");
    // Retain the plain-text fallback for older gateways without annotations.
    // Captions require an actual mention entity, never a substring match.
    if entities.is_empty() && msg.text().is_some() {
        return text
            .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_' && ch != '@')
            .any(|token| token.eq_ignore_ascii_case(&mention));
    }

    // Telegram offsets are UTF-16 code units. A broken range (including one
    // inside an emoji) must not panic or count as addressing the bot.
    let units: Vec<_> = text.encode_utf16().collect();
    entities.iter().any(|entity| {
        if !matches!(entity.kind, teloxide::types::MessageEntityKind::Mention)
            || entity.length != mention.len()
        {
            return false;
        }
        units
            .get(entity.offset..)
            .and_then(|tail| {
                // Reject a broken entity that ends partway through a longer username.
                if tail.get(entity.length).is_some_and(|&next| {
                    char::from_u32(u32::from(next))
                        .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                }) {
                    return None;
                }
                tail.get(..entity.length)
            })
            .and_then(|part| String::from_utf16(part).ok())
            .is_some_and(|name| name.eq_ignore_ascii_case(&mention))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn button_click(data: &str) -> teloxide::types::CallbackQuery {
        serde_json::from_value(serde_json::json!({
            "id": "query-1", "data": data, "chat_instance": "instance",
            "from": {"id": 42, "is_bot": false, "first_name": "Owner"},
            "message": {
                "message_id": 10, "date": 1700000000, "text": "Choose",
                "chat": {"id": -100123, "type": "supergroup", "title": "Group", "is_forum": true},
                "message_thread_id": 42, "is_topic_message": true
            }
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn work_bot_keeps_a_forum_attachment_and_advances_past_a_mixed_batch() {
        use serde_json::json;
        use std::time::Duration;
        use wiremock::matchers::{body_partial_json, method, path_regex};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let chat = json!({"id": -100123, "type": "supergroup", "title": "Team", "is_forum": true});
        let sender = json!({"id": 42, "is_bot": false, "first_name": "Owner"});
        let photo = json!({
            "message_id": 10, "date": 1700000000, "chat": chat, "from": sender,
            "message_thread_id": 42, "is_topic_message": true,
            "caption": "📷 @hope_bot 08:00",
            "caption_entities": [
                {"type":"mention", "offset":3, "length":9},
                {"type":"future_format", "offset":13, "length":5}
            ],
            "photo": [{"file_id":"photo", "file_unique_id":"p", "width":32, "height":32}]
        });
        Mock::given(method("POST"))
            .and(path_regex("(?i)/getUpdates$"))
            .and(body_partial_json(json!({"offset": 0})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "ok": true, "result": [
                    {"update_id": 21, "message": photo},
                    {"message": photo},
                    {"update_id": 22, "future_event": {"message": photo}}
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let next = Mock::given(method("POST"))
            .and(path_regex("(?i)/getUpdates$"))
            .and(body_partial_json(json!({"offset": 23})))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(10)))
            .expect(1)
            .mount_as_scoped(&server)
            .await;

        let (tx, mut rx) = mpsc::channel(4);
        let cancel = CancellationToken::new();
        let worker = tokio::spawn(run_polling_loop(
            Arc::new(TelegramBotApi::isolated(&server)),
            "work-bot".into(),
            99,
            "hope_bot".into(),
            tx,
            cancel.clone(),
        ));
        let event = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let InboundEvent::Message(msg) = event else {
            panic!("expected the forum message");
        };
        assert_eq!(msg.chat_type, ChatType::Forum);
        assert_eq!(msg.account_id, "work-bot");
        assert_eq!(msg.chat_id, "-100123");
        assert_eq!(msg.sender_id, "42");
        assert_eq!(msg.thread_id.as_deref(), Some("42"));
        assert!(msg.was_mentioned);
        assert_eq!(inbound_caption(&msg), Some("📷 @hope_bot 08:00"));
        assert!(msg.text.is_none());
        assert!(crate::channel::inbound_media_common::has_pending_refs(&msg));

        tokio::time::timeout(Duration::from_secs(3), next.wait_until_satisfied())
            .await
            .unwrap();
        cancel.cancel();
        worker.await.unwrap();
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn localized_callbacks_only_retire_completed_keyboards_and_ack_slash_commands() {
        use serde_json::{json, Value};
        use wiremock::matchers::{method, path_regex};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        for (method_name, count, result) in [
            ("answerCallbackQuery", 5, json!(true)),
            (
                "editMessageText",
                2,
                json!({
                    "message_id": 10, "date": 1700000000, "text": "Done",
                    "chat": {"id": -100123, "type": "supergroup", "title": "Group"}
                }),
            ),
        ] {
            Mock::given(method("POST"))
                .and(path_regex(format!("(?i)/{method_name}$")))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(json!({"ok": true, "result": result})),
                )
                .expect(count)
                .mount(&server)
                .await;
        }
        let api = TelegramBotApi::isolated(&server);
        let cb = button_click("ask_user:example:c");
        present_callback(&api, &cb, Ok(CallbackFeedback::Pending("✓ 已选择"))).await;
        present_callback(
            &api,
            &cb,
            Ok(CallbackFeedback::Resolved {
                label: "✅ 已回答",
                detail: "先写哪版？\n✓ 先写 6 条".into(),
            }),
        )
        .await;
        present_callback(
            &api,
            &cb,
            Ok(CallbackFeedback::Resolved {
                label: "❌ 已取消",
                detail: "先写哪版？".into(),
            }),
        )
        .await;

        let (tx, mut rx) = mpsc::channel(2);
        for data in ["approval:private-id:deny", "slash:think high"] {
            let update = teloxide::types::Update {
                id: teloxide::types::UpdateId(1),
                kind: teloxide::types::UpdateKind::CallbackQuery(button_click(data)),
            };
            assert!(
                convert_update(&api, &update, "account", 100, "hope_bot", &tx)
                    .await
                    .is_none()
            );
        }
        let InboundEvent::Message(msg) = rx.try_recv().unwrap() else {
            panic!("missing command")
        };
        assert_eq!(msg.thread_id.as_deref(), Some("42"));
        assert_eq!(msg.text.as_deref(), Some("/think high"));
        assert!(rx.try_recv().is_err());

        let requests = server.received_requests().await.unwrap();
        let bodies: Vec<Value> = requests
            .iter()
            .map(|req| req.body_json().unwrap())
            .collect();
        assert_eq!(bodies.len(), 7);
        assert_eq!(bodies[0]["text"], "✓ 已选择");
        assert_eq!(bodies[2]["text"], "✅ 已回答\n\n先写哪版？\n✓ 先写 6 条");
        assert_eq!(bodies[4]["text"], "❌ 已取消\n\n先写哪版？");
        for body in [&bodies[2], &bodies[4]] {
            assert_eq!(body["chat_id"], -100123);
            assert_eq!(body["message_id"], 10);
            assert_eq!(body["reply_markup"]["inline_keyboard"], json!([]));
            assert_eq!(body["link_preview_options"]["is_disabled"], true);
        }
        assert_eq!(bodies[5]["text"], callback_unavailable());
        assert_eq!(bodies[6]["callback_query_id"], "query-1");
        assert!(!format!("{bodies:?}").contains("private-id"));
    }

    fn photo_message(caption: &str) -> teloxide::types::Message {
        serde_json::from_value(serde_json::json!({
            "message_id": 10, "date": 1700000000,
            "chat":{"id":42, "type":"private", "first_name":"Owner"},
            "from":{"id":42, "is_bot":false, "first_name":"Owner"},
            "photo":[{"file_id":"photo-id", "file_unique_id":"unique-id", "width":32, "height":32}],
            "caption":caption
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn inbound_media_caption_is_retained_separately_from_control_text() {
        let message = photo_message("用图里的内容写一段说明");
        let inbound = convert_message(&message, "telegram-account", 100, "hope_bot")
            .await
            .unwrap();
        assert_eq!(inbound_caption(&inbound), Some("用图里的内容写一段说明"));
        assert!(inbound.text.is_none());
        assert!(crate::channel::inbound_media_common::has_pending_refs(
            &inbound
        ));
    }

    #[tokio::test]
    async fn private_setup_pasted_into_media_cannot_enter_a_work_turn() {
        for caption in [
            "说明\n/ha_activate test-only",
            "ha_private_activate:fixture",
            "@hope_bot /ha_pair@my_bot test-only",
        ] {
            assert!(
                convert_message(&photo_message(caption), "telegram-account", 100, "hope_bot")
                    .await
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn work_bot_ignores_a_caption_with_a_private_assistant_pairing_command() {
        let pairing_prefix = ha_core::personal_assistant_im::PAIR_COMMAND;
        let message = photo_message(&format!("  {pairing_prefix}test-only"));
        assert!(
            convert_message(&message, "telegram-account", 100, "hope_bot")
                .await
                .is_none()
        );
        let addressed = group_photo(
            &format!("@hope_bot {pairing_prefix}test-only"),
            serde_json::json!([{"type":"mention", "offset":0, "length":9}]),
        );
        assert!(
            convert_message(&addressed, "telegram-account", 100, "hope_bot")
                .await
                .is_none()
        );
    }

    fn group_photo(caption: &str, entities: serde_json::Value) -> teloxide::types::Message {
        serde_json::from_value(serde_json::json!({
            "message_id": 10, "date": 1700000000,
            "chat":{"id":-100123, "type":"supergroup", "title":"Group", "is_forum":true},
            "message_thread_id": 42, "is_topic_message":true,
            "from":{"id":42, "is_bot":false, "first_name":"Owner"},
            "photo":[{"file_id":"photo-id", "file_unique_id":"unique-id", "width":32, "height":32}],
            "caption":caption, "caption_entities":entities
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn group_caption_mention_uses_utf16_and_keeps_the_topic_and_caption() {
        let caption = "📷 看看 @Hope_Bot 这张图";
        let message = group_photo(
            caption,
            serde_json::json!([{"type":"mention", "offset":6, "length":9}]),
        );
        let inbound = convert_message(&message, "telegram-account", 100, "hope_bot")
            .await
            .unwrap();
        assert!(inbound.was_mentioned);
        assert_eq!(inbound.chat_type, ChatType::Forum);
        assert_eq!(inbound.thread_id.as_deref(), Some("42"));
        assert_eq!(inbound_caption(&inbound), Some(caption));
        assert!(inbound.text.is_none());
        assert!(crate::channel::inbound_media_common::has_pending_refs(
            &inbound
        ));
    }

    #[test]
    fn group_text_preserves_commands_and_exact_legacy_mentions() {
        for (text, expected) in [
            ("/help", true),
            ("请 @Hope_Bot 看看", true),
            ("@hope_bot2", false),
            ("mail@hope_bot", false),
        ] {
            let message = serde_json::from_value(serde_json::json!({
                "message_id": 10, "date": 1700000000,
                "chat": {"id": -100123, "type": "group", "title": "Group"},
                "text": text
            }))
            .unwrap();
            assert_eq!(is_bot_addressed(&message, 100, "hope_bot"), expected);
        }
    }

    #[test]
    fn group_caption_requires_a_real_mention_of_this_bot() {
        use serde_json::json;

        for (caption, entities) in [
            ("/stop", json!([])),
            (
                "@hope_bot",
                json!([{"type":"code", "offset":0, "length":9}]),
            ),
            (
                "@hope_bot2",
                json!([{"type":"mention", "offset":0, "length":10}]),
            ),
            (
                "@hope_bot2",
                json!([{"type":"mention", "offset":0, "length":9}]),
            ),
            (
                "@otherbot",
                json!([{"type":"mention", "offset":0, "length":9}]),
            ),
            (
                "📷@hope_bot",
                json!([{"type":"mention", "offset":1, "length":9}]),
            ),
            (
                "@hope_bot",
                json!([{"type":"mention", "offset":9000, "length":9}]),
            ),
        ] {
            let message = group_photo(caption, entities);
            assert!(!is_bot_addressed(&message, 100, "hope_bot"));
        }
    }
}
