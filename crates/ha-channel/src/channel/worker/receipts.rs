//! Delivery receipts outlive the input routing tables. A desktop answer, a
//! timeout or Stop can remove a pending entry before the listener sees it.
//! Store no question, answer, file, command text or credential here.
use super::ask_user::InteractiveAttachIdentity;
use super::menu::safe_fallback;
use ha_core::channel::{
    db::{ChannelConversation, ChannelDB},
    registry::ChannelRegistry,
    types::{ChannelAccountConfig, ChannelId, ReplyPayload},
};
use std::sync::Arc;
use std::time::Duration;

pub(super) fn cancelled(locale: &str) -> &'static str {
    ha_core::i18n::pick_locale(
        locale,
        [
            "❌ 已取消",
            "❌ 已取消",
            "❌ Cancelled",
            "❌ キャンセルしました",
            "❌ 취소됨",
            "❌ Cancelado",
            "❌ Cancelado",
            "❌ Отменено",
            "❌ تم الإلغاء",
            "❌ İptal edildi",
            "❌ Đã hủy",
            "❌ Dibatalkan",
        ],
    )
}

pub(super) struct Prompts(lru::LruCache<String, Receipt>);

struct Receipt {
    identity: InteractiveAttachIdentity,
    message: Option<String>,
    buttons: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Resolution {
    Button,
    Other,
    Timeout,
}

impl Prompts {
    pub fn new() -> Self {
        Self(lru::LruCache::new(1024.try_into().unwrap()))
    }

    pub fn record(
        &mut self,
        request: &str,
        identity: InteractiveAttachIdentity,
        message: Option<String>,
        buttons: bool,
    ) {
        self.0.put(
            request.to_owned(),
            Receipt {
                identity,
                message,
                buttons,
            },
        );
    }

    pub fn discard(&mut self, request: &str) {
        self.0.pop(request);
    }

    fn take(&mut self, request: &str, session: &str, resolution: Resolution) -> Option<Receipt> {
        if self.0.peek(request)?.identity.session_id() != session {
            return None;
        }
        let receipt = self.0.pop(request)?;
        // The native callback ACK already replaces the prompt. Text replies,
        // including replies to a button prompt, still need a terminal receipt.
        if receipt.buttons && resolution == Resolution::Button {
            return None;
        }
        Some(receipt)
    }

    pub fn finish(
        &mut self,
        request: &str,
        session: &str,
        resolution: Resolution,
        text: String,
        db: &Arc<ChannelDB>,
        registry: &Arc<ChannelRegistry>,
    ) {
        let Some(receipt) = self.take(request, session, resolution) else {
            return;
        };
        let db = db.clone();
        let registry = registry.clone();
        // A slow or offline bot must not delay other pending questions.
        tokio::spawn(async move {
            let delivery = receipt.deliver(db, &registry, resolution, text);
            if !matches!(
                tokio::time::timeout(Duration::from_secs(12), delivery).await,
                Ok(Ok(()))
            ) {
                app_warn!(
                    "channel",
                    "worker",
                    "Interaction status could not be confirmed"
                );
            }
        });
    }
}

impl Receipt {
    async fn live(
        &self,
        db: &Arc<ChannelDB>,
    ) -> Option<(ChannelConversation, ChannelAccountConfig)> {
        let db = db.clone();
        let identity = self.identity.clone();
        let chat = ha_core::blocking::run_blocking(move || {
            identity.validate_live_with_db(&db, "interaction_receipt")
        })
        .await
        .ok()?;
        let config = ha_core::config::cached_config();
        let account = config.channels.find_account(&chat.account_id)?;
        (account.enabled && account.channel_id.to_string() == chat.channel_id)
            .then(|| (chat, account.clone()))
    }

