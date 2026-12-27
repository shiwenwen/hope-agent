//! Telegram Bot API channel.
//!
//! - **Official API**: <https://core.telegram.org/bots/api>
//! - **SDK / Reference**: teloxide 0.17 — <https://github.com/teloxide/teloxide>
//! - **Protocol**: HTTPS long-polling (`getUpdates`) over teloxide `Bot`
//! - **Last reviewed**: 2026-08-05

pub mod api;
pub mod format;
pub mod inbound_media;
pub mod media;
mod native;
pub mod polling;
mod rich;

use anyhow::Result;
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;

use api::TelegramBotApi;
use ha_core::channel::traits::{ChannelPlugin, ChannelReplyStream};
use ha_core::channel::types::*;

/// Running account state.
struct RunningAccount {
    api: Arc<TelegramBotApi>,
    // Diagnostics-only — retained for future filtering of bot-authored events.
    #[allow(dead_code)]
    bot_id: i64,
    #[allow(dead_code)]
    bot_username: String,
}

/// Telegram channel plugin implementation.
pub struct TelegramPlugin {
    /// Running accounts keyed by account_id.
    accounts: Mutex<HashMap<String, RunningAccount>>,
}

impl TelegramPlugin {
    pub fn new() -> Self {
        Self {
            accounts: Mutex::new(HashMap::new()),
        }
    }

    /// Extract bot token from credentials JSON.
    fn extract_token(credentials: &serde_json::Value) -> Result<String> {
        credentials
            .get("token")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Missing 'token' in Telegram credentials"))
    }

    /// Sync slash commands to Telegram's bot menu via setMyCommands.
    ///
    /// Called from `start_account` (first-time install) and from the trait
    /// `sync_commands` impl (driven by skill / config changes — see
    /// `ChannelRegistry::sync_commands_for_account`). Non-fatal on failure
    /// — the bot remains usable, just with a stale menu until the next
    /// successful sync.
    async fn sync_commands_to_menu(api: &TelegramBotApi) {
        let entries = ha_core::slash_hooks::im_menu_entries().await;

        let mut bot_commands: Vec<teloxide::types::BotCommand> = entries
            .iter()
            .map(|cmd| teloxide::types::BotCommand {
                command: cmd.name.clone(),
                description: cmd.description_en(),
            })
            .collect();

        bot_commands.retain(|cmd| cmd.command != "tasks");
        bot_commands.insert(
            0,
            teloxide::types::BotCommand {
                command: "tasks".into(),
                description: crate::channel::worker::tasks::heading().into(),
            },
        );
        bot_commands.truncate(100);
        let count = bot_commands.len();
        match api.set_my_commands(bot_commands).await {
            Ok(()) => {
                app_info!(
                    "channel",
                    "telegram",
                    "Synced {} commands to bot menu",
                    count
                );
            }
            Err(e) => {
                app_warn!(
                    "channel",
                    "telegram",
                    "Failed to sync bot menu commands: {}",
                    e
                );
            }
        }
    }

    /// Extract optional proxy URL from settings or global config.
    fn extract_proxy(settings: &serde_json::Value) -> Option<String> {
        // Check channel-level proxy first
        if let Some(proxy) = settings.get("proxy").and_then(|v| v.as_str()) {
            let proxy = proxy.trim();
            if !proxy.is_empty() {
                return Some(proxy.to_string());
            }
        }
        // Fall back to global custom proxy (system-proxy autodetect is
        // intentionally NOT honored for bot SDKs).
        ha_core::provider::active_custom_proxy_url()
    }

    /// Extract the optional reverse-proxy / self-hosted Bot API root.
    /// Empty strings are treated exactly like an absent value so the official
    /// Telegram endpoint remains the zero-configuration default.
    fn extract_api_root(settings: &serde_json::Value) -> Option<String> {
        settings
            .get("apiRoot")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    }

    async fn build_api(
        credentials: &serde_json::Value,
        settings: &serde_json::Value,
    ) -> Result<TelegramBotApi> {
        let token = Self::extract_token(credentials)?;
        let proxy = Self::extract_proxy(settings);
        let api_root = Self::extract_api_root(settings);
        TelegramBotApi::new(&token, proxy.as_deref(), api_root.as_deref()).await
    }

    async fn validate_config(
        &self,
        credentials: &serde_json::Value,
        settings: &serde_json::Value,
    ) -> Result<String> {
        let api = Self::build_api(credentials, settings).await?;
        let me = api.get_me().await?;
        Ok(format!("@{}", me.username()))
    }

