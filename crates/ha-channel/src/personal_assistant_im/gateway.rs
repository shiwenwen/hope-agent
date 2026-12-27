//! Socket Mode and Discord DM traffic stay outside ordinary channel dispatch.
use super::private::{
    bounded, field, input, pinned, response, timestamp, PrivateLogin, PrivateSecret, Target,
};
use super::{inbound::nonempty, network, AssistantImError, PrivateInbox};
use crate::channel::ws::WsConnection;
use anyhow::{ensure, Result};
use ha_core::personal_assistant_im::{DirectInput, DirectPeer, ImPlatform};
use reqwest::Client;
use serde_json::{json, Value};
use std::time::Duration;

const DISCORD: &str = "https://discord.com/api/v10";
const SLACK: &str = "https://slack.com/api";
const DM_GATEWAY: &str = "wss://gateway.discord.gg/?v=10&encoding=json";

pub(super) fn slack_app(token: &str) -> Option<&str> {
    let (id, secret) = token.strip_prefix("xapp-1-")?.split_once('-')?;
    (ImPlatform::Slack.valid_subject(id) && !secret.is_empty()).then_some(id)
}

pub(super) async fn discord_identity(token: &str) -> Result<String> {
    let http = pinned(DISCORD).await?;
    let me = response(
        http.get(format!("{DISCORD}/users/@me"))
            .header("Authorization", format!("Bot {token}")),
    )
    .await?;
    ensure!(me["bot"] == true, AssistantImError::InvalidInput);
    let id = field(&me, "id").ok_or(AssistantImError::InvalidInput)?;
    ensure!(
        ImPlatform::Discord.valid_subject(id),
        AssistantImError::InvalidInput
    );
    Ok(id.into())
}

async fn slack_auth(http: &Client, token: &str) -> Result<String> {
    let me = response(http.post(format!("{SLACK}/auth.test")).bearer_auth(token)).await?;
    let team = field(&me, "team_id").ok_or(AssistantImError::Unavailable)?;
    let bot = field(&me, "user_id").ok_or(AssistantImError::Unavailable)?;
    ensure!(
        me["ok"] == true
            && me["bot_id"].is_string()
            && team.starts_with('T')
            && bot.starts_with(['U', 'W'])
            && !team.contains(':')
            && !bot.contains(':'),
        AssistantImError::InvalidInput
    );
    Ok(format!("{team}:{bot}"))
}

async fn slack_url(http: &Client, app_token: &str) -> Result<String> {
    let res = response(
        http.post(format!("{SLACK}/apps.connections.open"))
            .bearer_auth(app_token),
    )
    .await?;
    ensure!(res["ok"] == true, AssistantImError::Unavailable);
    let url = field(&res, "url").ok_or(AssistantImError::Unavailable)?;
    network::gateway_url(url, ".slack.com")?;
    Ok(url.into())
}

pub(super) async fn slack_identity(
    token: &str,
    app_token: &str,
) -> Result<(String, Option<String>)> {
    let http = pinned(SLACK).await?;
    let binding = slack_auth(&http, token).await?;
    slack_url(&http, app_token).await?;
    Ok((
        slack_app(app_token)
            .ok_or(AssistantImError::InvalidInput)?
            .into(),
        Some(binding),
    ))
}

pub(super) struct Gateway {
    pub http: Client,
    pub base: String,
    pub token: String,
    pub slack: Option<(String, String, String)>,
}

impl Gateway {
    pub async fn connect(secret: &PrivateSecret) -> Result<Self> {
        match &secret.login {
            PrivateLogin::Discord { token } => {
                ensure!(
                    discord_identity(token).await? == secret.subject,
                    AssistantImError::StaleGeneration
                );
                Ok(Self {
                    http: pinned(DISCORD).await?,
                    base: DISCORD.into(),
                    token: token.clone(),
                    slack: None,
                })
            }
            PrivateLogin::Slack {
                bot_token,
                app_token,
            } => {
                let http = pinned(SLACK).await?;
                let binding = slack_auth(&http, bot_token).await?;
                ensure!(
                    slack_app(app_token) == Some(secret.subject.as_str())
                        && Some(&binding) == secret.binding.as_ref(),
                    AssistantImError::StaleGeneration
                );
                let (team, bot) = binding
                    .split_once(':')
                    .ok_or(AssistantImError::InvalidInput)?;
                Ok(Self {
                    http,
                    base: SLACK.into(),
                    token: bot_token.clone(),
                    slack: Some((app_token.clone(), team.into(), bot.into())),
                })
            }
            _ => Err(AssistantImError::InvalidInput.into()),
        }
    }
    pub async fn receive(&self, inbox: &PrivateInbox) -> Result<()> {
        if let Some((app, team, bot)) = &self.slack {
            let url = slack_url(&self.http, app).await?;
            let mut socket = network::socket(&url, ".slack.com").await?;
            slack_session(&mut socket, inbox, team, bot).await
        } else {
            let mut socket = network::socket(DM_GATEWAY, ".discord.gg").await?;
            self.discord_session(&mut socket, inbox).await
        }
    }

