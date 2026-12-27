//! A paired delivery requiring the receiving socket (WeCom, IRC or imsg)
//! is handed to precisely that authenticated connection. Never reconnect,
//! select another recipient or resubmit from the outbound path.
#[cfg(any(target_os = "macos", test))]
use super::private::timestamp;
use super::private::{check_route, direct, field, input, seconds, PrivateLogin};
use super::{private_irc, AssistantImError, PrivateInbox};
#[cfg(any(target_os = "macos", test))]
use crate::channel::types::MsgContext;
use crate::channel::wecom;
use anyhow::{ensure, Result};
use futures_util::{SinkExt, StreamExt};
use ha_core::personal_assistant_im::{DirectInput, DirectMessageSource, ImPlatform, PollLease};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

pub(super) struct Job {
    pub lease: PollLease,
    source: DirectMessageSource,
    pub body: String,
    pub result: oneshot::Sender<Result<String>>,
}
impl Job {
    pub async fn current(&self, inbox: &PrivateInbox) -> Result<()> {
        ensure!(
            !self.result.is_closed() && super::runtime::same_account(&self.lease, &inbox.lease),
            AssistantImError::StaleGeneration
        );
        check_route(&inbox.db, &self.lease, &self.source).await?;
        ensure!(!self.result.is_closed(), AssistantImError::StaleGeneration);
        Ok(())
    }

    pub fn recipient(&self) -> Result<&str> {
        self.lease
            .peer
            .as_ref()
            .filter(|p| p.valid_for(self.lease.platform))
            .map(|p| p.user.as_str())
            .ok_or_else(|| AssistantImError::PermissionDenied.into())
    }
}

static SENDERS: LazyLock<Mutex<HashMap<String, mpsc::Sender<Job>>>> =
    LazyLock::new(Default::default);
pub(super) struct Live {
    key: String,
    pub jobs: mpsc::Receiver<Job>,
    tx: mpsc::Sender<Job>,
}
impl Live {
    pub fn attach(inbox: &PrivateInbox) -> Result<Self> {
        let key = inbox.lease.credential_ref.clone();
        let (tx, jobs) = mpsc::channel(1);
        SENDERS
            .lock()
            .map_err(|_| AssistantImError::Unavailable)?
            .insert(key.clone(), tx.clone());
        Ok(Self { key, tx, jobs })
    }
}
impl Drop for Live {
    fn drop(&mut self) {
        if let Ok(mut senders) = SENDERS.lock() {
            if senders
                .get(&self.key)
                .is_some_and(|tx| tx.same_channel(&self.tx))
            {
                senders.remove(&self.key);
            }
        }
    }
}
fn sender(lease: &PollLease) -> Option<mpsc::Sender<Job>> {
    SENDERS
        .lock()
        .ok()?
        .get(&lease.credential_ref)
        .filter(|s| !s.is_closed())
        .cloned()
}
pub(super) fn ready(lease: &PollLease) -> bool {
    sender(lease).is_some()
}

pub(super) async fn send(
    lease: &PollLease,
    body: &str,
    source: &DirectMessageSource,
) -> Result<String> {
    let tx = sender(lease).ok_or(AssistantImError::Unavailable)?;
    let (result, rx) = oneshot::channel();
    tx.try_send(Job {
        lease: lease.clone(),
        source: source.clone(),
        body: body.to_owned(),
        result,
    })
    .map_err(|_| AssistantImError::Unavailable)?;
    tokio::time::timeout(Duration::from_secs(25), rx).await??
}

