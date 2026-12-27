//! Decode only authenticated 1:1 user text, before any ordinary IM routing,
//! media downloads, card actions or fallback to a chat attachment.
use super::{credentials::WechatState, now, AssistantImError, SessionDB};
use crate::channel::{
    qqbot::gateway::parse_qq_timestamp,
    wechat::api::{WeChatApi, WeChatMessage, MESSAGE_ITEM_TYPE_TEXT, MESSAGE_TYPE_USER},
};
use anyhow::Result;
use ha_core::personal_assistant_im::{
    DirectInput, DirectPeer, ImPlatform, IngressOutcome, PollLease,
};
use serde_json::Value;
use std::sync::Arc;

#[derive(Clone)]
pub(crate) struct PrivateInbox {
    pub(super) db: Arc<SessionDB>,
    pub(super) lease: PollLease,
}

pub(super) fn nonempty(value: &Value) -> bool {
    !matches!(value, Value::Null)
        && value.as_str() != Some("")
        && !value.as_array().is_some_and(Vec::is_empty)
}

pub(super) fn feishu(data: &Value, app_id: &str) -> Option<DirectInput> {
    let header = &data["header"];
    let sender = &data["event"]["sender"];
    let msg = &data["event"]["message"];
    let tenant = header["tenant_key"].as_str()?;
    if header["event_type"] != "im.message.receive_v1"
        || header["app_id"] != app_id
        || sender["sender_type"] != "user"
        || sender["tenant_key"].as_str().is_some_and(|v| v != tenant)
        || msg["chat_type"] != "p2p"
        || msg["message_type"] != "text"
        || nonempty(&msg["mentions"])
        || nonempty(&msg["thread_id"])
        || nonempty(&msg["forwarded_from"])
    {
        return None;
    }
    let content: Value = serde_json::from_str(msg["content"].as_str()?).ok()?;
    let parent = nonempty(&msg["parent_id"]);
    if !parent && nonempty(&msg["root_id"]) {
        return None;
    }
    Some(DirectInput {
        peer: DirectPeer {
            user: sender["sender_id"]["open_id"].as_str()?.into(),
            chat: msg["chat_id"].as_str()?.into(),
            tenant: Some(tenant.into()),
        },
        message_id: msg["message_id"].as_str()?.into(),
        parent_id: if parent {
            Some(msg["parent_id"].as_str()?.into())
        } else {
            None
        },
        sent_at: msg["create_time"].as_str()?.parse::<i64>().ok()? / 1000,
        text: content["text"].as_str()?.into(),
    })
}

pub(super) fn qq(data: &Value) -> Option<DirectInput> {
    let msg = &data["d"];
    let user = msg["author"]["user_openid"].as_str()?;
    if data["op"] != 0
        || data["t"] != "C2C_MESSAGE_CREATE"
        || msg["author"]["bot"] == true
        || [
            "group_id",
            "group_openid",
            "guild_id",
            "channel_id",
            "attachments",
            "mentions",
            "forwarded_from",
        ]
        .iter()
        .any(|key| nonempty(&msg[*key]))
    {
        return None;
    }
    Some(DirectInput {
        peer: DirectPeer {
            user: user.into(),
            chat: user.into(),
            tenant: None,
        },
        message_id: msg["id"].as_str()?.into(),
        parent_id: if nonempty(&msg["message_reference"]) {
            Some(msg["message_reference"]["message_id"].as_str()?.into())
        } else {
            None
        },
        sent_at: parse_qq_timestamp(msg["timestamp"].as_str())?.timestamp(),
        text: msg["content"].as_str()?.into(),
    })
}