    async fn discord_dm(&self, peer: &DirectPeer) -> Result<()> {
        ensure!(
            peer.valid_for(ImPlatform::Discord),
            AssistantImError::InvalidInput
        );
        let channel = response(
            self.http
                .get(format!("{}/channels/{}", self.base, peer.chat))
                .header("Authorization", format!("Bot {}", self.token)),
        )
        .await?;
        let users = channel["recipients"]
            .as_array()
            .ok_or(AssistantImError::PermissionDenied)?;
        ensure!(
            channel["type"] == 1
                && channel["id"] == peer.chat
                && users.len() == 1
                && users[0]["id"] == peer.user
                && users[0]["bot"] != true
                && users[0]["system"] != true,
            AssistantImError::PermissionDenied
        );
        Ok(())
    }

    pub async fn send(&self, target: &Target<'_>, text: &str) -> Result<String> {
        let peer = target.peer;
        if let Some((_, team, _)) = &self.slack {
            ensure!(
                peer.tenant.as_ref() == Some(team),
                AssistantImError::StaleGeneration
            );
            let text = text
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            let req = self
                .http
                .post(format!("{}/chat.postMessage", self.base))
                .bearer_auth(&self.token)
                .json(&json!({
                    "channel": peer.chat, "text": bounded(&text, 16000),
                    "mrkdwn": false, "parse": "none", "link_names": false,
                    "unfurl_links": false, "unfurl_media": false
                }));
            target.check().await?;
            let result = response(req).await?;
            ensure!(
                result["ok"] == true && result["channel"] == peer.chat,
                AssistantImError::Unavailable
            );
            Ok(field(&result, "ts")
                .ok_or(AssistantImError::Unavailable)?
                .into())
        } else {
            self.discord_dm(peer).await?;
            let text = if text.encode_utf16().count() > 2000 {
                bounded(text, 2000)
            } else {
                text.to_owned()
            };
            let req = self
                .http
                .post(format!("{}/channels/{}/messages", self.base, peer.chat))
                .header("Authorization", format!("Bot {}", self.token))
                .json(&json!({
                "content":text,"allowed_mentions":{"parse":[]},"flags":4}));
            target.check().await?;
            let result = response(req).await?;
            ensure!(
                result["channel_id"] == peer.chat,
                AssistantImError::Unavailable
            );
            Ok(field(&result, "id")
                .ok_or(AssistantImError::Unavailable)?
                .into())
        }
    }

    pub(super) async fn discord_session(
        &self,
        socket: &mut WsConnection,
        inbox: &PrivateInbox,
    ) -> Result<()> {
        let hello = tokio::time::timeout(Duration::from_secs(15), frame(socket)).await??;
        ensure!(hello["op"] == 10, AssistantImError::Unavailable);
        let millis = hello["d"]["heartbeat_interval"]
            .as_u64()
            .filter(|n| (1000..=120000).contains(n))
            .ok_or(AssistantImError::Unavailable)?;
        socket
            .send_json(&json!({"op":2,"d":{"token":self.token,"intents":1<<12,
            "properties":{"os":std::env::consts::OS,"browser":"Hope","device":"Hope"}}}))
            .await?;
        let mut timer = tokio::time::interval(Duration::from_millis(millis));
        timer.tick().await;
        let mut ack = true;
        let mut ready = false;
        let mut seq = None;
        loop {
            tokio::select! {
                _ = timer.tick() => {
                    ensure!(ack, AssistantImError::Unavailable);
                    socket.send_json(&json!({"op":1,"d":seq})).await?;
                    ack = false;
                }
                received = frame(socket) => {
                    let event = received?;
                    if let Some(number) = event["s"].as_i64() {
                        seq = Some(number);
                    }
                    match event["op"].as_u64() {
                        Some(0) => match field(&event, "t") {
                            Some("READY") => {
                                ensure!(
                                    event["d"]["user"]["id"] == inbox.lease.subject
                                        && event["d"]["user"]["bot"] == true,
                                    AssistantImError::PermissionDenied
                                );
                                ready = true;
                            }
                            Some("MESSAGE_CREATE") if ready => {
                                if let Some(msg) = discord_input(&event["d"], &inbox.lease.subject)
                                {
                                    if self.discord_dm(&msg.peer).await.is_ok() {
                                        inbox.consume(msg).await?;
                                    }
                                }
                            }
                            _ => {}
                        },
                        Some(11) => ack = true,
                        Some(1) => socket.send_json(&json!({"op":1,"d":seq})).await?,
                        Some(7 | 9) => return Err(AssistantImError::Unavailable.into()),
                        _ => {}
                    }
                }
            }
        }
    }
}

