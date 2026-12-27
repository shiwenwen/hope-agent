//! Private transports share the assistant's pairing ledger, never the channel
//! worker's session, settings, approvals or media pipeline.
use super::{
    bridge, callbacks, credentials, gateway, live, network, ordinary, AssistantImError,
    PrivateInbox, SessionDB,
};
use anyhow::{ensure, Result};
use ha_core::personal_assistant_im::{
    DirectInput, DirectMessageSource, DirectPeer, ImPlatform, PollLease,
};
use ha_core::security::http_stream::read_bytes_capped;
use reqwest::{Client, RequestBuilder};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PrivateLogin {
    Wecom {
        bot_id: String,
        secret: String,
    },
    Discord {
        token: String,
    },
    Slack {
        bot_token: String,
        app_token: String,
    },
    Line {
        channel_access_token: String,
        channel_secret: String,
    },
    Googlechat {
        credentials_json: String,
        project_number: String,
    },
    Whatsapp {
        base_url: String,
        token: String,
    },
    Signal {
        account: String,
        port: u16,
    },
    Imessage {},
    Irc {
        server: String,
        nick: String,
        password: String,
    },
}

impl PrivateLogin {
    pub(super) fn platform(&self) -> ImPlatform {
        match self {
            Self::Wecom { .. } => ImPlatform::Wecom,
            Self::Discord { .. } => ImPlatform::Discord,
            Self::Slack { .. } => ImPlatform::Slack,
            Self::Line { .. } => ImPlatform::Line,
            Self::Googlechat { .. } => ImPlatform::Googlechat,
            Self::Whatsapp { .. } => ImPlatform::Whatsapp,
            Self::Signal { .. } => ImPlatform::Signal,
            Self::Imessage {} => ImPlatform::Imessage,
            Self::Irc { .. } => ImPlatform::Irc,
        }
    }

    fn validate(&self) -> Result<()> {
        fn token(s: &str) -> bool {
            (1..=4096).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_graphic())
        }
        let valid = match self {
            Self::Wecom { bot_id, secret } => {
                ImPlatform::Wecom.valid_subject(bot_id) && token(secret)
            }
            Self::Discord { token: value } => token(value),
            Self::Slack {
                bot_token,
                app_token,
            } => {
                token(bot_token)
                    && bot_token.starts_with("xoxb-")
                    && token(app_token)
                    && gateway::slack_app(app_token).is_some()
            }
            Self::Line {
                channel_access_token,
                channel_secret,
            } => token(channel_access_token) && token(channel_secret),
            Self::Googlechat {
                credentials_json,
                project_number,
            } => {
                credentials_json.len() <= 16384
                    && callbacks::google_project(credentials_json).is_some()
                    && !project_number.is_empty()
                    && project_number.len() <= 24
                    && project_number.bytes().all(|b| b.is_ascii_digit())
            }
            Self::Whatsapp {
                base_url,
                token: value,
            } => token(value) && bridge::whatsapp_root(base_url).is_ok(),
            Self::Signal { account, port } => {
                ImPlatform::Signal.valid_subject(account) && *port >= 1024
            }
            Self::Imessage {} => cfg!(target_os = "macos"),
            Self::Irc {
                server,
                nick,
                password,
            } => {
                live::irc_identity(server, nick).is_some()
                    && token(password)
                    && password.len() <= 200
            }
        };
        ensure!(valid, AssistantImError::InvalidInput);
        Ok(())
    }
}

/// Stored alongside the other immutable credentials, never in status or config.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PrivateSecret {
    pub subject: String,
    pub login: PrivateLogin,
    // Bind an installation across reconnects, e.g. a Slack app's exact workspace and bot.
    pub binding: Option<String>,
}

pub(super) fn uses_login(platform: ImPlatform) -> bool {
    !matches!(
        platform,
        ImPlatform::Telegram
            | ImPlatform::Feishu
            | ImPlatform::Lark
            | ImPlatform::Wechat
            | ImPlatform::Qqbot
    )
}

