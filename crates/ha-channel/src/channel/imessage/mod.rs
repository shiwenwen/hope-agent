//! iMessage channel (macOS only, via `imsg` CLI).
//!
//! - **Official tool**: <https://github.com/steipete/imsg>
//!   (要求 macOS Full Disk Access + Automation→Messages 权限)
//! - **SDK / Reference**: imsg JSON-RPC over stdio 文档见仓库 README
//! - **Protocol**: 子进程托管 `imsg`，stdio NDJSON JSON-RPC，watch 订阅推送
//!   事件，send 单条命令；macOS 限定（依赖 Messages.app + chat.db）
//! - **Last reviewed**: 2026-05-20

pub mod client;
pub mod format;
pub mod media;

use anyhow::Result;
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;

use ha_core::channel::traits::ChannelPlugin;
use ha_core::channel::types::*;

/// Running account state for an iMessage account.
struct RunningAccount {
    client: Arc<client::IMessageClient>,
}

/// iMessage channel plugin implementation.
///
/// Communicates with the local `imsg` CLI tool via JSON-RPC over stdio.
/// **macOS only** -- on other platforms all operations return errors.
pub struct IMessagePlugin {
    /// Running accounts keyed by account_id.
    accounts: Mutex<HashMap<String, RunningAccount>>,
}

impl IMessagePlugin {
    pub fn new() -> Self {
        Self {
            accounts: Mutex::new(HashMap::new()),
        }
    }

    /// Extract the imsg binary path from credentials JSON.
    /// Defaults to "imsg" if not specified.
    #[cfg(target_os = "macos")]
    fn extract_imsg_path(credentials: &serde_json::Value) -> String {
        credentials
            .get("imsgPath")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "imsg".to_string())
    }

    /// Extract the optional database path from credentials JSON.
    #[cfg(target_os = "macos")]
    fn extract_db_path(credentials: &serde_json::Value) -> Option<String> {
        credentials
            .get("dbPath")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
}

#[async_trait]
impl ChannelPlugin for IMessagePlugin {
    fn meta(&self) -> ChannelMeta {
        ChannelMeta {
            id: ChannelId::IMessage,
            display_name: "iMessage".to_string(),
            description: "iMessage (macOS only)".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }

    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities {
            chat_types: vec![ChatType::Dm, ChatType::Group],
            supports_polls: false,
            supports_reactions: false,
            supports_draft: false,
            supports_edit: false,
            supports_unsend: false,
            supports_reply: true,
            supports_threads: false,
            supports_media: vec![
                MediaType::Photo,
                MediaType::Video,
                MediaType::Audio,
                MediaType::Document,
                MediaType::Sticker,
                MediaType::Voice,
                MediaType::Animation,
            ],
            supports_typing: false,
            supports_buttons: false,
            streaming_preview_max_bytes: None,
            supports_card_stream: false,
            native_reply: None,
        }
    }