    async fn deliver(
        self,
        db: Arc<ChannelDB>,
        registry: &ChannelRegistry,
        resolution: Resolution,
        text: String,
    ) -> anyhow::Result<()> {
        let Some((chat, account)) = self.live(&db).await else {
            return Ok(());
        };
        let native = matches!(account.channel_id, ChannelId::Feishu | ChannelId::Telegram);
        if !native && account.channel_id != ChannelId::WeChat && resolution != Resolution::Timeout {
            return Ok(());
        }
        if let Some(id) = self
            .message
            .as_deref()
            .filter(|s| !s.is_empty() && native && self.buttons)
        {
            let Some(plugin) = registry.get_plugin(&account.channel_id) else {
                return Ok(());
            };
            match plugin
                .update_interaction(&account.id, &chat.chat_id, id, &text, &[])
                .await
            {
                Ok(()) => return Ok(()),
                Err(error) if safe_fallback(&error) => {}
                Err(error) => return Err(error.into()),
            }
        }
        // Recheck after any provider round trip. Never redirect a receipt
        // from a detached chat to its replacement or to a different thread.
        let Some((chat, account)) = self.live(&db).await else {
            return Ok(());
        };
        let payload = ReplyPayload {
            reply_to_message_id: self.message,
            thread_id: chat.thread_id,
            ..ReplyPayload::text(&text)
        };
        let sent = registry
            .send_reply(&account, &chat.chat_id, &payload)
            .await?;
        anyhow::ensure!(sent.success, "Interaction receipt rejected");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ha_core::channel::types::{ChatType, ReplyStreamError, ReplyStreamErrorKind};
    use ha_core::session::SessionDB;

    #[test]
    fn independent_receipts_survive_pending_cleanup_but_never_follow_handover() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = Arc::new(SessionDB::open(&dir.path().join("sessions.db")).unwrap());
        let channels = ChannelDB::new(sessions.clone());
        channels.migrate().unwrap();
        let sid = channels
            .resolve_or_create_session(
                "telegram",
                "a",
                "chat",
                Some("t"),
                Some("user"),
                None,
                None,
                &ChatType::Dm,
                "main",
            )
            .unwrap();
        let chat = channels.get_conversation_by_session(&sid).unwrap().unwrap();
        let identity = InteractiveAttachIdentity::from_conversation(&sid, &chat).unwrap();
        let mut prompts = Prompts::new();
        prompts.record("answered", identity.clone(), Some("123".into()), true);
        assert!(prompts
            .take("answered", "foreign", Resolution::Other)
            .is_none());
        let delivered = prompts.take("answered", &sid, Resolution::Other).unwrap();
        assert_eq!(delivered.message.as_deref(), Some("123"));
        assert!(prompts
            .take("answered", &sid, Resolution::Timeout)
            .is_none());
        prompts.record("button", identity.clone(), Some("125".into()), true);
        assert!(prompts.take("button", &sid, Resolution::Button).is_none());
        assert!(prompts.take("button", &sid, Resolution::Other).is_none());
        prompts.record("text", identity.clone(), Some("126".into()), false);
        assert!(prompts.take("text", &sid, Resolution::Button).is_some());
        assert!(identity.validate_live_with_db(&channels, "test").is_ok());
        let away = sessions.create_session("main").unwrap();
        for target in [&away.id, &sid] {
            channels
                .attach_session(
                    "telegram",
                    "a",
                    "chat",
                    Some("t"),
                    target,
                    ha_core::channel::db::ATTACH_SOURCE_HANDOVER,
                    Some("user"),
                    None,
                    None,
                    &ChatType::Dm,
                )
                .unwrap();
        }
        let current = channels.get_conversation_by_session(&sid).unwrap().unwrap();
        assert_eq!(current.id, chat.id);
        assert_ne!(current.binding_generation, chat.binding_generation);
        assert!(identity
            .validate_live_with_db(&channels, "after_switch")
            .is_err());
        let current_identity =
            InteractiveAttachIdentity::from_conversation(&sid, &current).unwrap();
        channels
            .detach_session("telegram", "a", "chat", Some("t"))
            .unwrap();
        channels
            .attach_session(
                "telegram",
                "a",
                "chat",
                Some("t"),
                &sid,
                ha_core::channel::db::ATTACH_SOURCE_ATTACH,
                Some("user"),
                None,
                None,
                &ChatType::Dm,
            )
            .unwrap();
        assert!(current_identity
            .validate_live_with_db(&channels, "detached")
            .is_err());
        assert!(delivered
            .identity
            .validate_live_with_db(&channels, "test")
            .is_err());
    }

    #[test]
    fn only_a_definitive_failure_may_fall_back_to_text() {
        for kind in [
            ReplyStreamErrorKind::Ambiguous,
            ReplyStreamErrorKind::RateLimited,
        ] {
            assert!(!safe_fallback(&ReplyStreamError::new(kind, "no retry")));
        }
        assert!(safe_fallback(&ReplyStreamError::new(
            ReplyStreamErrorKind::Rejected,
            "expired"
        )));
    }
}