pub(super) async fn prepare(
    db: &Arc<SessionDB>,
    platform: ImPlatform,
    login: PrivateLogin,
) -> Result<(String, String)> {
    ensure!(login.platform() == platform, AssistantImError::InvalidInput);
    login.validate()?;
    ordinary::register(db, platform).await?;
    // WeCom and IRC can disconnect another client during authentication.
    // Check their existing purpose before any connection is opened.
    if let Some(id) = live::local_identity(&login) {
        db.run(move |db| db.check_assistant_direct_bot(platform, &id))
            .await?;
    }
    let (subject, binding) = identity(&login)
        .await
        .map_err(|_| AssistantImError::Unavailable)?;
    ensure!(
        platform.valid_subject(&subject),
        AssistantImError::InvalidInput
    );
    let secret = PrivateSecret {
        subject: subject.clone(),
        login,
        binding,
    };
    let reference =
        ha_core::blocking::run_blocking(move || credentials::publish_private(&secret)).await?;
    Ok((reference, subject))
}

async fn identity(login: &PrivateLogin) -> Result<(String, Option<String>)> {
    use PrivateLogin::*;
    let subject = match login {
        Discord { token } => gateway::discord_identity(token).await?,
        Slack {
            bot_token,
            app_token,
        } => return gateway::slack_identity(bot_token, app_token).await,
        Line {
            channel_access_token,
            ..
        } => callbacks::line_identity(channel_access_token).await?,
        Googlechat {
            credentials_json, ..
        } => callbacks::verify_google(credentials_json).await?,
        Whatsapp { base_url, token } => bridge::whatsapp_identity(base_url, Some(token)).await?,
        Signal { account, port } => return bridge::signal_identity(account, *port).await,
        Wecom { .. } | Imessage {} | Irc { .. } => live::verify(login).await?,
    };
    Ok((subject, None))
}

pub(super) struct PrivateClient {
    pub secret: PrivateSecret,
    pub transport: Transport,
}

pub(super) enum Transport {
    Gateway(gateway::Gateway),
    Webhook(Box<callbacks::Webhook>),
    Bridge(bridge::Bridge),
    Live,
}

impl PrivateClient {
    pub async fn load(route: PollLease) -> Result<Self> {
        let platform = route.platform;
        let secret =
            ha_core::blocking::run_blocking(move || credentials::read_private(&route)).await?;
        secret.login.validate()?;
        ensure!(
            platform == secret.login.platform() && platform.valid_subject(&secret.subject),
            AssistantImError::StaleGeneration
        );
        let transport = match &secret.login {
            PrivateLogin::Discord { .. } | PrivateLogin::Slack { .. } => {
                Transport::Gateway(gateway::Gateway::connect(&secret).await?)
            }
            PrivateLogin::Googlechat { .. } | PrivateLogin::Line { .. } => {
                Transport::Webhook(Box::new(callbacks::Webhook::connect(&secret).await?))
            }
            PrivateLogin::Whatsapp { .. } | PrivateLogin::Signal { .. } => {
                Transport::Bridge(bridge::Bridge::connect(&secret).await?)
            }
            _ => {
                ensure!(
                    live::local_identity(&secret.login).as_ref() == Some(&secret.subject),
                    AssistantImError::StaleGeneration
                );
                Transport::Live
            }
        };
        Ok(Self { secret, transport })
    }

    pub fn ready(&self, lease: &PollLease) -> bool {
        !matches!(self.transport, Transport::Live) || live::ready(lease)
    }

    pub async fn receive(&self, inbox: &PrivateInbox) -> Result<()> {
        match &self.transport {
            Transport::Gateway(api) => api.receive(inbox).await,
            Transport::Webhook(api) => api.receive(inbox).await,
            Transport::Bridge(api) => api.receive(inbox).await,
            Transport::Live => live::receive(&self.secret.login, inbox).await,
        }
    }

