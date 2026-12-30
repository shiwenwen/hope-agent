use anyhow::Result;
use ha_core::personal_assistant_im::{
    AssistantImError, TelegramInput, TelegramInputKind, ACTIVATE_PREFIX, MAX_MESSAGE_BYTES,
    MAX_REPLY_CHARS, PAIR_COMMAND,
};
use teloxide::prelude::*;
use teloxide::types::{
    ChatId, ChatKind, InlineKeyboardButton, InlineKeyboardMarkup, LinkPreviewOptions, Message,
    MessageKind, Update, UpdateKind,
};

use crate::channel::telegram::api::TelegramBotApi;

/// Reuses the platform SDK and HTTP boundary, but has no ordinary account,
/// command parser, attachment processor, callback resolver or shared bus.
pub(super) struct TelegramClient {
    api: TelegramBotApi,
    pub bot_id: i64,
    pub username: String,
}

impl TelegramClient {
    pub async fn connect(token: &str) -> Result<Self> {
        let proxy = ha_core::provider::active_custom_proxy_url();
        Self::connect_with_proxy(token, proxy.as_deref()).await
    }

    pub async fn connect_with_proxy(token: &str, proxy: Option<&str>) -> Result<Self> {
        // Identity verification always uses the canonical platform namespace.
        // A custom API root cannot create a second identity for the same bot.
        let api = TelegramBotApi::new(token, proxy, None)
            .await
            .map_err(|_| AssistantImError::Unavailable)?;
        let me = api
            .get_me()
            .await
            .map_err(|_| AssistantImError::Unavailable)?;
        let bot_id = i64::try_from(me.id.0).map_err(|_| AssistantImError::InvalidInput)?;
        let username = me.username().to_owned();
        Ok(Self {
            api,
            bot_id,
            username,
        })
    }

    pub async fn updates(&self, offset: i64) -> Result<Vec<Update>> {
        let offset = i32::try_from(offset).map_err(|_| AssistantImError::InvalidInput)?;
        self.api
            .get_updates(offset, 20, &["message", "callback_query"])
            .await
            .map_err(|_| AssistantImError::Unavailable.into())
    }

    pub async fn acknowledge_activation(&self, update: &Update) {
        if let UpdateKind::CallbackQuery(callback) = &update.kind {
            let _ = self
                .api
                .answer_callback_query(&callback.id.0, Some("已启用个人助手"))
                .await;
        }
    }

    /// The raw Bot has no throttle queue or application retry. All destination
    /// scheduling and the non-replay marker precede this one mutation.
    pub async fn send(&self, chat_id: i64, text: &str, activation: Option<&str>) -> Result<i64> {
        if chat_id <= 0 || text.is_empty() || text.chars().count() > MAX_REPLY_CHARS {
            return Err(AssistantImError::InvalidInput.into());
        }
        let mut request = self
            .api
            .bot()
            .send_message(ChatId(chat_id), text)
            .link_preview_options(LinkPreviewOptions {
                is_disabled: true,
                url: None,
                prefer_small_media: false,
                prefer_large_media: false,
                show_above_text: false,
            });
        if let Some(callback) = activation {
            if !callback.starts_with(ACTIVATE_PREFIX) || callback.len() > 64 {
                return Err(AssistantImError::InvalidInput.into());
            }
            request = request.reply_markup(InlineKeyboardMarkup::new(vec![vec![
                InlineKeyboardButton::callback("启用", callback),
            ]]));
        }
        let message = request.await.map_err(|_| AssistantImError::Unavailable)?;
        Ok(i64::from(message.id.0))
    }
}

fn private_message(message: &Message) -> bool {
    matches!(message.chat.kind, ChatKind::Private(_))
        && message.thread_id.is_none()
        && message.sender_chat.is_none()
        && message.via_bot.is_none()
        && message.sender_business_bot.is_none()
        && matches!(&message.kind, MessageKind::Common(common)
            if common.business_connection_id.is_none() && !common.is_from_offline)
        && message.forward_origin().is_none()
}