async fn frame(socket: &mut WsConnection) -> Result<Value> {
    let text = socket
        .recv_text()
        .await
        .ok_or(AssistantImError::Unavailable)?;
    ensure!(text.len() <= 1024 * 1024, AssistantImError::InvalidInput);
    Ok(serde_json::from_str(&text)?)
}

pub(super) async fn slack_session(
    socket: &mut WsConnection,
    inbox: &PrivateInbox,
    team: &str,
    bot: &str,
) -> Result<()> {
    let hello = tokio::time::timeout(Duration::from_secs(15), frame(socket)).await??;
    ensure!(
        hello["type"] == "hello" && hello["connection_info"]["app_id"] == inbox.lease.subject,
        AssistantImError::PermissionDenied
    );
    loop {
        let frame = frame(socket).await?;
        ensure!(frame["type"] != "disconnect", AssistantImError::Unavailable);
        if let Some(id) = field(&frame, "envelope_id") {
            if let Some(msg) = slack_input(&frame, &inbox.lease.subject, team, bot) {
                inbox.consume(msg).await?;
            }
            socket.send_json(&json!({"envelope_id":id})).await?;
        }
    }
}

pub(super) fn discord_input(d: &Value, bot: &str) -> Option<DirectInput> {
    let author = &d["author"];
    let user = field(author, "id")?;
    let chat = field(d, "channel_id")?;
    if !d["guild_id"].is_null()
        || !d["webhook_id"].is_null()
        || !d["edited_timestamp"].is_null()
        || author["bot"] == true
        || author["system"] == true
        || user == bot
        || ["message_snapshots", "attachments", "sticker_items", "poll"]
            .iter()
            .any(|key| nonempty(&d[*key]))
    {
        return None;
    }
    let parent = match d["type"].as_u64()? {
        0 if d["message_reference"].is_null() => None,
        19 if d["message_reference"]["channel_id"] == chat
            && d["message_reference"]["guild_id"].is_null()
            && d["message_reference"]["type"] != 1 =>
        {
            Some(field(&d["message_reference"], "message_id")?)
        }
        _ => return None,
    };
    input(
        ImPlatform::Discord,
        DirectPeer {
            user: user.into(),
            chat: chat.into(),
            tenant: None,
        },
        field(d, "id")?,
        timestamp(field(d, "timestamp")?)?,
        field(d, "content")?,
        parent,
    )
}

pub(super) fn slack_input(frame: &Value, app: &str, team: &str, bot: &str) -> Option<DirectInput> {
    let payload = &frame["payload"];
    let event = &payload["event"];
    let user = field(event, "user")?;
    if frame["type"] != "events_api"
        || payload["type"] != "event_callback"
        || payload["team_id"] != team
        || payload["api_app_id"] != app
        || payload["is_ext_shared_channel"] == true
        || !payload["authorizations"]
            .as_array()?
            .iter()
            .any(|a| a["user_id"] == bot && a["team_id"] == team && a["is_bot"] == true)
        || event["type"] != "message"
        || event["channel_type"] != "im"
        || user == bot
        || ["user_team", "source_team", "team"]
            .iter()
            .any(|key| event.get(*key).is_some_and(|v| v != team))
        || ["files", "attachments"]
            .iter()
            .any(|key| nonempty(&event[*key]))
        || ["bot_id", "bot_profile", "subtype", "edited"]
            .iter()
            .any(|key| !event[*key].is_null())
    {
        return None;
    }
    let sent = field(event, "ts")?;
    let (seconds, micros) = sent.split_once('.')?;
    if micros.len() != 6 || !micros.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let chat = field(event, "channel")?;
    let parent = field(event, "thread_ts").filter(|v| *v != sent);
    input(
        ImPlatform::Slack,
        DirectPeer {
            user: user.into(),
            chat: chat.into(),
            tenant: Some(team.into()),
        },
        sent,
        seconds.parse().ok()?,
        field(event, "text")?,
        parent,
    )
}
