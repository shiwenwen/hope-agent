use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use prost::Message as _;
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio::time::Instant as TokioInstant;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::channel::worker::ask_user::{
    callback_unavailable, handle_interactive_callback, CallbackFeedback, InteractiveCallbackSource,
};
use crate::channel::ws;
use ha_core::channel::types::*;

use super::api::FeishuApi;
use super::data_cache::DataCache;
use super::inbound_events;
use super::inbound_media;
use super::proto::{Frame, Header};
use super::HOPE_CALLBACK_KEY;

/// Maximum number of consecutive reconnection attempts before giving up.
const MAX_RECONNECT_ATTEMPTS: usize = 50;

// pbbp2 Frame.method values
const METHOD_CONTROL: i32 = 0;
const METHOD_DATA: i32 = 1;

// pbbp2 Frame.headers keys
const HK_TYPE: &str = "type";
const HK_SUM: &str = "sum";
const HK_SEQ: &str = "seq";
const HK_MESSAGE_ID: &str = "message_id";
const HK_BIZ_RT: &str = "biz_rt";

// Frame headers[type] values
const TY_PING: &str = "ping";
const TY_PONG: &str = "pong";
const TY_EVENT: &str = "event";
const TY_CARD: &str = "card";

// ── Event deserialization types ─────────────────────────────────

