use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::api::QqBotApi;
use super::auth::format_auth_value;
use crate::channel::ws::{backoff_duration, WsConnection};
use ha_core::channel::types::*;

/// Maximum reconnection attempts before giving up.
const MAX_RECONNECT_ATTEMPTS: usize = 50;

/// QQ Bot Gateway opcodes.
mod opcode {
    pub const DISPATCH: u64 = 0;
    pub const HEARTBEAT: u64 = 1;
    pub const IDENTIFY: u64 = 2;
    pub const RESUME: u64 = 6;
    pub const RECONNECT: u64 = 7;
    pub const INVALID_SESSION: u64 = 9;
    pub const HELLO: u64 = 10;
    pub const HEARTBEAT_ACK: u64 = 11;
}

/// QQ Bot Gateway intents.
///
/// - PUBLIC_GUILD_MESSAGES (1 << 30) = 1073741824
/// - DIRECT_MESSAGE (1 << 12) = 4096
/// - GROUP_AND_C2C (1 << 25) = 33554432
const GATEWAY_INTENTS: u64 = (1 << 30) | (1 << 12) | (1 << 25);

/// Session file for resume support.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct SessionFile {
    session_id: String,
    seq: u64,
}

pub fn normalize_shard_count(shards: u64) -> u64 {
    shards.max(1)
}

pub fn normalize_max_concurrency(max_concurrency: u64) -> u64 {
    max_concurrency.max(1)
}

pub fn identify_start_delay(shard_id: u64, max_concurrency: u64) -> std::time::Duration {
    let max_concurrency = normalize_max_concurrency(max_concurrency);
    std::time::Duration::from_secs((shard_id / max_concurrency) * 5)
}

fn session_file_stem(account_id: &str, shard_id: u64, shard_count: u64) -> String {
    if shard_count <= 1 {
        account_id.to_string()
    } else {
        format!("{}.shard-{}-of-{}", account_id, shard_id, shard_count)
    }
}

fn identify_payload(token: &str, shard_id: u64, shard_count: u64) -> serde_json::Value {
    serde_json::json!({
        "op": opcode::IDENTIFY,
        "d": {
            "token": format_auth_value(token),
            "intents": GATEWAY_INTENTS,
            "shard": [shard_id, normalize_shard_count(shard_count)]
        }
    })
}

/// Load saved session from disk for resume.
fn load_session(account_id: &str, shard_id: u64, shard_count: u64) -> Option<SessionFile> {
    let dir = ha_core::paths::channel_dir("qqbot").ok()?;
    let path = dir.join(format!(
        "{}.session.json",
        session_file_stem(account_id, shard_id, shard_count)
    ));
    let data = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str(&data).ok()
}

/// Save session to disk for resume.
fn save_session(account_id: &str, shard_id: u64, shard_count: u64, session_id: &str, seq: u64) {
    if let Ok(dir) = ha_core::paths::channel_dir("qqbot") {
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!(
            "{}.session.json",
            session_file_stem(account_id, shard_id, shard_count)
        ));
        let session = SessionFile {
            session_id: session_id.to_string(),
            seq,
        };
        if let Ok(data) = serde_json::to_string_pretty(&session) {
            let _ = std::fs::write(&path, data);
        }
    }
}

/// Remove the saved session file. Used when server returns INVALID_SESSION
/// (not resumable) — leaving the stale session_id on disk would put the
/// account into an infinite "RESUME → INVALID_SESSION → reconnect" loop after
/// process restart.
async fn remove_session_file(account_id: &str, shard_id: u64, shard_count: u64) {
    if let Ok(dir) = ha_core::paths::channel_dir("qqbot") {
        let path = dir.join(format!(
            "{}.session.json",
            session_file_stem(account_id, shard_id, shard_count)
        ));
        let _ = tokio::fs::remove_file(&path).await;
    }
}