    /// Get the API for a running account.
    async fn get_api(&self, account_id: &str) -> Result<Arc<TelegramBotApi>> {
        let accounts = self.accounts.lock().await;
        accounts
            .get(account_id)
            .map(|a| a.api.clone())
            .ok_or_else(|| anyhow::anyhow!("Telegram account '{}' is not running", account_id))
    }
}

#[async_trait]
impl ChannelPlugin for TelegramPlugin {
    fn meta(&self) -> ChannelMeta {
        ChannelMeta {
            id: ChannelId::Telegram,
            display_name: "Telegram".to_string(),
            description: "Telegram Bot API channel".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }

    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities {
            chat_types: vec![ChatType::Dm, ChatType::Group, ChatType::Forum],
            supports_polls: true,
            supports_reactions: true,
            supports_draft: true,
            supports_edit: true,
            supports_unsend: true,
            supports_reply: true,
            supports_threads: true,
            supports_media: vec![
                MediaType::Photo,
                MediaType::Video,
                MediaType::Audio,
                MediaType::Document,
                MediaType::Sticker,
                MediaType::Voice,
                MediaType::Animation,
            ],
            supports_typing: true,
            supports_buttons: true,
            // Telegram Bot API 上限 4096 UTF-16 code units；按 UTF-8 字节计算
            // 中文 3 bytes ≈ 1365 字符，emoji surrogate 占 2 UTF-16 → 4096 字节
            // 比 4096 字符宽松，但 emoji 多时会反向超限。3200 字节留余量。
            streaming_preview_max_bytes: Some(3200),
            supports_card_stream: false,
            native_reply: Some(NativeReplyCapabilities {
                // sendRichMessageDraft is private-chat only and expires after
                // 30 seconds; sendRichMessage persists the independent final
                // across Telegram's normal DM/group/forum surfaces.
                preview_chat_types: vec![ChatType::Dm],
                final_chat_types: vec![ChatType::Dm, ChatType::Group, ChatType::Forum],
                update_mode: ReplyStreamUpdateMode::Snapshot,
                preview_persistence: ReplyStreamPreviewPersistence::Ephemeral,
                requires_reply_anchor: false,
                supports_thread_anchor: false,
                requires_recipient_user_id: false,
                requires_recipient_tenant_id: false,
                supports_task_updates: false,
                supports_plan_updates: false,
                supports_blocks: true,
                embedded_media_types: vec![
                    MediaType::Photo,
                    MediaType::Video,
                    MediaType::Audio,
                    MediaType::Voice,
                    MediaType::Animation,
                ],
                max_embedded_media_items: Some(50),
                // Keep the 30-second draft alive without turning every text
                // delta into a provider mutation.
                refresh_after_secs: Some(20),
                max_delta_chars: None,
            }),
        }
    }

    async fn start_account(
        &self,
        account: &ChannelAccountConfig,
        inbound_tx: mpsc::Sender<InboundEvent>,
        cancel: CancellationToken,
    ) -> Result<()> {
        let api = Self::build_api(&account.credentials, &account.settings).await?;

        // Validate token by calling getMe
        let me = api.get_me().await?;
        let bot_id = me.id.0 as i64;
        let bot_username = me.username().to_string();

        crate::personal_assistant_im::claim_ordinary_bot_start(account, bot_id).await?;

        app_info!(
            "channel",
            "telegram",
            "Bot authenticated: @{} (id={})",
            bot_username,
            bot_id
        );

        // Sync slash commands to Telegram bot menu
        Self::sync_commands_to_menu(&api).await;

        let api = Arc::new(api);

        // Store running account state
        {
            let mut accounts = self.accounts.lock().await;
            accounts.insert(
                account.id.clone(),
                RunningAccount {
                    api: api.clone(),
                    bot_id,
                    bot_username: bot_username.clone(),
                },
            );
        }

        // Spawn polling loop
        let account_id = account.id.clone();
        tokio::spawn(polling::run_polling_loop(
            api,
            account_id,
            bot_id,
            bot_username,
            inbound_tx,
            cancel,
        ));

        Ok(())
    }

    async fn stop_account(&self, account_id: &str) -> Result<()> {
        let mut accounts = self.accounts.lock().await;
        accounts.remove(account_id);
        Ok(())
    }