#[derive(Debug, Deserialize)]
struct FeishuWsEvent {
    #[serde(default)]
    header: Option<EventHeader>,
    #[serde(default)]
    event: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct EventHeader {
    event_type: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MessageReceiveEvent {
    sender: Option<SenderInfo>,
    message: Option<MessageInfo>,
}

#[derive(Debug, Deserialize)]
struct SenderInfo {
    sender_id: Option<SenderIdInfo>,
    #[allow(dead_code)]
    sender_type: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SenderIdInfo {
    open_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MessageInfo {
    message_id: Option<String>,
    chat_id: Option<String>,
    chat_type: Option<String>,
    content: Option<String>,
    message_type: Option<String>,
    #[serde(default)]
    mentions: Option<Vec<MentionInfo>>,
}

#[derive(Debug, Deserialize)]
struct MentionInfo {
    id: Option<MentionId>,
}

#[derive(Debug, Deserialize)]
struct MentionId {
    open_id: Option<String>,
}

/// Content payload for text messages.
#[derive(Debug, Deserialize)]
struct TextContent {
    text: Option<String>,
}

/// Server-pushed runtime parameters carried in pong payloads. We only consume
/// `PingInterval`; serde silently drops the other ClientConfig fields
/// (`ReconnectCount` / `ReconnectInterval` / `ReconnectNonce`).
#[derive(Debug, Default, Deserialize)]
struct PongPayload {
    #[serde(rename = "PingInterval", default)]
    ping_interval: Option<u64>,
}

/// Run the Feishu WebSocket gateway event loop.
///
/// Connects to Feishu's long-connection WebSocket endpoint and listens for
/// inbound events (primarily `im.message.receive_v1`). The wire format is
/// pbbp2 protobuf frames: `method=0` for control (ping/pong), `method=1` for
/// data (event/card). Data payloads are UTF-8 JSON. Every data frame must be
/// acknowledged with a response frame or the server treats it as undelivered.
///
/// Automatically reconnects with exponential backoff on disconnection.
pub async fn run_feishu_gateway(
    api: Arc<FeishuApi>,
    account_id: String,
    bot_open_id: String,
    inbound_tx: mpsc::Sender<InboundEvent>,
    cancel: CancellationToken,
) {
    let mut reconnect_attempts: usize = 0;

    loop {
        if cancel.is_cancelled() {
            app_info!(
                "channel",
                "feishu:gateway",
                "[{}] Gateway shutdown requested",
                account_id
            );
            return;
        }

        let endpoint = match api.get_ws_endpoint().await {
            Ok(info) => {
                reconnect_attempts = 0;
                info
            }
            Err(e) => {
                reconnect_attempts += 1;
                if reconnect_attempts > MAX_RECONNECT_ATTEMPTS {
                    app_error!(
                        "channel",
                        "feishu:gateway",
                        "[{}] Exceeded max reconnect attempts ({}), giving up: {}",
                        account_id,
                        MAX_RECONNECT_ATTEMPTS,
                        e
                    );
                    return;
                }
                let backoff = ws::backoff_duration(reconnect_attempts.saturating_sub(1));
                app_warn!(
                    "channel",
                    "feishu:gateway",
                    "[{}] Failed to get WS endpoint (attempt {}): {}. Retrying in {:?}",
                    account_id,
                    reconnect_attempts,
                    e,
                    backoff
                );
                tokio::select! {
                    _ = tokio::time::sleep(backoff) => continue,
                    _ = cancel.cancelled() => return,
                }
            }
        };

        // service_id is embedded in the endpoint URL's query string and is
        // required to address ping frames to the correct gateway service.
        let service_id = parse_service_id(&endpoint.url);

        app_info!(
            "channel",
            "feishu:gateway",
            "[{}] Connecting to WebSocket endpoint (service_id={}, ping={}s)",
            account_id,
            service_id,
            endpoint.ping_interval.as_secs()
        );

        let mut conn = match ws::WsConnection::connect(&endpoint.url).await {
            Ok(c) => c,
            Err(e) => {
                reconnect_attempts += 1;
                if reconnect_attempts > MAX_RECONNECT_ATTEMPTS {
                    app_error!(
                        "channel",
                        "feishu:gateway",
                        "[{}] Exceeded max reconnect attempts after WS connect failure, giving up",
                        account_id
                    );
                    return;
                }
                let backoff = ws::backoff_duration(reconnect_attempts.saturating_sub(1));
                app_warn!(
                    "channel",
                    "feishu:gateway",
                    "[{}] WebSocket connect failed (attempt {}): {}. Retrying in {:?}",
                    account_id,
                    reconnect_attempts,
                    e,
                    backoff
                );
                tokio::select! {
                    _ = tokio::time::sleep(backoff) => continue,
                    _ = cancel.cancelled() => return,
                }
            }
        };

        app_info!(
            "channel",
            "feishu:gateway",
            "[{}] WebSocket connected, listening for events",
            account_id
        );
        reconnect_attempts = 0;

        // Track the next ping deadline explicitly (rather than via
        // `tokio::time::interval`) so a pong-driven interval update can take
        // effect on the very next tick instead of waiting out the old slot.
        let mut current_interval = endpoint.ping_interval;
        let mut next_ping_at = TokioInstant::now() + current_interval;

        // Per-connection shard cache for sum>1 events. Discarded on disconnect
        // — in-flight shards from a dead connection are unrecoverable anyway.
        let cache = DataCache::new();

        loop {
            enum Action {
                Frame(Vec<u8>),
                SendPing,
                Disconnected,
                Cancelled,
            }

            let action = tokio::select! {
                biased;
                _ = cancel.cancelled() => Action::Cancelled,
                _ = tokio::time::sleep_until(next_ping_at) => Action::SendPing,
                bytes = conn.recv_binary() => match bytes {
                    Some(b) => Action::Frame(b),
                    None => Action::Disconnected,
                },
            };

            match action {
                Action::Cancelled => {
                    app_info!(
                        "channel",
                        "feishu:gateway",
                        "[{}] Shutdown requested, closing WebSocket",
                        account_id
                    );
                    conn.close().await;
                    return;
                }
                Action::SendPing => {
                    let frame = build_ping_frame(service_id);
                    if let Err(e) = conn.send_binary(encode_frame(&frame)).await {
                        app_warn!(
                            "channel",
                            "feishu:gateway",
                            "[{}] Ping send failed, will reconnect: {}",
                            account_id,
                            e
                        );
                        break;
                    }
                    next_ping_at = TokioInstant::now() + current_interval;
                }
                Action::Frame(bytes) => {
                    match handle_frame(
                        &bytes,
                        &mut conn,
                        &cache,
                        &account_id,
                        &bot_open_id,
                        &inbound_tx,
                    )
                    .await
                    {
                        Ok(Some(new_interval)) if new_interval != current_interval => {
                            app_info!(
                                "channel",
                                "feishu:gateway",
                                "[{}] Server-updated ping interval: {}s → {}s",
                                account_id,
                                current_interval.as_secs(),
                                new_interval.as_secs()
                            );
                            current_interval = new_interval;
                            // Reschedule from now so the new cadence applies
                            // immediately rather than waiting out the old slot.
                            next_ping_at = TokioInstant::now() + current_interval;
                        }
                        Ok(_) => {}
                        Err(e) => {
                            app_debug!(
                                "channel",
                                "feishu:gateway",
                                "[{}] Frame handling error: {}",
                                account_id,
                                e
                            );
                        }
                    }
                }
                Action::Disconnected => {
                    app_warn!(
                        "channel",
                        "feishu:gateway",
                        "[{}] WebSocket connection closed, will reconnect",
                        account_id
                    );
                    break;
                }
            }
        }

        // Disconnected — reconnect after backoff
        reconnect_attempts += 1;
        if reconnect_attempts > MAX_RECONNECT_ATTEMPTS {
            app_error!(
                "channel",
                "feishu:gateway",
                "[{}] Exceeded max reconnect attempts ({}), giving up",
                account_id,
                MAX_RECONNECT_ATTEMPTS
            );
            return;
        }
        let backoff = ws::backoff_duration(reconnect_attempts.saturating_sub(1));
        app_warn!(
            "channel",
            "feishu:gateway",
            "[{}] Reconnecting in {:?} (attempt {})",
            account_id,
            backoff,
            reconnect_attempts
        );
        tokio::select! {
            _ = tokio::time::sleep(backoff) => {}
            _ = cancel.cancelled() => return,
        }
    }
}

/// The private path shares the wire protocol only. It never creates an IM
/// account, processes card actions or hands unfiltered events to a worker.
pub(crate) async fn receive_private(
    conn: &mut ws::WsConnection,
    endpoint: &super::api::WsEndpointInfo,
    inbox: &crate::personal_assistant_im::PrivateInbox,
) -> anyhow::Result<()> {
    let service = parse_service_id(&endpoint.url);
    let cache = DataCache::new();
    let mut interval = endpoint
        .ping_interval
        .clamp(Duration::from_secs(1), Duration::from_secs(300));
    let mut next = TokioInstant::now() + interval;
    let mut awaiting_pong = false;
    loop {
        let bytes = tokio::select! {
            biased;
            _=tokio::time::sleep_until(next)=>{
                anyhow::ensure!(!awaiting_pong,"Private gateway missed pong");
                conn.send_binary(encode_frame(&build_ping_frame(service))).await?;
                awaiting_pong=true;
                next=TokioInstant::now()+interval;
                continue;
            }
            bytes=conn.recv_binary()=>bytes.ok_or_else(||anyhow::anyhow!("Private gateway closed"))?,
        };
        let started = TokioInstant::now();
        let mut frame = Frame::decode(&bytes[..])?;
        match frame.method {
            METHOD_CONTROL if find_header(&frame, HK_TYPE) == Some(TY_PONG) => {
                awaiting_pong = false;
                if let Some(updated) = handle_control_frame(&frame) {
                    interval = updated.clamp(Duration::from_secs(1), Duration::from_secs(300));
                    next = TokioInstant::now() + interval;
                }
            }
            METHOD_DATA => {
                if find_header(&frame, HK_TYPE) == Some(TY_EVENT) {
                    let sum = header_num::<usize>(&frame, HK_SUM, 1);
                    match resolve_payload(&mut frame, sum, &cache, "private") {
                        ResolvedPayload::Ready(bytes) => {
                            if let Ok(data) = serde_json::from_slice(&bytes) {
                                // A transient DB failure must not acknowledge uncommitted work.
                                inbox.dispatch(&data).await?;
                            }
                        }
                        ResolvedPayload::Pending => continue,
                        ResolvedPayload::Drop => (),
                    }
                }
                send_ack(conn, frame, 200, None, started).await?;
            }
            _ => (),
        }
    }
}

/// Parse `service_id` from the WS endpoint URL's query string. Defaults to 1
/// if unparseable — Feishu always sets it, but a sane default keeps the loop
/// running rather than crashing on a malformed URL.
fn parse_service_id(url: &str) -> i32 {
    Url::parse(url)
        .ok()
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "service_id")
                .and_then(|(_, v)| v.parse().ok())
        })
        .unwrap_or(1)
}

fn header(key: &str, value: impl Into<String>) -> Header {
    Header {
        key: key.to_string(),
        value: value.into(),
    }
}

fn find_header<'a>(frame: &'a Frame, key: &str) -> Option<&'a str> {
    frame
        .headers
        .iter()
        .find(|h| h.key == key)
        .map(|h| h.value.as_str())
}