/// Run the QQ Bot WebSocket gateway event loop.
///
/// QQ Bot Gateway protocol (similar to Discord):
/// 1. Get access token and gateway URL
/// 2. Connect via WebSocket
/// 3. Receive HELLO (op=10) with heartbeat_interval
/// 4. Send IDENTIFY (op=2) or RESUME (op=6)
/// 5. Receive READY (op=0, t="READY") on identify, or RESUMED on resume
/// 6. Start heartbeat loop, process dispatch events
pub async fn run_qq_gateway(
    api: Arc<QqBotApi>,
    account_id: String,
    inbound_tx: mpsc::Sender<InboundEvent>,
    cancel: CancellationToken,
    shard_id: u64,
    shard_count: u64,
) {
    let shard_count = normalize_shard_count(shard_count);
    app_info!(
        "channel",
        "qqbot::gateway",
        "Gateway loop started for account '{}' shard {}/{}",
        account_id,
        shard_id,
        shard_count
    );

    let mut reconnect_attempt: usize = 0;
    let mut saved_session_id: Option<String> = None;
    let mut last_seq: u64 = 0;

    // Try to load saved session for resume
    if let Some(session) = load_session(&account_id, shard_id, shard_count) {
        saved_session_id = Some(session.session_id);
        last_seq = session.seq;
        app_info!(
            "channel",
            "qqbot::gateway",
            "Loaded saved session for account '{}' shard {}/{} (seq={})",
            account_id,
            shard_id,
            shard_count,
            last_seq
        );
    }

    loop {
        if cancel.is_cancelled() {
            break;
        }

        // 1. Get access token
        let token = match api.auth.get_token().await {
            Ok(t) => t,
            Err(e) => {
                app_error!(
                    "channel",
                    "qqbot::gateway",
                    "Failed to get access token for account '{}': {}",
                    account_id,
                    e
                );
                if reconnect_attempt >= MAX_RECONNECT_ATTEMPTS {
                    app_error!(
                        "channel",
                        "qqbot::gateway",
                        "Max reconnect attempts reached for account '{}', stopping",
                        account_id
                    );
                    break;
                }
                let delay = backoff_duration(reconnect_attempt);
                reconnect_attempt += 1;
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(delay) => continue,
                }
            }
        };

        // 2. Get gateway URL. `/gateway/bot` also returns shard metadata; the
        // supervisor fixes shard_count for this account run, but reconnects
        // still fetch a fresh URL.
        let gateway_url = match api.get_gateway_bot_info().await {
            Ok(info) => info.url,
            Err(e) => {
                app_error!(
                    "channel",
                    "qqbot::gateway",
                    "Failed to get gateway URL for account '{}': {}",
                    account_id,
                    e
                );
                if reconnect_attempt >= MAX_RECONNECT_ATTEMPTS {
                    break;
                }
                let delay = backoff_duration(reconnect_attempt);
                reconnect_attempt += 1;
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(delay) => continue,
                }
            }
        };

        app_info!(
            "channel",
            "qqbot::gateway",
            "Connecting to gateway for account '{}' shard {}/{}",
            account_id,
            shard_id,
            shard_count
        );

        // 3. Connect via WebSocket
        let mut ws = match WsConnection::connect(&gateway_url).await {
            Ok(ws) => ws,
            Err(e) => {
                app_error!(
                    "channel",
                    "qqbot::gateway",
                    "WebSocket connect failed for account '{}': {}",
                    account_id,
                    e
                );
                if reconnect_attempt >= MAX_RECONNECT_ATTEMPTS {
                    break;
                }
                let delay = backoff_duration(reconnect_attempt);
                reconnect_attempt += 1;
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(delay) => continue,
                }
            }
        };

        // 4. Receive HELLO (op=10)
        let heartbeat_interval_ms = match recv_hello(&mut ws, &cancel).await {
            Some(interval) => {
                app_info!(
                    "channel",
                    "qqbot::gateway",
                    "Received HELLO for account '{}' (heartbeat_interval={}ms)",
                    account_id,
                    interval
                );
                interval
            }
            None => {
                app_error!(
                    "channel",
                    "qqbot::gateway",
                    "Failed to receive HELLO for account '{}', reconnecting",
                    account_id
                );
                ws.close().await;
                let delay = backoff_duration(reconnect_attempt);
                reconnect_attempt += 1;
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(delay) => continue,
                }
            }
        };

        // 5. Send IDENTIFY or RESUME
        let mut use_resume = saved_session_id.is_some() && last_seq > 0;
        if let Some(session_id) = saved_session_id.as_ref().filter(|_| use_resume) {
            let resume_payload = serde_json::json!({
                "op": opcode::RESUME,
                "d": {
                    "token": format_auth_value(&token),
                    "session_id": session_id,
                    "seq": last_seq,
                }
            });
            if let Err(e) = ws.send_json(&resume_payload).await {
                app_warn!(
                    "channel",
                    "qqbot::gateway",
                    "Failed to send RESUME for account '{}': {}, falling back to IDENTIFY",
                    account_id,
                    e
                );
                use_resume = false;
            }
        }

        if !use_resume {
            let identify_payload = identify_payload(&token, shard_id, shard_count);
            if let Err(e) = ws.send_json(&identify_payload).await {
                app_error!(
                    "channel",
                    "qqbot::gateway",
                    "Failed to send IDENTIFY for account '{}': {}",
                    account_id,
                    e
                );
                ws.close().await;
                let delay = backoff_duration(reconnect_attempt);
                reconnect_attempt += 1;
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(delay) => continue,
                }
            }
        }

        // Reset reconnect counter on successful connection
        reconnect_attempt = 0;

        // 6. Main event loop with integrated heartbeat
        // Shared seq counter for heartbeat
        let seq_holder = Arc::new(tokio::sync::Mutex::new(last_seq));

        // 心跳定时器：tokio::time::interval 默认首 tick 立即触发，与官方
        // botpy `gateway.py:_send_heart` 行为一致——HELLO 响应后第一次心跳
        // 必须立即发，避免高延迟网络场景下 41s 等待窗口被服务端判超时强断。
        // （之前的 `heartbeat_timer.tick().await; // consume immediate` 是误操作）
        let mut heartbeat_timer =
            tokio::time::interval(std::time::Duration::from_millis(heartbeat_interval_ms));

        let mut session_active = true;
        while session_active {
            tokio::select! {
                _ = cancel.cancelled() => {
                    app_info!(
                        "channel",
                        "qqbot::gateway",
                        "Gateway cancelled for account '{}'",
                        account_id
                    );
                    ws.close().await;
                    // Save session before exit
                    if let Some(ref sid) = saved_session_id {
                        let seq = *seq_holder.lock().await;
                        save_session(&account_id, shard_id, shard_count, sid, seq);
                    }
                    return;
                }
                _ = heartbeat_timer.tick() => {
                    let seq = *seq_holder.lock().await;
                    let hb = serde_json::json!({
                        "op": opcode::HEARTBEAT,
                        "d": if seq > 0 { serde_json::Value::Number(seq.into()) } else { serde_json::Value::Null }
                    });
                    if let Err(e) = ws.send_json(&hb).await {
                        app_warn!(
                            "channel",
                            "qqbot::gateway",
                            "Failed to send heartbeat for account '{}': {}",
                            account_id,
                            e
                        );
                        session_active = false;
                    }
                }
                msg = ws.recv_text() => {
                    match msg {
                        Some(text) => {
                            match handle_gateway_message(
                                &text,
                                &account_id,
                                &api,
                                &inbound_tx,
                                &seq_holder,
                                &mut saved_session_id,
                            ).await {
                                GatewayAction::Continue => {}
                                GatewayAction::Reconnect => {
                                    session_active = false;
                                }
                                GatewayAction::ReidentifyAndReconnect => {
                                    saved_session_id = None;
                                    // 必须同步删磁盘 session 文件，否则进程重启后
                                    // load_session 会读到过期的 session_id 又触发
                                    // RESUME → INVALID_SESSION → reconnect 死循环
                                    // 直到撞 MAX_RECONNECT_ATTEMPTS 才退出。
                                    remove_session_file(&account_id, shard_id, shard_count).await;
                                    // Reset the sequence so the outer-loop resume check
                                    // (`saved_session_id.is_some() && last_seq > 0`) sees
                                    // a fresh-session state on the next iteration.
                                    #[allow(unused_assignments)]
                                    {
                                        last_seq = 0;
                                    }
                                    session_active = false;
                                }
                            }
                        }
                        None => {
                            app_warn!(
                                "channel",
                                "qqbot::gateway",
                                "WebSocket disconnected for account '{}', reconnecting",
                                account_id
                            );
                            session_active = false;
                        }
                    }
                }
            }
        }

        // Save session state before reconnect
        {
            let seq = *seq_holder.lock().await;
            last_seq = seq;
            if let Some(ref sid) = saved_session_id {
                save_session(&account_id, shard_id, shard_count, sid, seq);
            }
        }

        // Reconnect with backoff
        if reconnect_attempt >= MAX_RECONNECT_ATTEMPTS {
            app_error!(
                "channel",
                "qqbot::gateway",
                "Max reconnect attempts reached for account '{}', stopping",
                account_id
            );
            break;
        }
        let delay = backoff_duration(reconnect_attempt);
        reconnect_attempt += 1;
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(delay) => {}
        }
    }

    app_info!(
        "channel",
        "qqbot::gateway",
        "Gateway loop ended for account '{}' shard {}/{}",
        account_id,
        shard_id,
        shard_count
    );
}