pub(super) fn irc_identity(server: &str, nick: &str) -> Option<String> {
    let id = format!("{nick}@{server}").to_ascii_lowercase();
    (server.len() <= 190
        && server.contains('.')
        && server.split('.').all(|s| {
            !s.is_empty()
                && s.len() <= 63
                && !s.starts_with('-')
                && !s.ends_with('-')
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        && ImPlatform::Irc.valid_subject(&id))
    .then_some(id)
}

pub(super) fn local_identity(login: &PrivateLogin) -> Option<String> {
    match login {
        PrivateLogin::Wecom { bot_id, .. } => Some(bot_id.clone()),
        PrivateLogin::Imessage {} => Some("macos".into()),
        PrivateLogin::Irc { server, nick, .. } => irc_identity(server, nick),
        _ => None,
    }
}

pub(super) async fn verify(login: &PrivateLogin) -> Result<String> {
    let subject = local_identity(login).ok_or(AssistantImError::InvalidInput)?;
    match login {
        PrivateLogin::Wecom { bot_id, secret } => {
            let mut socket = wecom::connect_private(bot_id, secret).await?;
            let _ = tokio::time::timeout(Duration::from_secs(2), socket.close(None)).await;
        }
        PrivateLogin::Irc {
            server,
            nick,
            password,
        } => {
            private_irc::connect(server, nick, password).await?;
        }
        PrivateLogin::Imessage {} => verify_imessage().await?,
        _ => return Err(AssistantImError::InvalidInput.into()),
    }
    Ok(subject)
}

pub(super) async fn receive(login: &PrivateLogin, inbox: &PrivateInbox) -> Result<()> {
    match login {
        PrivateLogin::Wecom { bot_id, secret } => {
            wecom_session(wecom::connect_private(bot_id, secret).await?, inbox).await
        }
        PrivateLogin::Irc {
            server,
            nick,
            password,
        } => private_irc::receive(server, nick, password, inbox).await,
        PrivateLogin::Imessage {} => imessage_session(inbox).await,
        _ => Err(AssistantImError::InvalidInput.into()),
    }
}

pub(super) fn wecom_input(frame: &Value, bot: &str) -> Option<DirectInput> {
    let body = &frame["body"];
    let sender = field(&body["from"], "userid")?;
    if frame["cmd"] != "aibot_msg_callback"
        || body["aibotid"] != bot
        || body["chattype"] != "single"
        || body["msgtype"] != "text"
        || !body["quote"].is_null()
        || sender == bot
        || field(&frame["headers"], "req_id").is_none()
    {
        return None;
    }
    input(
        ImPlatform::Wecom,
        direct(sender),
        field(body, "msgid")?,
        seconds(body["create_time"].as_i64()?),
        field(&body["text"], "content")?,
        None,
    )
}

async fn write(socket: &mut wecom::PrivateSocket, frame: Value) -> Result<()> {
    tokio::time::timeout(
        Duration::from_secs(5),
        socket.send(Message::Text(frame.to_string().into())),
    )
    .await??;
    Ok(())
}

pub(super) async fn wecom_session(
    mut socket: wecom::PrivateSocket,
    inbox: &PrivateInbox,
) -> Result<()> {
    let mut route = Live::attach(inbox)?;
    let mut heartbeat = tokio::time::interval(Duration::from_secs(25));
    heartbeat.tick().await;
    let mut health = None;
    let mut pending: Option<(String, Job)> = None;
    let mut due = tokio::time::Instant::now();
    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                ensure!(health.is_none(), AssistantImError::Unavailable);
                let id = Uuid::new_v4().to_string();
                write(&mut socket, json!({"cmd":"ping","headers":{"req_id":id}})).await?;
                health = Some(id);
            }
            _ = tokio::time::sleep_until(due), if pending.is_some() => return Err(AssistantImError::Unavailable.into()),
            Some(job) = route.jobs.recv(), if pending.is_none() => {
                job.current(inbox).await?;
                let id = Uuid::new_v4().to_string();
                let body = super::private::bounded(&job.body, 4000);
                let frame = json!({
                    "cmd": "aibot_send_msg", "headers": {"req_id": id},
                    "body": {
                        // Disambiguate user IDs from group IDs on push.
                        "chatid": job.recipient()?, "chat_type": 1, "msgtype": "markdown",
                        "markdown": {"content": body}
                    }
                });
                write(&mut socket, frame).await?;
                pending = Some((id, job));
                due = tokio::time::Instant::now() + Duration::from_secs(10);
            }
            incoming = socket.next() => match incoming {
                Some(Ok(Message::Text(raw))) => {
                    let frame: Value = serde_json::from_str(&raw)?;
                    if frame.get("cmd").is_none() {
                        let Some(id) = field(&frame["headers"], "req_id") else {
                            continue;
                        };
                        if health.as_deref() == Some(id) {
                            ensure!(frame["errcode"] == 0, AssistantImError::Unavailable);
                            health = None;
                        } else if pending.as_ref().is_some_and(|(key, _)| key == id) {
                            let (ack, job) = pending.take().ok_or(AssistantImError::Unavailable)?;
                            let result = if frame["errcode"] == 0 {
                                Ok(ack)
                            } else {
                                Err(AssistantImError::Unavailable.into())
                            };
                            let _ = job.result.send(result);
                        }
                    } else if frame["cmd"] == "aibot_event_callback"
                        && (frame["body"]["event"]["eventtype"] == "disconnected_event"
                            || frame["body"]["event_type"] == "disconnected_event")
                    {
                        return Err(AssistantImError::Unavailable.into());
                    } else if let Some(input) = wecom_input(&frame, &inbox.lease.subject) {
                        inbox.consume(input).await?;
                    }
                }
                Some(Ok(Message::Ping(data))) => socket.send(Message::Pong(data)).await?,
                Some(Ok(Message::Pong(_))) => {}
                _ => return Err(AssistantImError::Unavailable.into()),
            },
        }
    }
}