/// Lookup a numeric header (`sum` / `seq`) with parse-or-default semantics.
fn header_num<T: FromStr>(frame: &Frame, key: &str, default: T) -> T {
    find_header(frame, key)
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
}

fn build_ping_frame(service_id: i32) -> Frame {
    Frame {
        seq_id: 0,
        log_id: 0,
        service: service_id,
        method: METHOD_CONTROL,
        headers: vec![header(HK_TYPE, TY_PING)],
        payload_encoding: String::new(),
        payload_type: String::new(),
        payload: Vec::new(),
        log_id_new: String::new(),
    }
}

fn encode_frame(frame: &Frame) -> Vec<u8> {
    let mut buf = Vec::with_capacity(frame.encoded_len());
    // prost encode is infallible into Vec<u8> (no buffer overflow possible).
    frame.encode(&mut buf).expect("prost encode infallible");
    buf
}

/// Decode a single inbound frame and dispatch by method.
///
/// Returns `Ok(Some(new_interval))` when the frame was a pong carrying an
/// updated `PingInterval` — caller reschedules the heartbeat. `Ok(None)` for
/// any other case (control without interval change, data event, unknown
/// method).
///
/// - control + pong → parse `PingInterval`, return `Some(_)` if it differs
/// - control + ping → noop (server probe)
/// - data + event/card → parse JSON (merging shards if sum>1), dispatch, ack
async fn handle_frame(
    bytes: &[u8],
    conn: &mut ws::WsConnection,
    cache: &DataCache,
    account_id: &str,
    bot_open_id: &str,
    inbound_tx: &mpsc::Sender<InboundEvent>,
) -> anyhow::Result<Option<Duration>> {
    let frame =
        Frame::decode(bytes).map_err(|e| anyhow::anyhow!("Failed to decode pbbp2 frame: {}", e))?;

    match frame.method {
        METHOD_CONTROL => Ok(handle_control_frame(&frame)),
        METHOD_DATA => {
            handle_data_frame(frame, conn, cache, account_id, bot_open_id, inbound_tx).await?;
            Ok(None)
        }
        other => {
            app_debug!(
                "channel",
                "feishu:gateway",
                "[{}] Ignoring frame with unknown method: {}",
                account_id,
                other
            );
            Ok(None)
        }
    }
}

/// Handle a control frame (ping/pong). Returns a fresh `Duration` if the
/// frame is a pong whose payload carries a non-zero `PingInterval`.
fn handle_control_frame(frame: &Frame) -> Option<Duration> {
    let ty = find_header(frame, HK_TYPE)?;
    if ty != TY_PONG {
        return None;
    }
    if frame.payload.is_empty() {
        return None;
    }
    let payload_str = std::str::from_utf8(&frame.payload).ok()?;
    let parsed: PongPayload = serde_json::from_str(payload_str).ok()?;
    parsed
        .ping_interval
        .filter(|n| *n > 0)
        .map(Duration::from_secs)
}