/// Invalid/unsupported updates still return their event ID so the ledger can
/// durably consume them without retaining their body or touching the model.
pub(super) fn decode(update: &Update, bot_id: i64) -> TelegramInput {
    let mut result = TelegramInput {
        update_id: i64::from(update.id.0),
        sent_at: None,
        user_id: 0,
        chat_id: 0,
        kind: TelegramInputKind::Ignore,
    };
    match &update.kind {
        UpdateKind::Message(message) if private_message(message) => {
            let Some(sender) = message.from.as_ref().filter(|sender| !sender.is_bot) else {
                return result;
            };
            let Some(text) = message
                .text()
                .filter(|text| text.len() <= MAX_MESSAGE_BYTES)
            else {
                return result;
            };
            let Ok(user_id) = i64::try_from(sender.id.0) else {
                return result;
            };
            result.user_id = user_id;
            result.sent_at = Some(message.date.timestamp());
            result.chat_id = message.chat.id.0;
            result.kind = match text.strip_prefix(PAIR_COMMAND) {
                Some(code) => TelegramInputKind::PairCode(code.trim().to_owned()),
                None if ha_core::personal_assistant_im::contains_setup_material(text) => {
                    TelegramInputKind::Ignore
                }
                None => match message.reply_to_message() {
                    Some(parent) => TelegramInputKind::Reply {
                        message_id: i64::from(message.id.0),
                        reply_to_message_id: i64::from(parent.id.0),
                        text: text.to_owned(),
                    },
                    None => TelegramInputKind::Message(text.to_owned()),
                },
            };
        }
        UpdateKind::CallbackQuery(callback) if !callback.from.is_bot => {
            let Some(message) = callback
                .message
                .as_ref()
                .and_then(|message| message.regular_message())
            else {
                return result;
            };
            let own_message = message.from.as_ref().is_some_and(|sender| {
                sender.is_bot && i64::try_from(sender.id.0).ok() == Some(bot_id)
            });
            if !private_message(message) || !own_message {
                return result;
            }
            let Some(token) = callback
                .data
                .as_deref()
                .and_then(|data| data.strip_prefix(ACTIVATE_PREFIX))
            else {
                return result;
            };
            let Ok(user_id) = i64::try_from(callback.from.id.0) else {
                return result;
            };
            result.user_id = user_id;
            result.chat_id = message.chat.id.0;
            result.kind = TelegramInputKind::Activate(token.to_owned());
        }
        // Edited messages and ordinary IM callback payloads never dispatch.
        _ => {}
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn wire_update(value: Value) -> Update {
        // Match teloxide's HTTP response parser. UpdateKind's borrowed-key
        // visitor falls back to Error for serde_json::from_value owned maps.
        let update: Update = serde_json::from_str(&value.to_string()).unwrap();
        assert!(
            !matches!(&update.kind, UpdateKind::Error(_)),
            "fixture must parse as a platform update"
        );
        update
    }

    fn private_update() -> Value {
        json!({"update_id": 20, "message": {
            "message_id": 8, "date": 1700000000,
            "chat": {"id": 42, "type": "private", "first_name": "Owner"},
            "from": {"id": 42, "is_bot": false, "first_name": "Owner"},
            "text": "check progress"
        }})
    }

    #[tokio::test]
    async fn dedicated_bot_keeps_the_private_reply_and_still_ignores_other_sources() {
        use wiremock::matchers::{body_partial_json, method, path_regex};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let mut reply = private_update();
        reply["message"]["entities"] = json!([{"type":"future_format", "offset":0, "length":5}]);
        reply["message"]["reply_to_message"] = json!({
            "message_id": 7, "date": 1699999999, "text": "What should I check?",
            "chat": {"id": 42, "type": "private", "first_name": "Owner"},
            "from": {"id": 99, "is_bot": true, "first_name": "Bot"}
        });
        let mut group = reply.clone();
        group["update_id"] = json!(21);
        group["message"]["chat"] = json!({"id": -7, "type": "group", "title": "Team"});
        let mut forwarded = reply.clone();
        forwarded["update_id"] = json!(22);
        forwarded["message"]["forward_origin"] =
            json!({"type": "hidden_user", "date": 1700000000, "sender_user_name": "Owner"});
        Mock::given(method("POST"))
            .and(path_regex("(?i)/getUpdates$"))
            .and(body_partial_json(
                json!({"offset": 20, "allowed_updates": ["message", "callback_query"]}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "ok": true, "result": [reply, {"message": "invalid"}, group, forwarded]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let client = TelegramClient {
            api: TelegramBotApi::isolated(&server),
            bot_id: 99,
            username: "private_bot".into(),
        };
        let updates = client.updates(20).await.unwrap();
        let [reply, group, forwarded] = updates.as_slice() else {
            panic!("expected all three numbered updates");
        };
        let input = decode(reply, client.bot_id);
        assert_eq!(
            (input.update_id, input.user_id, input.chat_id),
            (20, 42, 42)
        );
        assert!(matches!(
            input.kind,
            TelegramInputKind::Reply { message_id: 8, reply_to_message_id: 7, text }
                if text == "check progress"
        ));
        for update in [group, forwarded] {
            assert!(matches!(
                decode(update, client.bot_id).kind,
                TelegramInputKind::Ignore
            ));
        }
    }

    #[test]
    fn raw_boundary_rejects_groups_edits_bots_and_forwards() {
        let direct = wire_update(private_update());
        assert!(matches!(
            decode(&direct, 99).kind,
            TelegramInputKind::Message(_)
        ));
        let mut invalid = Vec::new();
        let mut group = private_update();
        group["message"]["chat"] = json!({"id": -7, "type": "group", "title": "Team"});
        invalid.push(group);
        let mut bot = private_update();
        bot["message"]["from"]["is_bot"] = json!(true);
        invalid.push(bot);
        let mut forwarded = private_update();
        forwarded["message"]["forward_origin"] = json!({
            "type": "hidden_user", "date": 1700000000, "sender_user_name": "Owner"
        });
        invalid.push(forwarded);
        let mut edited = private_update();
        edited["edited_message"] = edited.as_object_mut().unwrap().remove("message").unwrap();
        invalid.push(edited);
        for raw in invalid {
            let update = wire_update(raw);
            assert!(matches!(
                decode(&update, 99).kind,
                TelegramInputKind::Ignore
            ));
        }
    }

    #[test]
    fn private_setup_pastes_are_not_ordinary_telegram_replies() {
        let mut payload = private_update();
        payload["message"]["text"] = json!("/ha_pair test-only");
        assert!(matches!(
            decode(&wire_update(payload.clone()), 99).kind,
            TelegramInputKind::PairCode(_)
        ));
        for text in [
            "note\n/ha_pair test-only",
            "/ha_activate test-only",
            "ha_private_activate:fixture",
        ] {
            payload["message"]["text"] = json!(text);
            assert!(matches!(
                decode(&wire_update(payload.clone()), 99).kind,
                TelegramInputKind::Ignore
            ));
        }
    }

    #[test]
    fn ordinary_approval_callback_has_no_personal_assistant_action() {
        let mut payload = json!({
            "update_id": 21,
            "callback_query": {
                "id": "callback", "chat_instance": "chat-instance", "data": "approve:old",
                "from": {"id": 42, "is_bot": false, "first_name": "Owner"},
                "message": {
                    "message_id": 9, "date": 1700000000,
                    "chat": {"id": 42, "type": "private", "first_name": "Owner"},
                    "from": {"id": 99, "is_bot": true, "first_name": "Bot"},
                    "text": "old command"
                }
            }
        });
        let callback = wire_update(payload.clone());
        assert!(matches!(&callback.kind, UpdateKind::CallbackQuery(_)));
        assert!(matches!(
            decode(&callback, 99).kind,
            TelegramInputKind::Ignore
        ));
        payload["callback_query"]["data"] = json!(format!("{ACTIVATE_PREFIX}test-nonce"));
        let activation = wire_update(payload);
        assert!(
            matches!(decode(&activation,99).kind,TelegramInputKind::Activate(value) if value == "test-nonce")
        );
        assert!(matches!(
            decode(&activation, 100).kind,
            TelegramInputKind::Ignore
        ));
    }
}

#[cfg(test)]
mod attention_transport_tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn attention_sends_one_plain_bounded_message_without_preview_or_retry() {
        let dir = tempfile::tempdir().unwrap();
        ha_core::test_support::with_env_vars_async(&[("HA_DATA_DIR",dir.path())],||async{
            ha_core::config::replace_cache_for_test(Default::default());
            let mut config=(*ha_core::config::cached_config()).clone();
            config.ssrf.trusted_hosts=vec!["127.0.0.1".into()];
            ha_core::config::replace_cache_for_test(config);
            for accepted in [true,false] {
                let server=MockServer::start().await;
                let response=if accepted {ResponseTemplate::new(200).set_body_json(json!({"ok":true,"result":{"message_id":17,"date":1700000000,"chat":{"id":42,"type":"private","first_name":"Owner"},"text":"result"}}))}
                    else{ResponseTemplate::new(429).set_body_json(json!({"ok":false,"error_code":429,"description":"Too Many Requests","parameters":{"retry_after":1}}))};
                Mock::given(method("POST")).respond_with(response).expect(1).mount(&server).await;
                let api=TelegramBotApi::new("100:isolated-test-token",None,Some(&server.uri())).await.unwrap();
                let client=TelegramClient{api,bot_id:100,username:"test_bot".into()};
                let text="1. 已准备方案 A；详情留在 Hope。 https://example.invalid/source";
                let result=client.send(42,text,None).await;
                if accepted {assert_eq!(result.unwrap(),17);}else{assert!(result.is_err());}
                let requests=server.received_requests().await.unwrap();assert_eq!(requests.len(),1);
                let body:serde_json::Value=serde_json::from_slice(&requests[0].body).unwrap();
                assert_eq!(body["text"],text);assert_eq!(body["chat_id"],42);
                assert_eq!(body["link_preview_options"]["is_disabled"],true);
                assert!(body.get("parse_mode").is_none());assert!(body.get("reply_markup").is_none());
            }
            ha_core::config::replace_cache_for_test(Default::default());
        }).await;
    }

    #[test]
    fn reply_decoder_carries_only_fresh_text_and_host_message_ids() {
        let update:Update=serde_json::from_str(&json!({"update_id":4,"message":{"message_id":12,"date":1700000000,"chat":{"id":42,"type":"private","first_name":"Owner"},"from":{"id":42,"is_bot":false,"first_name":"Owner"},"text":"2: continue","reply_to_message":{"message_id":9,"date":1699999990,"chat":{"id":42,"type":"private","first_name":"Owner"},"from":{"id":100,"is_bot":true,"first_name":"Hope"},"text":"UNTRUSTED_QUOTED_BODY"}}}).to_string()).unwrap();
        let input = decode(&update, 100);
        assert!(
            matches!(input.kind,TelegramInputKind::Reply{message_id:12,reply_to_message_id:9,text} if text=="2: continue")
        );
    }
}