    pub async fn send(
        &self,
        db: &Arc<SessionDB>,
        lease: &PollLease,
        body: &str,
        source: &DirectMessageSource,
    ) -> Result<String> {
        ensure!(
            self.secret.subject == lease.subject && self.secret.login.platform() == lease.platform,
            AssistantImError::StaleGeneration
        );
        let peer = lease
            .peer
            .as_ref()
            .filter(|p| p.valid_for(lease.platform))
            .ok_or(AssistantImError::PermissionDenied)?;
        let target = Target {
            db,
            lease,
            peer,
            source,
        };
        match &self.transport {
            Transport::Gateway(api) => api.send(&target, body).await,
            Transport::Webhook(api) => api.send(&target, body).await,
            Transport::Bridge(api) => api.send(&target, body).await,
            Transport::Live => live::send(lease, body, source).await,
        }
    }
}

pub(super) struct Target<'a> {
    pub db: &'a Arc<SessionDB>,
    pub lease: &'a PollLease,
    pub peer: &'a DirectPeer,
    pub source: &'a DirectMessageSource,
}

impl Target<'_> {
    pub async fn check(&self) -> Result<()> {
        check_route(self.db, self.lease, self.source).await
    }
}

pub(super) async fn check_route(
    db: &Arc<SessionDB>,
    lease: &PollLease,
    source: &DirectMessageSource,
) -> Result<()> {
    let (route, source) = (lease.clone(), source.clone());
    let valid = db
        .run(move |db| db.assistant_direct_send_current(&route, &source, super::now()))
        .await?;
    ensure!(valid, AssistantImError::StaleGeneration);
    Ok(())
}

pub(super) async fn response(request: RequestBuilder) -> Result<Value> {
    let resp = request.send().await?;
    ensure!(resp.status().is_success(), AssistantImError::Unavailable);
    let body = read_bytes_capped(resp, 1024 * 1024).await?;
    Ok(serde_json::from_slice(&body)?)
}

pub(super) fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str().filter(|v| !v.is_empty())
}

pub(super) fn seconds(ts: i64) -> i64 {
    if ts >= 1_000_000_000_000 {
        ts / 1000
    } else {
        ts
    }
}

pub(super) fn timestamp(value: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.timestamp())
}

pub(super) fn direct(user: &str) -> DirectPeer {
    DirectPeer {
        user: user.into(),
        chat: user.into(),
        tenant: None,
    }
}

pub(super) fn input(
    platform: ImPlatform,
    peer: DirectPeer,
    id: &str,
    time: i64,
    text: &str,
    reply: Option<&str>,
) -> Option<DirectInput> {
    if !peer.valid_for(platform) || id.is_empty() || time <= 0 || text.trim().is_empty() {
        return None;
    }
    // Several clients intercept a leading slash. Keep the original form valid
    // and accept a literal "Hope " only before a private control command.
    let text = if prefix(platform).is_empty() {
        text.to_owned()
    } else {
        let trimmed = text.trim();
        let value = trimmed
            .strip_prefix("Hope ")
            .filter(|s| s.starts_with("/ha_"))
            .unwrap_or(trimmed);
        let hint = ha_core::personal_assistant_im::DIRECT_ACTIVATION_HINT;
        if let Some(cmd) = value
            .strip_prefix(hint)
            .and_then(|v| v.trim_start().strip_prefix("Hope /ha_activate "))
        {
            format!("/ha_activate {cmd}")
        } else {
            value.to_owned()
        }
    };
    Some(DirectInput {
        peer,
        message_id: id.into(),
        parent_id: reply.map(str::to_owned),
        sent_at: time,
        text,
    })
}

pub(super) fn prefix(platform: ImPlatform) -> &'static str {
    match platform {
        ImPlatform::Slack | ImPlatform::Discord | ImPlatform::Irc | ImPlatform::Googlechat => {
            "Hope "
        }
        _ => "",
    }
}

/// No split, automatic retry or alternative recipient on rejected or uncertain writes.
pub(super) fn bounded(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let hint = "… [Hope]";
    let prefix = ha_core::truncate_utf8(text, max_bytes.saturating_sub(hint.len()));
    format!("{prefix}{hint}")
}

pub(super) async fn pinned(origin: &str) -> Result<Client> {
    network::client(&[origin]).await
}