pub(super) fn wechat(
    msg: WeChatMessage,
    subject: &str,
    owner: &str,
) -> Option<(DirectInput, String)> {
    if msg.message_type != Some(MESSAGE_TYPE_USER)
        || msg.message_state.is_some_and(|v| v != 2 && v != 0)
        || msg.group_id.as_deref().is_some_and(|v| !v.is_empty())
        || msg
            .to_user_id
            .as_deref()
            .is_some_and(|v| !v.is_empty() && v != subject)
        || msg.from_user_id.as_deref() != Some(owner)
        || msg.item_list.len() != 1
    {
        return None;
    }
    let item = msg.item_list.into_iter().next()?;
    if item.item_type != MESSAGE_ITEM_TYPE_TEXT || item.ref_msg.is_some() {
        return None;
    }
    let token = msg
        .context_token
        .filter(|value| !value.is_empty() && value.len() <= 16384)?;
    Some((
        DirectInput {
            peer: DirectPeer {
                user: owner.into(),
                chat: owner.into(),
                tenant: None,
            },
            message_id: msg
                .message_id
                .filter(|v| *v != 0)
                .map(|v| v.to_string())
                .or(msg.client_id)?,
            parent_id: None,
            sent_at: msg.create_time_ms? / 1000,
            text: item.text_item?.text?,
        },
        token,
    ))
}

impl PrivateInbox {
    // A WebSocket authenticates the bot, not the person. Starting pairing
    // rotates the generation, but reconnecting would lose the first code.
    // Snapshot each new frame against this exact immutable credential. The
    // write transaction checks the generation again before admitting it.
    pub(super) async fn consume(&self, input: DirectInput) -> Result<IngressOutcome> {
        let socket = self.lease.clone();
        self.db
            .run(move |db| {
                let expected = db
                    .assistant_im_runtime_snapshot()?
                    .filter(|current| super::runtime::same_account(current, &socket))
                    .ok_or(AssistantImError::StaleGeneration)?;
                db.receive_assistant_direct_update(&expected, input, now())
            })
            .await
    }

    pub(crate) async fn dispatch(&self, data: &Value) -> Result<()> {
        let input = match self.lease.platform {
            ImPlatform::Feishu | ImPlatform::Lark => feishu(data, &self.lease.subject),
            ImPlatform::Qqbot => qq(data),
            _ => return Err(AssistantImError::InvalidInput.into()),
        };
        if let Some(input) = input {
            self.consume(input).await?;
        }
        Ok(())
    }

    pub(super) async fn poll_wechat(&self, api: &WeChatApi, owner: &str) -> Result<()> {
        let reference = self.lease.credential_ref.clone();
        let mut context =
            ha_core::blocking::run_blocking(move || WechatState::read(&reference)).await?;
        let response = api.get_updates(&context.cursor, Some(20000)).await?;
        if response.ret.unwrap_or_default() != 0 || response.errcode.unwrap_or_default() != 0 {
            return Err(AssistantImError::Unavailable.into());
        }
        let mut dirty = false;
        for msg in response.msgs {
            let Some((input, token)) = wechat(msg, &self.lease.subject, owner) else {
                continue;
            };
            let sent_at = input.sent_at;
            let user = input.peer.user.clone();
            let expected = self.lease.clone();
            let (saved, outcome) = self
                .db
                .run(move |db| {
                    let outcome =
                        db.receive_assistant_wechat_update(&expected, input, now(), || {
                            if context.generation != expected.generation
                                || sent_at >= context.observed_at
                            {
                                context.context_token = token;
                                context.generation = expected.generation;
                                context.user = user;
                                context.observed_at = sent_at;
                                context.save(&expected.credential_ref)?;
                            }
                            Ok(())
                        })?;
                    anyhow::Ok((context, outcome))
                })
                .await?;
            context = saved;
            if outcome == IngressOutcome::Revoked {
                context = WechatState::default();
                dirty = true;
                break;
            }
        }
        if let Some(next) = response
            .get_updates_buf
            .filter(|v| !v.is_empty() && v != &context.cursor)
        {
            context.cursor = next;
            dirty = true;
        }
        if dirty {
            let reference = self.lease.credential_ref.clone();
            ha_core::blocking::run_blocking(move || context.save(&reference)).await?;
        }
        Ok(())
    }
}