/// Outcome of resolving a data frame's payload (single shard or sharded
/// reassembly). `Pending` and `Drop` both still need an ack; only `Ready`
/// triggers dispatch.
enum ResolvedPayload {
    Ready(Vec<u8>),
    Pending,
    Drop,
}

/// Move the payload out of `frame` and either return it directly (sum<=1)
/// or feed it into the shard cache and return the merged result if complete.
fn resolve_payload(
    frame: &mut Frame,
    sum: usize,
    cache: &DataCache,
    account_id: &str,
) -> ResolvedPayload {
    let payload = std::mem::take(&mut frame.payload);
    if sum <= 1 {
        return ResolvedPayload::Ready(payload);
    }
    let seq = header_num::<usize>(frame, HK_SEQ, 0);
    let message_id = find_header(frame, HK_MESSAGE_ID).unwrap_or("");
    if message_id.is_empty() {
        app_warn!(
            "channel",
            "feishu:gateway",
            "[{}] Sharded frame missing message_id (sum={}, seq={}); dropping",
            account_id,
            sum,
            seq
        );
        return ResolvedPayload::Drop;
    }
    match cache.merge(message_id, sum, seq, payload) {
        Some(merged) => {
            app_debug!(
                "channel",
                "feishu:gateway",
                "[{}] Merged sharded event (message_id={}, sum={})",
                account_id,
                message_id,
                sum
            );
            ResolvedPayload::Ready(merged)
        }
        None => ResolvedPayload::Pending,
    }
}

async fn handle_data_frame(
    mut frame: Frame,
    conn: &mut ws::WsConnection,
    cache: &DataCache,
    account_id: &str,
    bot_open_id: &str,
    inbound_tx: &mpsc::Sender<InboundEvent>,
) -> anyhow::Result<()> {
    let started_at = TokioInstant::now();
    let ty = find_header(&frame, HK_TYPE).unwrap_or("");
    if ty != TY_EVENT && ty != TY_CARD {
        try_send_ack(conn, frame, 200, None, account_id, started_at).await;
        return Ok(());
    }

    let sum = header_num::<usize>(&frame, HK_SUM, 1);

    let payload_bytes = match resolve_payload(&mut frame, sum, cache, account_id) {
        ResolvedPayload::Ready(bytes) => bytes,
        ResolvedPayload::Pending => {
            // Mid-shard: do NOT ack. The gateway delivers a sharded event
            // exactly once and waits for ack on the final shard's response.
            // Acking now would mark a not-yet-assembled (and not-yet-
            // dispatched) event as delivered — if any later shard arrives
            // malformed or dispatch fails, the gateway never resends the
            // complete event and we silently drop it. Mirrors official SDK
            // (`handleEventData` returns when `mergedData` is null).
            return Ok(());
        }
        ResolvedPayload::Drop => {
            try_send_ack(conn, frame, 200, None, account_id, started_at).await;
            return Ok(());
        }
    };

    let payload_str = std::str::from_utf8(&payload_bytes)
        .map_err(|e| anyhow::anyhow!("Non-UTF8 event payload: {}", e))?;
    let parsed: FeishuWsEvent = serde_json::from_str(payload_str)
        .map_err(|e| anyhow::anyhow!("Failed to parse Feishu WS event: {}", e))?;

    let event_type = parsed
        .header
        .as_ref()
        .and_then(|h| h.event_type.as_deref())
        .unwrap_or("");

    let dispatch_result: anyhow::Result<Option<serde_json::Value>> = match event_type {
        "im.message.receive_v1" => {
            if let Some(event_data) = parsed.event {
                handle_message_event(event_data, account_id, bot_open_id, inbound_tx)
                    .await
                    .map(|_| None)
            } else {
                Ok(None)
            }
        }
        "card.action.trigger" => {
            if let Some(event_data) = parsed.event {
                Ok(handle_card_action(&event_data, account_id, inbound_tx).await)
            } else {
                Ok(None)
            }
        }
        _ => {
            // Try the non-message event dispatcher (reactions / recalls /
            // read receipts / membership / chat lifecycle). Returns false
            // if the event_type isn't one we surface yet — fall through to
            // the debug log so unknown events stay diagnosable.
            if let Some(event_data) = parsed.event {
                let recognized = inbound_events::try_dispatch_non_message(
                    event_type, event_data, account_id, inbound_tx,
                )
                .await;
                if !recognized {
                    app_debug!(
                        "channel",
                        "feishu:gateway",
                        "[{}] Ignoring event type: {}",
                        account_id,
                        event_type
                    );
                }
            } else {
                app_debug!(
                    "channel",
                    "feishu:gateway",
                    "[{}] Ignoring event type with empty payload: {}",
                    account_id,
                    event_type
                );
            }
            Ok(None)
        }
    };

    let code = if dispatch_result.is_ok() { 200 } else { 500 };
    let response_data = dispatch_result.as_ref().ok().and_then(|data| data.as_ref());
    try_send_ack(conn, frame, code, response_data, account_id, started_at).await;
    dispatch_result.map(|_| ())
}