    #[cfg(target_os = "macos")]
    async fn start_account(
        &self,
        account: &ChannelAccountConfig,
        inbound_tx: mpsc::Sender<InboundEvent>,
        cancel: CancellationToken,
    ) -> Result<()> {
        crate::personal_assistant_im::claim_direct_bot_start(account).await?;
        let imsg_path = Self::extract_imsg_path(&account.credentials);
        let db_path = Self::extract_db_path(&account.credentials);

        // Verify the binary exists
        if crate::channel::process_manager::find_binary(&imsg_path).is_none() {
            return Err(anyhow::anyhow!(
                "imsg binary not found at '{}'. Please install imsg or set the correct path.",
                imsg_path
            ));
        }

        app_info!(
            "channel",
            "imessage",
            "Starting iMessage account '{}' with binary '{}'",
            account.id,
            imsg_path
        );

        // Start the RPC client
        let imsg_client = Arc::new(client::IMessageClient::start(
            &imsg_path,
            db_path.as_deref(),
        )?);

        // 顺序至关重要：先启动 stdout 读取 loop（spawn 内 ready_tx 就绪），
        // 再调 watch_subscribe。否则 watch_subscribe 的 RPC response 在 read
        // loop 启动前就到了，pending oneshot 没人接 → 10s timeout 失败 →
        // notification 订阅失败 → inbound 消息全丢。
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
        imsg_client
            .run_notification_loop(account.id.clone(), inbound_tx, cancel, ready_tx)
            .await;

        // 等 read loop spawn 内部 ready 信号；最长 5s 兜底防止 spawn 失败时无限挂
        if tokio::time::timeout(std::time::Duration::from_secs(5), ready_rx)
            .await
            .is_err()
        {
            app_warn!(
                "channel",
                "imessage",
                "Notification loop ready signal timed out (5s); subscribe may race"
            );
        }

        let protocol_v1 = account.imsg_protocol_v1_enabled();
        match imsg_client.negotiate_protocol_v1(protocol_v1).await {
            Ok(Some(status)) => {
                let version = status
                    .version
                    .as_deref()
                    .and_then(safe_version_token)
                    .unwrap_or_else(|| "unknown".to_string());
                app_info!(
                    "channel",
                    "imessage",
                    "Negotiated imsg protocol={} version={} methods={}",
                    status.protocol_version.unwrap_or_default(),
                    version,
                    status.methods.len()
                );
                match imsg_version_below_security_floor(&version) {
                    Some(true) => app_warn!(
                        "channel",
                        "imessage",
                        "imsg {} is below the reviewed security floor 0.15.8; update the local binary",
                        version
                    ),
                    None => app_warn!(
                        "channel",
                        "imessage",
                        "imsg security version could not be verified from protocol status"
                    ),
                    Some(false) => {}
                }
            }
            Ok(None) if protocol_v1 => app_warn!(
                "channel",
                "imessage",
                "imsg does not support protocol-v1 initialize/status; using legacy RPC fallback"
            ),
            Ok(None) => app_info!(
                "channel",
                "imessage",
                "imsg protocol-v1 disabled for this account; using legacy RPC"
            ),
            Err(error) => {
                imsg_client.stop().await;
                return Err(error.into());
            }
        }

        // Subscribe to watch notifications
        if let Err(e) = imsg_client.watch_subscribe().await {
            imsg_client.stop().await;
            return Err(anyhow::anyhow!(
                "Failed to subscribe to iMessage watch notifications: {}",
                e
            ));
        }

        // Store the running account
        {
            let mut accounts = self.accounts.lock().await;
            accounts.insert(
                account.id.clone(),
                RunningAccount {
                    client: imsg_client,
                },
            );
        }

        app_info!(
            "channel",
            "imessage",
            "iMessage account '{}' started successfully",
            account.id
        );

        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    async fn start_account(
        &self,
        _account: &ChannelAccountConfig,
        _inbound_tx: mpsc::Sender<InboundEvent>,
        _cancel: CancellationToken,
    ) -> Result<()> {
        Err(anyhow::anyhow!("iMessage is only supported on macOS"))
    }

    async fn stop_account(&self, account_id: &str) -> Result<()> {
        let mut accounts = self.accounts.lock().await;
        if let Some(running) = accounts.remove(account_id) {
            app_info!(
                "channel",
                "imessage",
                "Stopping iMessage account '{}'",
                account_id
            );
            running.client.stop().await;
            Ok(())
        } else {
            Err(anyhow::anyhow!(
                "iMessage account '{}' is not running",
                account_id
            ))
        }
    }

    #[cfg(target_os = "macos")]
    async fn send_message(
        &self,
        account_id: &str,
        chat_id: &str,
        payload: &ReplyPayload,
    ) -> Result<DeliveryResult> {
        let accounts = self.accounts.lock().await;
        let running = accounts
            .get(account_id)
            .ok_or_else(|| anyhow::anyhow!("iMessage account '{}' is not running", account_id))?;

        if !payload.media.is_empty() {
            let prepared = match media::prepare_imessage_attachments(&payload.media).await {
                Ok(prepared) => prepared,
                Err(e) => return Ok(DeliveryResult::err(e.to_string())),
            };
            let send_result: std::result::Result<String, client::IMessageRpcError> = async {
                let mut last_msg_id = None;
                for (idx, attachment) in prepared.attachments().iter().enumerate() {
                    let text = media::attachment_text(
                        payload.text.as_deref(),
                        attachment.caption.as_deref(),
                        idx == 0,
                    );
                    let result = running
                        .client
                        .send_file(
                            chat_id,
                            text.as_deref(),
                            &attachment.path,
                            payload.reply_to_message_id.as_deref(),
                        )
                        .await?;
                    last_msg_id = Some(extract_message_id(&result).unwrap_or_else(|| {
                        if prepared.attachments().len() == 1 {
                            "sent".to_string()
                        } else {
                            format!("sent:{}", idx + 1)
                        }
                    }));
                }
                Ok(last_msg_id.unwrap_or_else(|| "no_content".to_string()))
            }
            .await;
            prepared.cleanup().await;

            return match send_result {
                Ok(msg_id) => Ok(DeliveryResult::ok(msg_id)),
                Err(error) => {
                    app_warn!(
                        "channel",
                        "imessage",
                        "iMessage media delivery rejected code={:?} disposition={:?} retry_safe={}",
                        error.code,
                        error.disposition,
                        error.retry_safe
                    );
                    Ok(DeliveryResult::err(error.user_safe_delivery_message()))
                }
            };
        }

        if let Some(ref text) = payload.text {
            if text.is_empty() {
                return Ok(DeliveryResult::ok("empty"));
            }

            let reply_to = payload.reply_to_message_id.as_deref();
            match running.client.send_message(chat_id, text, reply_to).await {
                Ok(result) => {
                    // Try to extract message ID from result
                    let msg_id = extract_message_id(&result).unwrap_or_else(|| "ok".to_string());
                    Ok(DeliveryResult::ok(msg_id))
                }
                Err(error) => {
                    app_warn!(
                        "channel",
                        "imessage",
                        "iMessage text delivery rejected code={:?} disposition={:?} retry_safe={}",
                        error.code,
                        error.disposition,
                        error.retry_safe
                    );
                    Ok(DeliveryResult::err(error.user_safe_delivery_message()))
                }
            }
        } else {
            Ok(DeliveryResult::ok("no_content"))
        }
    }

    #[cfg(not(target_os = "macos"))]
    async fn send_message(
        &self,
        _account_id: &str,
        _chat_id: &str,
        _payload: &ReplyPayload,
    ) -> Result<DeliveryResult> {
        Err(anyhow::anyhow!("iMessage is only supported on macOS"))
    }

    #[cfg(target_os = "macos")]
    async fn send_typing(&self, account_id: &str, chat_id: &str) -> Result<()> {
        // `imsg rpc` does not expose typing indicators; typing is an advanced
        // IMCore/bridge feature, so this channel does not advertise support.
        let _ = (account_id, chat_id);
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    async fn send_typing(&self, _account_id: &str, _chat_id: &str) -> Result<()> {
        Err(anyhow::anyhow!("iMessage is only supported on macOS"))
    }

    #[cfg(target_os = "macos")]
    async fn probe(&self, account: &ChannelAccountConfig) -> Result<ChannelHealth> {
        if let Some(health) = self.probe_running_cached(account).await? {
            return Ok(health);
        }

        let imsg_path = Self::extract_imsg_path(&account.credentials);
        let db_path = Self::extract_db_path(&account.credentials);

        // Check binary exists
        if crate::channel::process_manager::find_binary(&imsg_path).is_none() {
            return Ok(ChannelHealth {
                is_running: false,
                last_probe: Some(chrono::Utc::now().to_rfc3339()),
                probe_ok: Some(false),
                error: Some(format!("imsg binary not found at '{}'", imsg_path)),
                uptime_secs: None,
                bot_name: None,
                capability_snapshot: None,
            });
        }

        // Try to start a temporary client and list conversations. RPC
        // responses require the stdout loop to be active even for probes.
        match start_temporary_client(&imsg_path, db_path.as_deref()).await {
            Ok((temp_client, temp_cancel, _inbound_rx)) => {
                let status = temp_client.negotiate_protocol_v1(true).await.ok().flatten();
                let result = temp_client.list_conversations().await;
                temp_cancel.cancel();
                temp_client.stop().await;

                match result {
                    Ok(_) => Ok(ChannelHealth {
                        is_running: false,
                        last_probe: Some(chrono::Utc::now().to_rfc3339()),
                        probe_ok: Some(true),
                        error: None,
                        uptime_secs: None,
                        bot_name: Some(imessage_probe_label(status.as_ref())),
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

    #[cfg(target_os = "macos")]
    async fn probe_running_cached(
        &self,
        account: &ChannelAccountConfig,
    ) -> Result<Option<ChannelHealth>> {
        // A concurrent Stop may remove this client between registry liveness
        // checks. Never fall back to launching a temporary imsg here.
        let running_client = self
            .accounts
            .lock()
            .await
            .get(&account.id)
            .map(|running| Arc::clone(&running.client));
        if let Some(client) = running_client {
            let (status, degraded_error) = client.status_snapshot().await;
            return Ok(Some(imessage_running_health(
                status.as_ref(),
                degraded_error.as_deref(),
            )));
        }
        Ok(None)
    }

    #[cfg(not(target_os = "macos"))]
    async fn probe(&self, _account: &ChannelAccountConfig) -> Result<ChannelHealth> {
        Ok(ChannelHealth {
            is_running: false,
            last_probe: Some(chrono::Utc::now().to_rfc3339()),
            probe_ok: Some(false),
            error: Some("iMessage is only supported on macOS".to_string()),
            uptime_secs: None,
            bot_name: None,
            capability_snapshot: None,
        })
    }

    fn check_access(&self, account: &ChannelAccountConfig, msg: &MsgContext) -> bool {
        ha_core::channel::traits::default_check_access(
            account,
            msg,
            &[ChatType::Dm, ChatType::Group],
        )
    }

    fn markdown_to_native(&self, markdown: &str) -> String {
        format::markdown_to_imessage(markdown)
    }

    #[cfg(target_os = "macos")]
    async fn validate_credentials(&self, credentials: &serde_json::Value) -> Result<String> {
        let imsg_path = Self::extract_imsg_path(credentials);
        let db_path = Self::extract_db_path(credentials);

        // Check binary exists
        if crate::channel::process_manager::find_binary(&imsg_path).is_none() {
            return Err(anyhow::anyhow!(
                "imsg binary not found at '{}'. Install via: brew install steipete/tap/imsg",
                imsg_path
            ));
        }

        // Try to probe by listing conversations. Keep the notification loop
        // alive so it can route the JSON-RPC response.
        let (temp_client, temp_cancel, _inbound_rx) =
            start_temporary_client(&imsg_path, db_path.as_deref()).await?;
        let _ = temp_client.negotiate_protocol_v1(true).await;
        let result = temp_client.list_conversations().await;
        temp_cancel.cancel();
        temp_client.stop().await;

        match result {
            Ok(_) => Ok("iMessage".to_string()),
            Err(e) => Err(anyhow::anyhow!("Failed to connect to iMessage: {}", e)),
        }
    }

    #[cfg(not(target_os = "macos"))]
    async fn validate_credentials(&self, _credentials: &serde_json::Value) -> Result<String> {
        Err(anyhow::anyhow!("iMessage is only supported on macOS"))
    }
}

#[cfg(target_os = "macos")]
fn extract_message_id(result: &serde_json::Value) -> Option<String> {
    result
        .get("messageId")
        .or_else(|| result.get("message_id"))
        .or_else(|| result.get("id"))
        .or_else(|| result.get("guid"))
        .and_then(|v| {
            v.as_str()
                .map(|s| s.to_string())
                .or_else(|| v.as_i64().map(|n| n.to_string()))
        })
}

#[cfg(target_os = "macos")]
fn safe_version_token(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()
        && trimmed.len() <= 64
        && trimmed
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '+' | '_')))
    .then(|| trimmed.to_string())
}

/// A missing or nonstandard version is unknown, never treated as patched.
/// Pre-release builds above the floor also remain unknown without a reviewed tag.
#[cfg(target_os = "macos")]
pub(crate) fn imsg_version_below_security_floor(value: &str) -> Option<bool> {
    let token = safe_version_token(value)?;
    let version = token.strip_prefix('v').unwrap_or(&token);
    let version = version.split_once('+').map_or(version, |(core, _)| core);
    let (core, prerelease) = version
        .split_once('-')
        .map_or((version, false), |(core, _)| (core, true));
    let parts: Vec<_> = core.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let numbers: Vec<u64> = parts
        .iter()
        .map(|part| part.parse::<u64>())
        .collect::<std::result::Result<_, _>>()
        .ok()?;
    let version = (numbers[0], numbers[1], numbers[2]);
    let floor = (0, 15, 8);
    if prerelease && version > floor {
        return None;
    }
    Some(version < floor || (prerelease && version == floor))
}

#[cfg(target_os = "macos")]
fn imessage_probe_label(status: Option<&client::IMessageStatus>) -> String {
    status
        .and_then(|value| value.version.as_deref())
        .and_then(safe_version_token)
        .map(|version| {
            let notice = match imsg_version_below_security_floor(&version) {
                Some(true) => " · update imsg to 0.15.8+",
                Some(false) => "",
                None => " · security version unverified",
            };
            format!("iMessage · imsg {version} · protocol 1{notice}")
        })
        .unwrap_or_else(|| {
            "iMessage · imsg legacy/undisclosed · security version unverified".to_string()
        })
}

#[cfg(target_os = "macos")]
fn imessage_running_health(
    status: Option<&client::IMessageStatus>,
    degraded_error: Option<&str>,
) -> ChannelHealth {
    ChannelHealth {
        is_running: true,
        last_probe: Some(chrono::Utc::now().to_rfc3339()),
        probe_ok: Some(degraded_error.is_none()),
        error: degraded_error.map(ha_core::logging::redact_sensitive),
        uptime_secs: None,
        // A stale status from before a failed restart cannot prove the current
        // child binary is patched. The registry supplies worker uptime.
        bot_name: Some(imessage_probe_label(if degraded_error.is_some() {
            None
        } else {
            status
        })),
        capability_snapshot: None,
    }
}

#[cfg(all(test, target_os = "macos"))]
mod version_tests {
    use super::*;

    #[tokio::test]
    async fn cached_probe_after_stop_never_starts_temporary_imsg() {
        let plugin = IMessagePlugin::new();
        let account: ChannelAccountConfig = serde_json::from_value(serde_json::json!({
            "id": "stopped-imsg",
            "channelId": "imessage",
            "label": "Stopped iMessage",
            "credentials": { "imsgPath": "/nonexistent/imsg" }
        }))
        .unwrap();
        assert!(plugin
            .probe_running_cached(&account)
            .await
            .unwrap()
            .is_none());
    }

    #[test]
    fn imsg_security_floor_is_diagnostic_only_and_conservative() {
        for version in ["0.15.5", "v0.15.5", "0.15.7", "0.15.8-beta.1"] {
            assert_eq!(imsg_version_below_security_floor(version), Some(true));
        }
        for version in ["0.15.8", "v0.15.9", "1.0.0"] {
            assert_eq!(imsg_version_below_security_floor(version), Some(false));
        }
        for version in ["", "0.15", "0.15.9-beta.1", "invalid", "0.15.8 secret"] {
            assert_eq!(imsg_version_below_security_floor(version), None);
        }
        assert!(imessage_probe_label(Some(&client::IMessageStatus {
            version: Some("0.15.5".to_string()),
            ..Default::default()
        }))
        .contains("update imsg to 0.15.8+"));
        assert!(imessage_probe_label(None).contains("unverified"));
        let vulnerable = client::IMessageStatus {
            version: Some("0.15.5".to_string()),
            ..Default::default()
        };
        assert!(imessage_running_health(Some(&vulnerable), None)
            .bot_name
            .unwrap()
            .contains("update imsg to 0.15.8+"));
        let degraded = imessage_running_health(Some(&vulnerable), Some("restart failed"));
        assert_eq!(degraded.probe_ok, Some(false));
        assert!(degraded.bot_name.unwrap().contains("unverified"));
    }
}

#[cfg(target_os = "macos")]
async fn start_temporary_client(
    imsg_path: &str,
    db_path: Option<&str>,
) -> Result<(
    client::IMessageClient,
    CancellationToken,
    mpsc::Receiver<InboundEvent>,
)> {
    let client = client::IMessageClient::start(imsg_path, db_path)?;
    let cancel = CancellationToken::new();
    let (inbound_tx, inbound_rx) = mpsc::channel(8);
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    client
        .run_notification_loop(
            "imessage-probe".to_string(),
            inbound_tx,
            cancel.clone(),
            ready_tx,
        )
        .await;
    tokio::time::timeout(std::time::Duration::from_secs(5), ready_rx)
        .await
        .map_err(|_| anyhow::anyhow!("imsg probe notification loop did not become ready"))?
        .map_err(|_| anyhow::anyhow!("imsg probe notification loop exited before ready"))?;
    Ok((client, cancel, inbound_rx))
}