/// This socket has no ordinary resume file or worker callbacks. Subscribe
/// only to the platform's combined group/C2C intent and drop every non-C2C
/// event before processing. Durable message IDs protect reconnects.
pub(crate) async fn receive_private(
    ws: &mut WsConnection,
    token: &str,
    shard: u64,
    count: u64,
    inbox: &crate::personal_assistant_im::PrivateInbox,
) -> anyhow::Result<()> {
    let millis = recv_hello(ws, &CancellationToken::new())
        .await
        .ok_or_else(|| anyhow::anyhow!("Missing private gateway hello"))?;
    anyhow::ensure!(
        (1000..=300000).contains(&millis),
        "Invalid heartbeat interval"
    );
    let mut identify = identify_payload(token, shard, count);
    identify["d"]["intents"] = serde_json::json!(1_u64 << 25);
    ws.send_json(&identify).await?;
    let mut heartbeat = tokio::time::interval(std::time::Duration::from_millis(millis));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut sequence = None::<u64>;
    let mut pending = false;
    loop {
        let text = tokio::select! {
            biased;
            _=heartbeat.tick()=>{
                anyhow::ensure!(!pending,"Private gateway missed heartbeat");
                ws.send_json(&serde_json::json!({"op":opcode::HEARTBEAT,"d":sequence})).await?;
                pending=true;
                continue;
            }
            text=ws.recv_text()=>text.ok_or_else(||anyhow::anyhow!("Private gateway closed"))?,
        };
        let msg: serde_json::Value = serde_json::from_str(&text)?;
        match msg["op"].as_u64() {
            Some(opcode::RECONNECT | opcode::INVALID_SESSION) => {
                anyhow::bail!("Private gateway reconnect")
            }
            Some(opcode::HEARTBEAT_ACK) => pending = false,
            Some(opcode::DISPATCH) => {
                if msg["t"] == "C2C_MESSAGE_CREATE" {
                    inbox.dispatch(&msg).await?;
                }
                sequence = msg["s"].as_u64().or(sequence);
            }
            _ => (),
        }
    }
}