    async fn materialize_pending_media(
        &self,
        account: &ChannelAccountConfig,
        msg: &mut MsgContext,
    ) -> Result<()> {
        let pending = crate::channel::inbound_media_common::take_pending_refs::<
            inbound_media::ParsedMediaRef,
        >(msg);
        if pending.is_empty() {
            return Ok(());
        }
        let api = self.get_api(&account.id).await?;
        let results = futures_util::future::join_all(
            pending
                .iter()
                .map(|p| inbound_media::materialize_inbound(&api, p, &account.id)),
        )
        .await;
        for m in results.into_iter().flatten() {
            msg.media.push(m);
        }
        Ok(())
    }

    async fn send_message(
        &self,
        account_id: &str,
        chat_id: &str,
        payload: &ReplyPayload,
    ) -> Result<DeliveryResult> {
        native::validate_reply_buttons(&payload.buttons)?;
        let api = self.get_api(account_id).await?;
        let chat_id_num: i64 = chat_id
            .parse()
            .map_err(|_| anyhow::anyhow!("Invalid chat_id: {}", chat_id))?;

        let thread_id: Option<i32> = payload.thread_id.as_ref().and_then(|t| t.parse().ok());

        let reply_to: Option<i32> = payload
            .reply_to_message_id
            .as_ref()
            .and_then(|r| r.parse().ok());

        // Send text
        if let Some(ref text) = payload.text {
            if text.is_empty() {
                return Ok(DeliveryResult::ok("empty"));
            }

            let msg = api
                .send_text_with_fallback(chat_id_num, text, reply_to, thread_id, &payload.buttons)
                .await?;

            return Ok(DeliveryResult::ok(msg.id.0.to_string()));
        }

        // Send media. Multi-attachment payloads iterate the full list and
        // return the final message id so the caller can reply/thread against
        // the last-sent message.
        let mut last_id: Option<String> = None;
        for m in &payload.media {
            let input_file = media::media_data_to_input_file(&m.data)?;
            let media_type = &m.media_type;
            let msg = match media_type {
                MediaType::Photo => {
                    api.send_photo(chat_id_num, input_file, m.caption.as_deref(), thread_id)
                        .await?
                }
                MediaType::Video => {
                    api.send_video(chat_id_num, input_file, m.caption.as_deref(), thread_id)
                        .await?
                }
                MediaType::Audio => {
                    api.send_audio(chat_id_num, input_file, m.caption.as_deref(), thread_id)
                        .await?
                }
                MediaType::Voice => {
                    api.send_voice(chat_id_num, input_file, m.caption.as_deref(), thread_id)
                        .await?
                }
                MediaType::Animation => {
                    api.send_animation(chat_id_num, input_file, m.caption.as_deref(), thread_id)
                        .await?
                }
                MediaType::Sticker => api.send_sticker(chat_id_num, input_file, thread_id).await?,
                MediaType::Document => {
                    api.send_document(chat_id_num, input_file, m.caption.as_deref(), thread_id)
                        .await?
                }
            };
            last_id = Some(msg.id.0.to_string());

            if matches!(media_type, MediaType::Sticker) {
                if let Some(caption) = m
                    .caption
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let caption_msg = api
                        .send_text_with_fallback(chat_id_num, caption, None, thread_id, &[])
                        .await?;
                    last_id = Some(caption_msg.id.0.to_string());
                }
            }
        }