#[cfg(any(target_os = "macos", test))]
pub(super) async fn imessage_input<F, E>(
    msg: &MsgContext,
    rpc: impl FnOnce(&'static str, Value) -> F,
) -> Option<DirectInput>
where
    F: std::future::Future<Output = std::result::Result<Value, E>>,
{
    let raw = &msg.raw;
    if raw["is_group"] != false
        || raw["is_from_me"] != false
        || raw.get("service").is_some_and(|s| s != "iMessage")
        || !raw["poll"].is_null()
        || !raw["edited_at"].is_null()
        || !raw["unsent_at"].is_null()
        || super::inbound::nonempty(&raw["attachments"])
        || !raw["associated_message_guid"].is_null()
        || raw["sender"] != msg.sender_id
        || msg.chat_type != crate::channel::types::ChatType::Dm
        || !msg.media.is_empty()
    {
        return None;
    }
    let row = raw["chat_id"].as_i64().filter(|id| *id > 0)?;
    let event = input(
        ImPlatform::Imessage,
        direct(&msg.sender_id),
        field(raw, "guid")?,
        timestamp(field(raw, "created_at")?)?,
        msg.text.as_deref()?,
        field(raw, "reply_to_guid").or(msg.reply_to_message_id.as_deref()),
    )?;

    // imsg watch.subscribe emits a Message, not a Chat. Only look up the
    // exact row from this notification. Never enumerate chats or history.
    let chat = rpc("chats.get", json!({"chat_id": row})).await.ok()?;
    let participants = chat["participants"].as_array()?;
    if chat["id"] != row
        || chat["service"] != "iMessage"
        || chat["is_group"] != false
        || participants.len() != 1
        || participants[0] != msg.sender_id
        || raw
            .get("chat_guid")
            .is_some_and(|v| !v.is_string() || v != &chat["guid"])
        || raw
            .get("chat_identifier")
            .is_some_and(|v| !v.is_string() || v != &chat["identifier"])
    {
        return None;
    }
    Some(event)
}

#[cfg(not(target_os = "macos"))]
async fn verify_imessage() -> Result<()> {
    Err(AssistantImError::Unavailable.into())
}

#[cfg(not(target_os = "macos"))]
async fn imessage_session(_: &PrivateInbox) -> Result<()> {
    Err(AssistantImError::Unavailable.into())
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn imessage_receipt(result: &Value) -> Result<String> {
    ensure!(
        result["ok"] == true && result["error"].is_null(),
        AssistantImError::Unavailable
    );
    // The local RPC acknowledgment does not guarantee that Messages could
    // observe a GUID. Use only a local ack in that case, never a quote anchor.
    Ok(field(result, "guid")
        .or_else(|| field(result, "message_id"))
        .map(str::to_owned)
        .unwrap_or_else(|| Uuid::new_v4().to_string()))
}

#[cfg(target_os = "macos")]
struct Messages {
    api: std::sync::Arc<crate::channel::imessage::client::IMessageClient>,
    cancel: tokio_util::sync::CancellationToken,
    events: mpsc::Receiver<crate::channel::types::InboundEvent>,
}

#[cfg(target_os = "macos")]
impl Drop for Messages {
    fn drop(&mut self) {
        self.cancel.cancel();
        let api = self.api.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                api.stop().await;
            });
        }
    }
}