/// Receive the HELLO message (op=10) and extract heartbeat_interval.
async fn recv_hello(ws: &mut WsConnection, cancel: &CancellationToken) -> Option<u64> {
    let timeout = std::time::Duration::from_secs(30);
    tokio::select! {
        _ = cancel.cancelled() => None,
        result = tokio::time::timeout(timeout, ws.recv_text()) => {
            match result {
                Ok(Some(text)) => {
                    let msg: serde_json::Value = serde_json::from_str(&text).ok()?;
                    let op = msg.get("op")?.as_u64()?;
                    if op != opcode::HELLO {
                        app_warn!(
                            "channel",
                            "qqbot::gateway",
                            "Expected HELLO (op=10) but got op={}",
                            op
                        );
                        return None;
                    }
                    let interval = msg.get("d")?.get("heartbeat_interval")?.as_u64()?;
                    Some(interval)
                }
                _ => None,
            }
        }
    }
}

/// Result of handling a gateway message.
enum GatewayAction {
    Continue,
    Reconnect,
    ReidentifyAndReconnect,
}

/// Handle a single gateway message.
async fn handle_gateway_message(
    text: &str,
    account_id: &str,
    api: &Arc<QqBotApi>,
    inbound_tx: &mpsc::Sender<InboundEvent>,
    seq_holder: &Arc<tokio::sync::Mutex<u64>>,
    saved_session_id: &mut Option<String>,
) -> GatewayAction {
    let msg: serde_json::Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => {
            app_warn!(
                "channel",
                "qqbot::gateway",
                "Failed to parse gateway message: {}",
                e
            );
            return GatewayAction::Continue;
        }
    };

    let op = msg.get("op").and_then(|v| v.as_u64()).unwrap_or(u64::MAX);

    // Update sequence number if present
    if let Some(s) = msg.get("s").and_then(|v| v.as_u64()) {
        let mut seq = seq_holder.lock().await;
        *seq = s;
    }

    match op {
        opcode::DISPATCH => {
            let event_type = msg.get("t").and_then(|v| v.as_str()).unwrap_or("");
            let data = msg.get("d");
            let event_id = msg.get("id").and_then(|v| v.as_str());

            match event_type {
                "READY" => {
                    // Extract session_id and bot info from READY event
                    if let Some(d) = data {
                        if let Some(session_id) = d.get("session_id").and_then(|v| v.as_str()) {
                            *saved_session_id = Some(session_id.to_string());
                            app_info!(
                                "channel",
                                "qqbot::gateway",
                                "READY received for account '{}' (session_id={})",
                                account_id,
                                ha_core::truncate_utf8(session_id, 30)
                            );
                        }
                        if let Some(user) = d.get("user") {
                            let bot_id = user.get("id").and_then(|v| v.as_str()).unwrap_or("?");
                            let bot_name =
                                user.get("username").and_then(|v| v.as_str()).unwrap_or("?");
                            app_info!(
                                "channel",
                                "qqbot::gateway",
                                "Bot identified: {} (id={}) for account '{}'",
                                bot_name,
                                bot_id,
                                account_id
                            );
                        }
                    }
                }
                "RESUMED" => {
                    app_info!(
                        "channel",
                        "qqbot::gateway",
                        "RESUMED successfully for account '{}'",
                        account_id
                    );
                }
                "C2C_MESSAGE_CREATE" => {
                    if let Some(d) = data {
                        if let Some(msg_ctx) = convert_c2c_message(d, account_id, event_id) {
                            api.remember_message_reply_context(&msg_ctx.message_id, event_id)
                                .await;
                            if let Err(e) = inbound_tx.send(InboundEvent::Message(msg_ctx)).await {
                                app_error!(
                                    "channel",
                                    "qqbot::gateway",
                                    "Failed to send C2C inbound message: {}",
                                    e
                                );
                            }
                        }
                    }
                }
                "GROUP_AT_MESSAGE_CREATE" => {
                    if let Some(d) = data {
                        if let Some(msg_ctx) = convert_group_message(d, account_id, event_id) {
                            api.remember_message_reply_context(&msg_ctx.message_id, event_id)
                                .await;
                            if let Err(e) = inbound_tx.send(InboundEvent::Message(msg_ctx)).await {
                                app_error!(
                                    "channel",
                                    "qqbot::gateway",
                                    "Failed to send group inbound message: {}",
                                    e
                                );
                            }
                        }
                    }
                }
                "AT_MESSAGE_CREATE" => {
                    if let Some(d) = data {
                        if let Some(msg_ctx) = convert_channel_message(d, account_id, event_id) {
                            api.remember_message_reply_context(&msg_ctx.message_id, event_id)
                                .await;
                            if let Err(e) = inbound_tx.send(InboundEvent::Message(msg_ctx)).await {
                                app_error!(
                                    "channel",
                                    "qqbot::gateway",
                                    "Failed to send channel inbound message: {}",
                                    e
                                );
                            }
                        }
                    }
                }
                "DIRECT_MESSAGE_CREATE" => {
                    if let Some(d) = data {
                        if let Some(msg_ctx) = convert_dms_message(d, account_id, event_id) {
                            api.remember_message_reply_context(&msg_ctx.message_id, event_id)
                                .await;
                            if let Err(e) = inbound_tx.send(InboundEvent::Message(msg_ctx)).await {
                                app_error!(
                                    "channel",
                                    "qqbot::gateway",
                                    "Failed to send DMS inbound message: {}",
                                    e
                                );
                            }
                        }
                    }
                }
                "INTERACTION_CREATE" => {
                    if let Some(d) = data {
                        // ACK first (Tencent demands < 5 s; otherwise the
                        // gateway considers the click failed and may resend
                        // the same INTERACTION_CREATE).
                        if let Some(interaction_id) = d.get("id").and_then(|v| v.as_str()) {
                            api.remember_event_reply_context(interaction_id, event_id)
                                .await;
                            let api_clone = api.clone();
                            let interaction_id = interaction_id.to_string();
                            tokio::spawn(async move {
                                if let Err(e) = api_clone.ack_interaction(&interaction_id).await {
                                    app_warn!(
                                        "channel",
                                        "qqbot::gateway",
                                        "ack_interaction failed for {}: {}",
                                        ha_core::truncate_utf8(&interaction_id, 30),
                                        e
                                    );
                                }
                            });
                        }

                        let button_data = d
                            .pointer("/data/resolved/button_data")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");

                        // chat_id 拼法必须与 convert_*_message 完全一致
                        // (c2c:{openid} / group:{openid} / channel:{id})
                        // 否则 channel_db.get_chat_type / callback source
                        // validation 命中不到先前 inbound 写的行。
                        let chat_type_field =
                            d.get("chat_type").and_then(|v| v.as_u64()).unwrap_or(0);
                        let chat_id = match chat_type_field {
                            1 => d
                                .pointer("/data/resolved/user_openid")
                                .or_else(|| d.get("user_openid"))
                                .and_then(|v| v.as_str())
                                .map(|u| format!("c2c:{}", u))
                                .unwrap_or_default(),
                            2 => d
                                .get("group_openid")
                                .and_then(|v| v.as_str())
                                .map(|g| format!("group:{}", g))
                                .unwrap_or_default(),
                            _ => d
                                .get("channel_id")
                                .and_then(|v| v.as_str())
                                .map(|c| format!("channel:{}", c))
                                .unwrap_or_default(),
                        };

                        if let Some(rest) = button_data.strip_prefix("slash:") {
                            let sender_id = d
                                .pointer("/data/resolved/user_id")
                                .or_else(|| d.pointer("/data/resolved/user_openid"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let message_id = d
                                .get("id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();

                            crate::channel::worker::slash_callback::inject_slash_callback(
                                ChannelId::QqBot,
                                account_id,
                                &chat_id,
                                None,
                                &sender_id,
                                &message_id,
                                rest,
                                inbound_tx,
                                "qqbot::gateway",
                            )
                            .await;
                        } else if !button_data.is_empty() {
                            crate::channel::worker::ask_user::try_dispatch_interactive_callback(
                                button_data,
                                "qqbot::gateway",
                                Some(crate::channel::worker::ask_user::InteractiveCallbackSource::new(
                                    ChannelId::QqBot,
                                    account_id,
                                    &chat_id,
                                    None,
                                )),
                            );
                        }
                    }
                }
                other => {
                    app_debug!(
                        "channel",
                        "qqbot::gateway",
                        "Ignoring event '{}' for account '{}'",
                        other,
                        account_id
                    );
                }
            }

            GatewayAction::Continue
        }
        opcode::HEARTBEAT => {
            // Server requesting a heartbeat — we already send them on a timer
            app_debug!(
                "channel",
                "qqbot::gateway",
                "Server requested heartbeat for account '{}'",
                account_id
            );
            GatewayAction::Continue
        }
        opcode::RECONNECT => {
            app_info!(
                "channel",
                "qqbot::gateway",
                "Received RECONNECT (op=7) for account '{}', reconnecting",
                account_id
            );
            GatewayAction::Reconnect
        }
        opcode::INVALID_SESSION => {
            // d=false means we must re-identify; d=true means we can resume
            let can_resume = msg.get("d").and_then(|v| v.as_bool()).unwrap_or(false);
            if can_resume {
                app_info!(
                    "channel",
                    "qqbot::gateway",
                    "INVALID_SESSION (resumable) for account '{}', reconnecting with resume",
                    account_id
                );
                GatewayAction::Reconnect
            } else {
                app_info!(
                    "channel",
                    "qqbot::gateway",
                    "INVALID_SESSION (not resumable) for account '{}', re-identifying",
                    account_id
                );
                GatewayAction::ReidentifyAndReconnect
            }
        }
        opcode::HEARTBEAT_ACK => {
            app_debug!(
                "channel",
                "qqbot::gateway",
                "Heartbeat ACK received for account '{}'",
                account_id
            );
            GatewayAction::Continue
        }
        _ => {
            app_debug!(
                "channel",
                "qqbot::gateway",
                "Unknown opcode {} for account '{}'",
                op,
                account_id
            );
            GatewayAction::Continue
        }
    }
}

/// Strip QQ mention tags like `<@!bot_id>` from message content.
fn strip_mention_tags(content: &str) -> String {
    let mut result = String::with_capacity(content.len());
    let mut chars = content.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '<' && chars.peek() == Some(&'@') {
            // Skip until we find '>'
            let mut found_close = false;
            for c in chars.by_ref() {
                if c == '>' {
                    found_close = true;
                    break;
                }
            }
            if !found_close {
                // Unclosed tag — output what we skipped
                result.push('<');
                result.push('@');
                continue;
            }

            while chars.peek().is_some_and(|c| c.is_whitespace()) {
                chars.next();
            }

            let result_ends_with_space = result.chars().last().is_some_and(char::is_whitespace);
            if !result.is_empty() && !result_ends_with_space && chars.peek().is_some() {
                result.push(' ');
            }
        } else {
            result.push(ch);
        }
    }

    result.trim().to_string()
}

fn raw_with_event_id(d: &serde_json::Value, event_id: Option<&str>) -> serde_json::Value {
    let mut raw = d.clone();
    if let Some(event_id) = event_id.filter(|id| !id.is_empty()) {
        raw["event_id"] = serde_json::Value::String(event_id.to_string());
    }
    raw
}

/// Convert a C2C_MESSAGE_CREATE event to MsgContext.
fn convert_c2c_message(
    d: &serde_json::Value,
    account_id: &str,
    event_id: Option<&str>,
) -> Option<MsgContext> {
    let message_id = d.get("id").and_then(|v| v.as_str())?.to_string();
    let user_openid = d
        .get("author")
        .and_then(|a| a.get("user_openid"))
        .and_then(|v| v.as_str())?
        .to_string();

    let content = d
        .get("content")
        .and_then(|v| v.as_str())
        .map(strip_mention_tags)
        .unwrap_or_default();

    let timestamp = parse_qq_timestamp(d.get("timestamp").and_then(|v| v.as_str()))
        .unwrap_or_else(chrono::Utc::now);

    Some(MsgContext {
        channel_id: ChannelId::QqBot,
        account_id: account_id.to_string(),
        sender_id: user_openid.clone(),
        sender_name: None,
        sender_username: None,
        sender_tenant_id: None,
        chat_id: format!("c2c:{}", user_openid),
        chat_type: ChatType::Dm,
        chat_title: None,
        thread_id: None,
        message_id,
        text: if content.is_empty() {
            None
        } else {
            Some(content)
        },
        media: Vec::new(),
        reply_to_message_id: None,
        timestamp,
        was_mentioned: false,
        raw: {
            let mut r = raw_with_event_id(d, event_id);
            crate::channel::inbound_media_common::embed_pending_refs(
                &mut r,
                super::inbound_media::parse_message_attachments(d),
            );
            r
        },
    })
}

/// Convert a GROUP_AT_MESSAGE_CREATE event to MsgContext.
fn convert_group_message(
    d: &serde_json::Value,
    account_id: &str,
    event_id: Option<&str>,
) -> Option<MsgContext> {
    let message_id = d.get("id").and_then(|v| v.as_str())?.to_string();
    let group_openid = d.get("group_openid").and_then(|v| v.as_str())?.to_string();

    let member_openid = d
        .get("author")
        .and_then(|a| a.get("member_openid"))
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();

    let content = d
        .get("content")
        .and_then(|v| v.as_str())
        .map(strip_mention_tags)
        .unwrap_or_default();

    let timestamp = parse_qq_timestamp(d.get("timestamp").and_then(|v| v.as_str()))
        .unwrap_or_else(chrono::Utc::now);

    Some(MsgContext {
        channel_id: ChannelId::QqBot,
        account_id: account_id.to_string(),
        sender_id: member_openid,
        sender_name: None,
        sender_username: None,
        sender_tenant_id: None,
        chat_id: format!("group:{}", group_openid),
        chat_type: ChatType::Group,
        chat_title: None,
        thread_id: None,
        message_id,
        text: if content.is_empty() {
            None
        } else {
            Some(content)
        },
        media: Vec::new(),
        reply_to_message_id: None,
        timestamp,
        was_mentioned: true, // GROUP_AT means bot was @mentioned
        raw: {
            let mut r = raw_with_event_id(d, event_id);
            crate::channel::inbound_media_common::embed_pending_refs(
                &mut r,
                super::inbound_media::parse_message_attachments(d),
            );
            r
        },
    })
}

/// Convert an AT_MESSAGE_CREATE event to MsgContext (guild channel).
fn convert_channel_message(
    d: &serde_json::Value,
    account_id: &str,
    event_id: Option<&str>,
) -> Option<MsgContext> {
    let message_id = d.get("id").and_then(|v| v.as_str())?.to_string();
    let channel_id_str = d.get("channel_id").and_then(|v| v.as_str())?.to_string();

    let author_id = d
        .get("author")
        .and_then(|a| a.get("id"))
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();

    let author_name = d
        .get("author")
        .and_then(|a| a.get("username"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let content = d
        .get("content")
        .and_then(|v| v.as_str())
        .map(strip_mention_tags)
        .unwrap_or_default();

    let timestamp = parse_qq_timestamp(d.get("timestamp").and_then(|v| v.as_str()))
        .unwrap_or_else(chrono::Utc::now);

    Some(MsgContext {
        channel_id: ChannelId::QqBot,
        account_id: account_id.to_string(),
        sender_id: author_id,
        sender_name: author_name,
        sender_username: None,
        sender_tenant_id: None,
        chat_id: format!("channel:{}", channel_id_str),
        chat_type: ChatType::Channel,
        chat_title: None,
        thread_id: None,
        message_id,
        text: if content.is_empty() {
            None
        } else {
            Some(content)
        },
        media: Vec::new(),
        reply_to_message_id: None,
        timestamp,
        was_mentioned: true, // AT_MESSAGE means bot was @mentioned
        raw: {
            let mut r = raw_with_event_id(d, event_id);
            crate::channel::inbound_media_common::embed_pending_refs(
                &mut r,
                super::inbound_media::parse_message_attachments(d),
            );
            r
        },
    })
}

/// Convert a DIRECT_MESSAGE_CREATE event to MsgContext (guild DM).
fn convert_dms_message(
    d: &serde_json::Value,
    account_id: &str,
    event_id: Option<&str>,
) -> Option<MsgContext> {
    let message_id = d.get("id").and_then(|v| v.as_str())?.to_string();
    let guild_id = d.get("guild_id").and_then(|v| v.as_str())?.to_string();

    let author_id = d
        .get("author")
        .and_then(|a| a.get("id"))
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();

    let author_name = d
        .get("author")
        .and_then(|a| a.get("username"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let content = d
        .get("content")
        .and_then(|v| v.as_str())
        .map(strip_mention_tags)
        .unwrap_or_default();

    let timestamp = parse_qq_timestamp(d.get("timestamp").and_then(|v| v.as_str()))
        .unwrap_or_else(chrono::Utc::now);

    Some(MsgContext {
        channel_id: ChannelId::QqBot,
        account_id: account_id.to_string(),
        sender_id: author_id,
        sender_name: author_name,
        sender_username: None,
        sender_tenant_id: None,
        chat_id: format!("dms:{}", guild_id),
        chat_type: ChatType::Dm,
        chat_title: None,
        thread_id: None,
        message_id,
        text: if content.is_empty() {
            None
        } else {
            Some(content)
        },
        media: Vec::new(),
        reply_to_message_id: None,
        timestamp,
        was_mentioned: false,
        raw: {
            let mut r = raw_with_event_id(d, event_id);
            crate::channel::inbound_media_common::embed_pending_refs(
                &mut r,
                super::inbound_media::parse_message_attachments(d),
            );
            r
        },
    })
}

/// Parse a QQ Bot timestamp string (ISO 8601 format) into a DateTime<Utc>.
pub(crate) fn parse_qq_timestamp(ts: Option<&str>) -> Option<chrono::DateTime<chrono::Utc>> {
    let ts = ts?;
    // QQ Bot timestamps can be ISO 8601 format
    chrono::DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .or_else(|| {
            // Try parsing without timezone
            chrono::NaiveDateTime::parse_from_str(ts, "%Y-%m-%dT%H:%M:%S")
                .ok()
                .map(|ndt| ndt.and_utc())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_strip_mention_tags() {
        assert_eq!(strip_mention_tags("<@!12345> hello"), "hello");
        assert_eq!(strip_mention_tags("<@12345> hello"), "hello");
        assert_eq!(strip_mention_tags("hello <@!12345> world"), "hello world");
        assert_eq!(strip_mention_tags("hello<@!12345>world"), "hello world");
        assert_eq!(strip_mention_tags("no mentions here"), "no mentions here");
        assert_eq!(strip_mention_tags(""), "");
    }

    #[test]
    fn test_parse_qq_timestamp() {
        let ts = "2026-04-02T10:30:00+08:00";
        let dt = parse_qq_timestamp(Some(ts));
        assert!(dt.is_some());

        let ts2 = "2026-04-02T02:30:00Z";
        let dt2 = parse_qq_timestamp(Some(ts2));
        assert!(dt2.is_some());
    }

    #[test]
    fn test_parse_qq_timestamp_none() {
        assert!(parse_qq_timestamp(None).is_none());
        assert!(parse_qq_timestamp(Some("invalid")).is_none());
    }

    #[test]
    fn identify_payload_uses_gateway_shard_count_without_properties() {
        let payload = identify_payload("token-1", 2, 4);

        assert_eq!(payload["op"], opcode::IDENTIFY);
        assert_eq!(payload["d"]["token"], "QQBot token-1");
        assert_eq!(payload["d"]["intents"], GATEWAY_INTENTS);
        assert_eq!(payload["d"]["shard"], serde_json::json!([2, 4]));
        assert!(payload["d"].get("properties").is_none());
    }

    #[test]
    fn identify_start_delay_respects_concurrency_window() {
        assert_eq!(
            identify_start_delay(0, 2),
            std::time::Duration::from_secs(0)
        );
        assert_eq!(
            identify_start_delay(1, 2),
            std::time::Duration::from_secs(0)
        );
        assert_eq!(
            identify_start_delay(2, 2),
            std::time::Duration::from_secs(5)
        );
        assert_eq!(
            identify_start_delay(3, 2),
            std::time::Duration::from_secs(5)
        );
    }

    #[test]
    fn raw_with_event_id_preserves_gateway_event_id() {
        let raw = raw_with_event_id(&serde_json::json!({"id": "msg-1"}), Some("event-1"));

        assert_eq!(raw["id"], "msg-1");
        assert_eq!(raw["event_id"], "event-1");
    }
}