        match last_id {
            Some(id) => Ok(DeliveryResult::ok(id)),
            None => Ok(DeliveryResult::ok("no_content")),
        }
    }

    async fn send_typing(&self, account_id: &str, chat_id: &str) -> Result<()> {
        let api = self.get_api(account_id).await?;
        let chat_id_num: i64 = chat_id
            .parse()
            .map_err(|_| anyhow::anyhow!("Invalid chat_id: {}", chat_id))?;
        api.send_typing(chat_id_num).await
    }

    async fn update_interaction(
        &self,
        account_id: &str,
        chat_id: &str,
        message_id: &str,
        text: &str,
        buttons: &[Vec<InlineButton>],
    ) -> Result<(), ReplyStreamError> {
        native::validate_reply_buttons(buttons)?;
        let invalid = |_| {
            ReplyStreamError::new(
                ReplyStreamErrorKind::InvalidTarget,
                "Invalid Telegram target",
            )
        };
        let chat = chat_id.parse::<i64>().map_err(invalid)?;
        let message = message_id.parse::<i32>().map_err(invalid)?;
        let api = self.get_api(account_id).await.map_err(|_| {
            ReplyStreamError::new(
                ReplyStreamErrorKind::Transient,
                "Telegram account unavailable",
            )
        })?;
        api.edit_interaction(chat, message, text, buttons).await
    }

    fn validate_reply_buttons(
        &self,
        buttons: &[Vec<InlineButton>],
    ) -> std::result::Result<(), ReplyStreamError> {
        native::validate_reply_buttons(buttons)
    }

    async fn open_reply_stream(
        &self,
        target: &ReplyStreamTarget,
        first: &ReplyStreamFrame,
    ) -> std::result::Result<Box<dyn ChannelReplyStream>, ReplyStreamError> {
        let api = self.get_api(&target.account_id).await.map_err(|error| {
            ReplyStreamError::new(
                ReplyStreamErrorKind::Transient,
                ha_core::logging::redact_sensitive(&error.to_string()),
            )
        })?;
        native::open_reply_stream(api, target, first).await
    }

    async fn send_rich_reply(
        &self,
        target: &ReplyStreamTarget,
        reply: &RichReply,
    ) -> std::result::Result<RichReplyReceipt, ReplyStreamError> {
        let api = self.get_api(&target.account_id).await.map_err(|error| {
            ReplyStreamError::new(
                ReplyStreamErrorKind::Transient,
                ha_core::logging::redact_sensitive(&error.to_string()),
            )
        })?;
        native::send_rich_reply(api, target, reply).await
    }

    async fn send_draft(
        &self,
        account_id: &str,
        chat_id: &str,
        payload: &ReplyPayload,
    ) -> Result<()> {
        let api = self.get_api(account_id).await?;
        let chat_id_num: i64 = chat_id
            .parse()
            .map_err(|_| anyhow::anyhow!("Invalid chat_id: {}", chat_id))?;

        let thread_id: Option<i32> = payload.thread_id.as_ref().and_then(|t| t.parse().ok());

        let draft_id = payload.draft_id.unwrap_or(1);
        let parse_mode = match payload.parse_mode {
            Some(ParseMode::Html) => Some("HTML"),
            _ => None,
        };

        let text = payload.text.as_deref().unwrap_or("");
        api.send_message_draft(chat_id_num, text, draft_id, parse_mode, thread_id)
            .await
    }

    async fn edit_message(
        &self,
        account_id: &str,
        chat_id: &str,
        message_id: &str,
        payload: &ReplyPayload,
    ) -> Result<DeliveryResult> {
        let api = self.get_api(account_id).await?;
        let chat_id_num: i64 = chat_id
            .parse()
            .map_err(|_| anyhow::anyhow!("Invalid chat_id: {}", chat_id))?;
        let msg_id: i32 = message_id
            .parse()
            .map_err(|_| anyhow::anyhow!("Invalid message_id: {}", message_id))?;

        if let Some(ref text) = payload.text {
            api.edit_message_text(
                chat_id_num,
                msg_id,
                text,
                Some(teloxide::types::ParseMode::Html),
            )
            .await?;
        }

        Ok(DeliveryResult::ok(message_id.to_string()))
    }

    async fn delete_message(
        &self,
        account_id: &str,
        chat_id: &str,
        message_id: &str,
    ) -> Result<()> {
        let api = self.get_api(account_id).await?;
        let chat_id_num: i64 = chat_id
            .parse()
            .map_err(|_| anyhow::anyhow!("Invalid chat_id: {}", chat_id))?;
        let msg_id: i32 = message_id
            .parse()
            .map_err(|_| anyhow::anyhow!("Invalid message_id: {}", message_id))?;
        api.delete_message(chat_id_num, msg_id).await
    }

    async fn probe(&self, account: &ChannelAccountConfig) -> Result<ChannelHealth> {
        let api = match Self::build_api(&account.credentials, &account.settings).await {
            Ok(api) => api,
            Err(error) => {
                return Ok(ChannelHealth {
                    is_running: false,
                    last_probe: Some(chrono::Utc::now().to_rfc3339()),
                    probe_ok: Some(false),
                    error: Some(error.to_string()),
                    uptime_secs: None,
                    bot_name: None,
                    capability_snapshot: None,
                });
            }
        };

        match api.get_me().await {
            Ok(me) => Ok(ChannelHealth {
                is_running: false, // probe doesn't check running state
                last_probe: Some(chrono::Utc::now().to_rfc3339()),
                probe_ok: Some(true),
                error: None,
                uptime_secs: None,
                bot_name: Some(format!("@{}", me.username())),
                capability_snapshot: None,
            }),
            Err(e) => Ok(ChannelHealth {
                is_running: false,
                last_probe: Some(chrono::Utc::now().to_rfc3339()),
                probe_ok: Some(false),
                error: Some(e.to_string()),
                uptime_secs: None,
                bot_name: None,
                capability_snapshot: None,
            }),
        }
    }

    fn check_access(&self, account: &ChannelAccountConfig, msg: &MsgContext) -> bool {
        let security = &account.security;

        match msg.chat_type {
            ChatType::Dm => {
                match security.dm_policy {
                    DmPolicy::Open => true,
                    DmPolicy::Allowlist => {
                        security.user_allowlist.contains(&msg.sender_id)
                            || security.admin_ids.contains(&msg.sender_id)
                    }
                    DmPolicy::Pairing => {
                        // Pairing not yet implemented — fall back to allowlist
                        security.user_allowlist.contains(&msg.sender_id)
                            || security.admin_ids.contains(&msg.sender_id)
                    }
                }
            }
            ChatType::Group | ChatType::Forum => {
                // 1. Check group_policy: disabled → deny all
                if security.group_policy == GroupPolicy::Disabled {
                    return false;
                }

                // 2. Resolve group config: exact match → wildcard "*" → None
                let group_config = security.groups.get(&msg.chat_id);
                let wildcard_config = security.groups.get("*");
                let effective_group_config = group_config.or(wildcard_config);

                // 3. Allowlist mode: group must be explicitly configured (or have wildcard)
                if security.group_policy == GroupPolicy::Allowlist {
                    // If no groups map at all, fall back to legacy group_allowlist
                    if security.groups.is_empty() {
                        if !security.group_allowlist.is_empty()
                            && !security.group_allowlist.contains(&msg.chat_id)
                        {
                            return false;
                        }
                    } else if effective_group_config.is_none() {
                        return false;
                    }
                }

                // Legacy group_allowlist backward compatibility (for "open" policy too)
                if !security.group_allowlist.is_empty()
                    && security.groups.is_empty()
                    && !security.group_allowlist.contains(&msg.chat_id)
                {
                    return false;
                }

                // 4. Check group-level enabled flag
                if let Some(cfg) = effective_group_config {
                    if cfg.enabled == Some(false) {
                        return false;
                    }

                    // 5. Check topic-level enabled flag (if thread_id present)
                    if let Some(ref thread_id) = msg.thread_id {
                        if let Some(topic_cfg) = cfg.topics.get(thread_id) {
                            if topic_cfg.enabled == Some(false) {
                                return false;
                            }
                            // Topic-level sender allowlist
                            if !topic_cfg.allow_from.is_empty()
                                && !topic_cfg.allow_from.contains(&msg.sender_id)
                                && !security.admin_ids.contains(&msg.sender_id)
                            {
                                return false;
                            }
                        }
                    }

                    // 6. Group-level sender allowlist
                    if !cfg.allow_from.is_empty()
                        && !cfg.allow_from.contains(&msg.sender_id)
                        && !security.admin_ids.contains(&msg.sender_id)
                    {
                        return false;
                    }
                }

                // 7. Account-level user allowlist (if set)
                if !security.user_allowlist.is_empty()
                    && !security.user_allowlist.contains(&msg.sender_id)
                    && !security.admin_ids.contains(&msg.sender_id)
                {
                    return false;
                }

                true
            }
            ChatType::Channel => {
                // Channels default to disabled unless explicitly configured
                let channel_config = security.channels.get(&msg.chat_id);
                match channel_config {
                    Some(cfg) => cfg.enabled != Some(false),
                    None => false, // Not configured → ignore
                }
            }
        }
    }

    fn markdown_to_native(&self, markdown: &str) -> String {
        format::markdown_to_telegram_html(markdown)
    }

    fn chunk_message(&self, text: &str) -> Vec<String> {
        ha_core::channel::traits::chunk_text(text, 4096)
    }

    async fn validate_credentials(&self, credentials: &serde_json::Value) -> Result<String> {
        self.validate_config(credentials, &serde_json::Value::Null)
            .await
    }

    async fn validate_account_config(
        &self,
        credentials: &serde_json::Value,
        settings: &serde_json::Value,
    ) -> Result<String> {
        self.validate_config(credentials, settings).await
    }

    async fn sync_commands(&self, account: &ChannelAccountConfig) -> Result<()> {
        let api = self.get_api(&account.id).await?;
        Self::sync_commands_to_menu(&api).await;
        Ok(())
    }
}