#[cfg(target_os = "macos")]
async fn start_imessage(id: String) -> Result<Messages> {
    use crate::channel::imessage::{client::IMessageClient, imsg_version_below_security_floor};
    let path = ha_core::blocking::run_blocking(|| {
        crate::channel::process_manager::find_binary("imsg")
            .ok_or_else(|| anyhow::anyhow!(AssistantImError::Unavailable))
    })
    .await?;
    let api = std::sync::Arc::new(
        IMessageClient::start(path.to_str().ok_or(AssistantImError::Unavailable)?, None)?
            .with_attachment_metadata(),
    );
    let (tx, events) = mpsc::channel(64);
    let active = Messages {
        api,
        cancel: tokio_util::sync::CancellationToken::new(),
        events,
    };
    let (started, ready) = oneshot::channel();
    active
        .api
        .run_notification_loop(id, tx, active.cancel.clone(), started)
        .await;
    tokio::time::timeout(Duration::from_secs(5), ready).await??;
    let status = active
        .api
        .negotiate_protocol_v1(true)
        .await?
        .ok_or(AssistantImError::Unavailable)?;
    ensure!(
        status
            .version
            .as_deref()
            .and_then(imsg_version_below_security_floor)
            == Some(false)
            && status.methods.iter().any(|method| method == "chats.get"),
        AssistantImError::Unavailable
    );
    Ok(active)
}

#[cfg(target_os = "macos")]
async fn verify_imessage() -> Result<()> {
    let _probe = start_imessage("private-probe".into()).await?;
    Ok(())
}

#[cfg(target_os = "macos")]
async fn imessage_session(inbox: &PrivateInbox) -> Result<()> {
    use crate::channel::types::InboundEvent;
    let mut active = start_imessage(inbox.lease.connection_id.clone()).await?;
    active.api.watch_subscribe().await?;
    let mut route = Live::attach(inbox)?;
    loop {
        tokio::select! {
            event = active.events.recv() => match event {
                Some(InboundEvent::Message(msg)) => {
                    if msg.account_id != inbox.lease.connection_id {
                        continue;
                    }
                    let rpc = |method, params| active.api.rpc_call(method, params);
                    if let Some(update) = imessage_input(&msg, rpc).await {
                        inbox.consume(update).await?;
                    }
                }
                Some(_) => {}
                None => return Err(AssistantImError::Unavailable.into()),
            },
            Some(job) = route.jobs.recv() => {
                job.current(inbox).await?;
                let params = json!({
                    "to": job.recipient()?,
                    "service": "imessage",
                    "allow_sms_fallback": false,
                    "text": job.body
                });
                let result = active.api.rpc_call("send", params).await?;
                let _ = job.result.send(imessage_receipt(&result));
            }
        }
    }
}