/// Send an ack and log on failure rather than swallowing the error — failure
/// here usually means the WS write half is broken, which the receive loop
/// will pick up as a `None` from `recv_binary` shortly. Logging makes the
/// causal chain visible to operators / agent self-diagnosis.
async fn try_send_ack(
    conn: &mut ws::WsConnection,
    src: Frame,
    code: i32,
    response_data: Option<&serde_json::Value>,
    account_id: &str,
    started_at: TokioInstant,
) {
    if let Err(e) = send_ack(conn, src, code, response_data, started_at).await {
        app_warn!(
            "channel",
            "feishu:gateway",
            "[{}] Ack send failed: {}",
            account_id,
            e
        );
    }
}

/// Send a data-frame acknowledgement back to the gateway. Mirrors the official
/// SDK's response shape: same headers + `biz_rt`, payload `{"code":<n>}` and
/// optional base64-encoded `data` for card-action response payloads.
/// Consumes `src` so headers / log_id_new can be moved instead of cloned.
async fn send_ack(
    conn: &mut ws::WsConnection,
    src: Frame,
    code: i32,
    response_data: Option<&serde_json::Value>,
    started_at: TokioInstant,
) -> anyhow::Result<()> {
    let ack = build_ack_frame(src, code, response_data, started_at.elapsed().as_millis());

    conn.send_binary(encode_frame(&ack)).await
}

fn build_ack_frame(
    src: Frame,
    code: i32,
    response_data: Option<&serde_json::Value>,
    biz_rt_ms: u128,
) -> Frame {
    let mut headers = src.headers;
    headers.push(header(HK_BIZ_RT, biz_rt_ms.to_string()));

    let payload = build_ack_payload(code, response_data);

    Frame {
        seq_id: src.seq_id,
        log_id: src.log_id,
        service: src.service,
        method: METHOD_DATA,
        headers,
        payload_encoding: String::new(),
        payload_type: String::new(),
        payload,
        log_id_new: src.log_id_new,
    }
}

fn build_ack_payload(code: i32, response_data: Option<&serde_json::Value>) -> Vec<u8> {
    let mut payload = serde_json::json!({ "code": code });
    if let Some(data) = response_data {
        payload["data"] = serde_json::Value::String(
            base64::engine::general_purpose::STANDARD.encode(data.to_string().as_bytes()),
        );
    }
    payload.to_string().into_bytes()
}

/// Process an `im.message.receive_v1` event and forward as MsgContext.
///
/// Media parsing happens here (cheap, sync) but downloads are deferred —
/// the parsed refs ride along inside the outgoing `MsgContext.raw` and the
/// dispatcher invokes `ChannelPlugin::materialize_pending_media` only after
/// access + mention gating clears. This keeps the WS event-data ack on
/// schedule (the gateway expects sub-second turnaround) and avoids
/// downloading attachments from messages that were never going to be
/// processed (e.g. a non-mentioned image in a group chat).
async fn handle_message_event(
    event_data: serde_json::Value,
    account_id: &str,
    bot_open_id: &str,
    inbound_tx: &mpsc::Sender<InboundEvent>,
) -> anyhow::Result<()> {
    let evt: MessageReceiveEvent = serde_json::from_value(event_data.clone())
        .map_err(|e| anyhow::anyhow!("Failed to parse message receive event: {}", e))?;

    let sender = evt
        .sender
        .ok_or_else(|| anyhow::anyhow!("Missing sender in message event"))?;
    let message = evt
        .message
        .ok_or_else(|| anyhow::anyhow!("Missing message in message event"))?;

    let sender_id = sender.sender_id.and_then(|s| s.open_id).unwrap_or_default();

    let chat_id = message.chat_id.unwrap_or_default();
    let message_id = message.message_id.unwrap_or_default();

    // Determine chat type: "p2p" → Dm, "group" → Group
    let chat_type = match message.chat_type.as_deref() {
        Some("p2p") => ChatType::Dm,
        Some("group") => ChatType::Group,
        _ => ChatType::Group, // Default to group for unknown types
    };

    // Parse text content from the message content JSON string
    let text = message.content.as_ref().and_then(|content_str| {
        serde_json::from_str::<TextContent>(content_str)
            .ok()
            .and_then(|tc| tc.text)
            .map(|t| clean_mention_tags(&t))
    });

    // Parse media refs (sync, no I/O). Actual download is deferred to
    // the dispatcher via `ChannelPlugin::materialize_pending_media`.
    let pending_media = match (message.message_type.as_deref(), message.content.as_deref()) {
        (Some(msg_type), Some(content_str)) if !message_id.is_empty() => {
            inbound_media::parse_message_media(msg_type, content_str, account_id)
        }
        _ => Vec::new(),
    };

    // Check if the bot was mentioned in this message
    let was_mentioned = message
        .mentions
        .as_ref()
        .map(|mentions| {
            mentions.iter().any(|m| {
                m.id.as_ref()
                    .and_then(|id| id.open_id.as_deref())
                    .map(|oid| oid == bot_open_id)
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false);

    let mut raw = event_data;
    crate::channel::inbound_media_common::embed_pending_refs(&mut raw, pending_media);

    let msg = MsgContext {
        channel_id: ChannelId::Feishu,
        account_id: account_id.to_string(),
        sender_id,
        sender_name: None,
        sender_username: None,
        sender_tenant_id: None,
        chat_id,
        chat_type,
        chat_title: None,
        thread_id: None,
        message_id,
        text,
        media: Vec::new(),
        reply_to_message_id: None,
        timestamp: chrono::Utc::now(),
        was_mentioned,
        raw,
    };

    if let Err(e) = inbound_tx.send(InboundEvent::Message(msg)).await {
        app_warn!(
            "channel",
            "feishu:gateway",
            "[{}] Failed to send inbound message: {}",
            account_id,
            e
        );
    }

    Ok(())
}

/// Clean Feishu @mention placeholder tags from text.
///
/// Feishu uses `@_user_1`, `@_user_2`, etc. as placeholders for @mentions
/// in the text content. This function removes them to produce clean text.
fn clean_mention_tags(text: &str) -> String {
    let mut result = text.to_string();

    // Remove @_user_N patterns (Feishu mention placeholders)
    // These appear as `@_user_1` in the text
    loop {
        let before = result.clone();
        // Match @_user_N optionally followed by a space
        if let Some(start) = result.find("@_user_") {
            let rest = &result[start + 7..]; // skip "@_user_"
                                             // Find where the digits end
            let digit_end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            if digit_end > 0 {
                let end = start + 7 + digit_end;
                // Also consume a trailing space if present
                let final_end = if result.as_bytes().get(end) == Some(&b' ') {
                    end + 1
                } else {
                    end
                };
                result = format!("{}{}", &result[..start], &result[final_end..]);
            }
        }
        if result == before {
            break;
        }
    }

    // Also handle @_all (mention everyone)
    result = result.replace("@_all ", "").replace("@_all", "");

    result.trim().to_string()
}

/// Route a `card.action.trigger` event by `hope_callback` prefix:
/// - `slash:<cmd> <arg>` is re-injected as a synthetic inbound `/cmd arg` via
///   the shared [`crate::channel::worker::slash_callback::inject_slash_callback`]
///   helper (same path as Telegram / Discord / Slack / QQ Bot / LINE / Google
///   Chat) so the worker's normal slash dispatch handles it;
/// - `approval:` / `ask_user:` go straight to the worker's interactive
///   callback dispatcher.
async fn handle_card_action(
    event_data: &serde_json::Value,
    account_id: &str,
    inbound_tx: &mpsc::Sender<InboundEvent>,
) -> Option<serde_json::Value> {
    let Some(value) = extract_hope_callback(event_data) else {
        app_warn!(
            "channel",
            "feishu:gateway",
            "[{}] Unrecognized card action",
            account_id
        );
        return None;
    };

    if let Some(rest) = value.strip_prefix("slash:") {
        let sent = inject_slash_callback(rest, event_data, account_id, inbound_tx).await;
        return Some(if sent {
            let label = ha_core::i18n::pick_locale(
                ha_core::i18n::current_ui_locale(),
                [
                    "已发送命令",
                    "已傳送指令",
                    "Command sent",
                    "コマンドを送信しました",
                    "명령을 보냈습니다",
                    "Comando enviado",
                    "Comando enviado",
                    "Команда отправлена",
                    "تم إرسال الأمر",
                    "Komut gönderildi",
                    "Đã gửi lệnh",
                    "Arahan dihantar",
                ],
            );
            card_action_toast("success", label)
        } else {
            card_action_toast("error", callback_unavailable())
        });
    }

    let chat_id = event_str_at(event_data, "/context/open_chat_id");
    let source = InteractiveCallbackSource::new(ChannelId::Feishu, account_id, chat_id, None)
        .with_sender(event_str_at(event_data, "/operator/open_id"));
    let result = handle_interactive_callback(value, Some(source), "feishu:gateway").await;
    Some(card_action_response(result))
}

fn card_action_response(result: anyhow::Result<CallbackFeedback>) -> serde_json::Value {
    let Ok(feedback) = result else {
        app_warn!("channel", "feishu:gateway", "Card action was not applied");
        return card_action_toast("error", callback_unavailable());
    };
    let mut response = card_action_toast("success", feedback.label());
    // Inline update in the existing WebSocket ACK. No follow-up send, no
    // buttons on a completed card and no Markdown evaluation of the excerpt.
    if let CallbackFeedback::Resolved { label, detail } = feedback {
        let content = if detail.trim().is_empty() {
            label
        } else {
            &detail
        };
        response["card"] = serde_json::json!({
            "type": "raw",
            "data": {
                "schema": "2.0",
                "config": {"update_multi": true},
                "header": {"title": {"tag": "plain_text", "content": label}},
                "body": {"elements": [{
                    "tag": "div",
                    "text": {"tag": "plain_text", "content": content}
                }]}
            }
        });
    }
    response
}

fn card_action_toast(kind: &str, content: &str) -> serde_json::Value {
    serde_json::json!({
        "toast": {
            "type": kind,
            "content": content,
        },
    })
}

/// Take a JSON value at `path` and return it as a `String` (empty if missing
/// or not a string).
fn event_str_at(event_data: &serde_json::Value, path: &str) -> String {
    event_data
        .pointer(path)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

/// Re-inject a `slash:<cmd> <arg>` callback as a synthetic inbound `/cmd arg`.
///
/// Feishu's `card.action.trigger` envelope doesn't carry chat_type — the
/// shared helper resolves it from `channel_conversations` (every arg-picker
/// button is preceded by a real inbound `/cmd` that already wrote the row),
/// falling back to `Dm` if missing.
async fn inject_slash_callback(
    rest: &str,
    event_data: &serde_json::Value,
    account_id: &str,
    inbound_tx: &mpsc::Sender<InboundEvent>,
) -> bool {
    let chat_id = event_str_at(event_data, "/context/open_chat_id");
    let sender_id = event_str_at(event_data, "/operator/open_id");
    let message_id = event_str_at(event_data, "/context/open_message_id");

    crate::channel::worker::slash_callback::inject_slash_callback(
        ChannelId::Feishu,
        account_id,
        &chat_id,
        None,
        &sender_id,
        &message_id,
        rest,
        inbound_tx,
        "feishu:gateway",
    )
    .await
}

/// Extract our `hope_callback` string from a `card.action.trigger` event.
/// Returns `None` for any other shape — schema 1.0's bare-string value is
/// deliberately not accepted.
fn extract_hope_callback(event_data: &serde_json::Value) -> Option<&str> {
    event_data
        .get("action")
        .and_then(|a| a.get("value"))
        .and_then(|v| v.get(HOPE_CALLBACK_KEY))
        .and_then(|x| x.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_clean_mention_tags_single() {
        assert_eq!(clean_mention_tags("@_user_1 hello"), "hello");
    }

    #[test]
    fn test_clean_mention_tags_multiple() {
        assert_eq!(
            clean_mention_tags("@_user_1 @_user_2 hello world"),
            "hello world"
        );
    }

    #[test]
    fn test_clean_mention_tags_no_mention() {
        assert_eq!(clean_mention_tags("hello world"), "hello world");
    }

    #[test]
    fn test_clean_mention_tags_at_all() {
        assert_eq!(clean_mention_tags("@_all hello"), "hello");
    }

    #[test]
    fn test_clean_mention_tags_inline() {
        assert_eq!(
            clean_mention_tags("hey @_user_1 what's up"),
            "hey what's up"
        );
    }

    #[test]
    fn test_clean_mention_tags_end() {
        assert_eq!(clean_mention_tags("hello @_user_1"), "hello");
    }

    #[test]
    fn test_parse_service_id_basic() {
        assert_eq!(
            parse_service_id("wss://gw.feishu.cn/ws?device_id=abc&service_id=42"),
            42
        );
    }

    #[test]
    fn test_parse_service_id_default() {
        assert_eq!(parse_service_id("wss://gw.feishu.cn/ws"), 1);
        assert_eq!(parse_service_id("wss://gw.feishu.cn/ws?other=x"), 1);
    }

    #[test]
    fn test_frame_roundtrip_ping() {
        let f = build_ping_frame(7);
        let bytes = encode_frame(&f);
        let decoded = Frame::decode(bytes.as_slice()).unwrap();
        assert_eq!(decoded.method, METHOD_CONTROL);
        assert_eq!(decoded.service, 7);
        assert_eq!(find_header(&decoded, HK_TYPE), Some(TY_PING));
    }

    fn make_pong(payload: &str) -> Frame {
        Frame {
            seq_id: 0,
            log_id: 0,
            service: 1,
            method: METHOD_CONTROL,
            headers: vec![header(HK_TYPE, TY_PONG)],
            payload_encoding: String::new(),
            payload_type: String::new(),
            payload: payload.as_bytes().to_vec(),
            log_id_new: String::new(),
        }
    }

    #[test]
    fn test_pong_extracts_ping_interval() {
        let frame = make_pong(
            r#"{"PingInterval":60,"ReconnectCount":-1,"ReconnectInterval":120,"ReconnectNonce":30}"#,
        );
        assert_eq!(handle_control_frame(&frame), Some(Duration::from_secs(60)));
    }

    #[test]
    fn test_pong_zero_interval_ignored() {
        let frame = make_pong(r#"{"PingInterval":0}"#);
        assert_eq!(handle_control_frame(&frame), None);
    }

    #[test]
    fn test_pong_missing_field_ignored() {
        let frame = make_pong(r#"{"ReconnectCount":-1}"#);
        assert_eq!(handle_control_frame(&frame), None);
    }

    #[test]
    fn test_pong_empty_payload_ignored() {
        let frame = make_pong("");
        assert_eq!(handle_control_frame(&frame), None);
    }

    #[test]
    fn test_ping_frame_returns_none() {
        let frame = build_ping_frame(1);
        assert_eq!(handle_control_frame(&frame), None);
    }

    #[test]
    fn test_pong_malformed_json_ignored() {
        let frame = make_pong("not json");
        assert_eq!(handle_control_frame(&frame), None);
    }

    #[test]
    fn ack_payload_base64_encodes_a_plain_text_receipt_without_live_actions() {
        let detail = "先写哪版？\n✓ 先写 6 条 <at id=all>";
        let response = card_action_response(Ok(CallbackFeedback::Resolved {
            label: "✅ 已回答",
            detail: detail.to_string(),
        }));
        let payload = build_ack_payload(200, Some(&response));
        let parsed: serde_json::Value = serde_json::from_slice(&payload).unwrap();

        assert_eq!(parsed["code"], 200);
        let encoded = parsed["data"].as_str().expect("missing data");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        let decoded_json: serde_json::Value = serde_json::from_slice(&decoded).unwrap();

        assert_eq!(decoded_json, response);
        assert_eq!(response["toast"]["content"], "✅ 已回答");
        assert_eq!(response["card"]["type"], "raw");
        let card = &response["card"]["data"];
        assert_eq!(card["schema"], "2.0");
        assert_eq!(card["header"]["title"]["content"], "✅ 已回答");
        let text = &card["body"]["elements"][0]["text"];
        assert_eq!(text["tag"], "plain_text");
        assert_eq!(text["content"], detail);
        assert!(!card.to_string().contains("button"));
        super::super::validate_feishu_card_payload(card).unwrap();
    }

    #[tokio::test]
    async fn partial_stale_and_undelivered_actions_do_not_replace_the_card() {
        let partial = card_action_response(Ok(CallbackFeedback::Pending("✓ 已选择")));
        assert!(partial.get("card").is_none());
        let (tx, rx) = mpsc::channel(1);
        drop(rx);
        for data in [
            "ask_user:private-id:c",
            "approval:private-id:deny",
            "slash:model test",
        ] {
            let event = serde_json::json!({
                "context": {"open_chat_id": "chat", "open_message_id": "message"},
                "operator": {"open_id": "user"},
                "action": {"value": {HOPE_CALLBACK_KEY: data}},
            });
            let response = handle_card_action(&event, "account", &tx).await.unwrap();
            assert_eq!(response["toast"]["type"], "error");
            assert!(response.get("card").is_none());
            assert!(!response.to_string().contains("private-id"));
        }
    }

    #[test]
    fn ack_frame_declares_plain_payload_encoding() {
        let src = Frame {
            seq_id: 7,
            log_id: 9,
            service: 1,
            method: METHOD_DATA,
            headers: vec![header(HK_TYPE, TY_CARD)],
            payload_encoding: "gzip".to_string(),
            payload_type: "event".to_string(),
            payload: b"ignored".to_vec(),
            log_id_new: "log-new".to_string(),
        };

        let ack = build_ack_frame(src, 200, None, 12);

        assert_eq!(ack.payload_encoding, "");
        assert_eq!(ack.payload_type, "");
        assert_eq!(find_header(&ack, HK_BIZ_RT), Some("12"));
        let parsed: serde_json::Value = serde_json::from_slice(&ack.payload).unwrap();
        assert_eq!(parsed["code"], 200);
    }

    // ── card.action.trigger value extraction ─────────────────────────

    #[test]
    fn extract_hope_callback_from_schema_2_object() {
        let event = serde_json::json!({
            "action": {
                "tag": "button",
                "value": {"hope_callback": "approval:abc:allow_once"}
            }
        });
        assert_eq!(
            extract_hope_callback(&event),
            Some("approval:abc:allow_once")
        );
    }

    #[test]
    fn extract_hope_callback_rejects_legacy_string_value() {
        // schema 1.0 shape we used to emit. The fallback path is deliberately
        // gone — this must now return None so the caller logs a warning.
        let event = serde_json::json!({
            "action": {"value": "approval:abc:allow_once"}
        });
        assert_eq!(extract_hope_callback(&event), None);
    }

    #[test]
    fn extract_hope_callback_rejects_object_without_hope_callback() {
        let event = serde_json::json!({
            "action": {"value": {"other_key": "x"}}
        });
        assert_eq!(extract_hope_callback(&event), None);
    }

    #[test]
    fn extract_hope_callback_handles_missing_action() {
        let event = serde_json::json!({"foo": "bar"});
        assert_eq!(extract_hope_callback(&event), None);
    }

    // ── slash: callback re-injection ─────────────────────────────────

    #[tokio::test]
    async fn inject_slash_callback_synthesizes_inbound_message() {
        let event = serde_json::json!({
            "operator": {"open_id": "ou_sender123"},
            "context": {
                "open_chat_id": "oc_chat456",
                "open_message_id": "om_msg789",
            },
            "action": {
                "tag": "button",
                "value": {"hope_callback": "slash:think low"}
            }
        });

        let (tx, mut rx) = mpsc::channel::<InboundEvent>(1);
        inject_slash_callback("think low", &event, "feishu-acc1", &tx).await;

        let event = rx.try_recv().expect("expected synthesized inbound event");
        let msg = match event {
            InboundEvent::Message(m) => m,
            other => panic!("expected Message variant, got {:?}", other),
        };
        assert!(matches!(msg.channel_id, ChannelId::Feishu));
        assert_eq!(msg.account_id, "feishu-acc1");
        assert_eq!(msg.chat_id, "oc_chat456");
        assert_eq!(msg.sender_id, "ou_sender123");
        assert_eq!(msg.message_id, "om_msg789");
        assert_eq!(msg.text.as_deref(), Some("/think low"));
        assert!(msg.was_mentioned);
        // No ChannelDB initialized in unit-test scope → Dm fallback (matches
        // ChatType::from_lowercase's conservative default).
        assert!(matches!(msg.chat_type, ChatType::Dm));
    }

    #[tokio::test]
    async fn inject_slash_callback_drops_when_chat_id_missing() {
        let event = serde_json::json!({
            "operator": {"open_id": "ou_sender"},
            "context": {},
        });

        let (tx, mut rx) = mpsc::channel::<InboundEvent>(1);
        inject_slash_callback("think low", &event, "acc", &tx).await;
        // Empty chat_id — must NOT push a half-baked MsgContext (would confuse
        // the worker downstream).
        assert!(rx.try_recv().is_err());
    }
}
