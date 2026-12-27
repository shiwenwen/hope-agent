//! The owner supplies an existing bridge. Neither transport installs binaries,
//! starts a daemon, follows redirects, or accepts a host from inbound content.
use super::private::{
    direct, field, input, response, seconds, PrivateLogin, PrivateSecret, Target,
};
use super::{now, AssistantImError, PrivateInbox};
use crate::channel::{
    signal::sse::SseDecoder,
    whatsapp::api::{BridgeMessage, HealthResponse, SendResponse},
};
use anyhow::{ensure, Result};
use futures_util::StreamExt;
use ha_core::personal_assistant_im::{DirectInput, ImPlatform};
use ha_core::security::ssrf::{check_url, resolve_checked_destination, SsrfPolicy};
use reqwest::Client;
use serde_json::{json, Value};
use std::time::Duration;
use url::Url;
use uuid::Uuid;

pub(super) fn whatsapp_root(raw: &str) -> Result<String> {
    let url = Url::parse(raw)?;
    let host = url.host_str().ok_or(AssistantImError::InvalidInput)?;
    let local = host == "127.0.0.1" && url.port().is_some_and(|p| p >= 1024);
    ensure!(
        raw.len() <= 1024
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && (url.scheme() == "https" || (url.scheme() == "http" && local))
            && url
                .path()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/-_.".contains(&b)),
        AssistantImError::InvalidInput
    );
    Ok(url.as_str().trim_end_matches('/').into())
}

async fn client(base: &str) -> Result<Client> {
    let parsed = Url::parse(base)?;
    let policy =
        if parsed.host_str() == Some("127.0.0.1") && parsed.port().is_some_and(|p| p >= 1024) {
            SsrfPolicy::Default
        } else {
            SsrfPolicy::Strict
        };
    let url = check_url(base, policy, &[]).await?;
    let host = url.host_str().ok_or(AssistantImError::InvalidInput)?;
    let port = url
        .port_or_known_default()
        .ok_or(AssistantImError::InvalidInput)?;
    let addresses = resolve_checked_destination(host, port, policy, &[]).await?;
    Ok(Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(8))
        .resolve_to_addrs(host, &addresses)
        .build()?)
}

pub(super) fn phone(raw: &str) -> Option<String> {
    let raw = raw.strip_prefix('+').unwrap_or(raw);
    let number = format!("+{raw}");
    ImPlatform::Whatsapp
        .valid_subject(&number)
        .then_some(number)
}

async fn health(http: &Client, base: &str, token: Option<&str>) -> Result<String> {
    let mut req = http
        .get(format!("{base}/api/health"))
        .timeout(Duration::from_secs(10));
    if let Some(token) = token {
        req = req.bearer_auth(token);
    }
    let status: HealthResponse = serde_json::from_value(response(req).await?)?;
    status.validate_security()?;
    ensure!(
        status.connected && status.error.as_deref().is_none_or(str::is_empty),
        AssistantImError::Unavailable
    );
    status
        .phone
        .as_deref()
        .and_then(phone)
        .ok_or_else(|| AssistantImError::Unavailable.into())
}

pub(super) async fn whatsapp_identity(root: &str, token: Option<&str>) -> Result<String> {
    let base = whatsapp_root(root)?;
    health(&client(&base).await?, &base, token).await
}

pub(super) fn whatsapp_input(msg: BridgeMessage, owner: &str) -> Option<DirectInput> {
    let sender = msg.sender_id.as_deref()?;
    let chat = msg.chat_id.as_deref()?;
    if msg.from_me
        || msg.chat_title.as_deref().is_some_and(|t| !t.is_empty())
        || !msg.attachments.is_empty()
        || !whatsapp_same_user(sender, chat)
        || whatsapp_same_user(owner, sender)
    {
        return None;
    }
    input(
        ImPlatform::Whatsapp,
        direct(chat),
        msg.id.as_deref()?,
        seconds(msg.timestamp?),
        msg.text.as_deref()?,
        msg.reply_to.as_deref(),
    )
}

fn whatsapp_same_user(a: &str, b: &str) -> bool {
    fn number(v: &str) -> Option<String> {
        let v = match v.split_once('@') {
            Some((n, "s.whatsapp.net" | "c.us")) => n,
            Some(_) => return None,
            None => v,
        };
        phone(v)
    }
    a == b || number(a).is_some_and(|v| number(b).as_ref() == Some(&v))
}

fn signal_base(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}
async fn rpc(http: &Client, base: &str, method: &str, params: Value) -> Result<Value> {
    let id = Uuid::new_v4().to_string();
    let data = response(
        http.post(format!("{base}/api/v1/rpc"))
            .timeout(Duration::from_secs(20))
            .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})),
    )
    .await?;
    ensure!(
        data["id"] == id
            && data["jsonrpc"] == "2.0"
            && data["error"].is_null()
            && !data["result"].is_null(),
        AssistantImError::Unavailable
    );
    Ok(data["result"].clone())
}

async fn signal_account(http: &Client, base: &str, account: &str) -> Result<String> {
    let list = rpc(http, base, "listAccounts", json!({})).await?;
    let mut matches = list
        .as_array()
        .ok_or(AssistantImError::Unavailable)?
        .iter()
        .filter(|a| a["number"] == account);
    let row = matches.next().ok_or(AssistantImError::Unavailable)?;
    let id = field(row, "aci").ok_or(AssistantImError::Unavailable)?;
    ensure!(
        matches.next().is_none() && direct(id).valid_for(ImPlatform::Signal),
        AssistantImError::InvalidInput
    );
    Ok(id.to_owned())
}

pub(super) async fn signal_identity(account: &str, port: u16) -> Result<(String, Option<String>)> {
    let base = signal_base(port);
    let aci = signal_account(&client(&base).await?, &base, account).await?;
    Ok((account.to_owned(), Some(aci)))
}

pub(super) fn signal_input(raw: &Value, account: &str, aci: &str) -> Option<DirectInput> {
    let outer = raw.get("params").unwrap_or(raw);
    let outer = outer.get("result").unwrap_or(outer);
    let account_id = field(outer, "account")?;
    let env = &outer["envelope"];
    let msg = &env["dataMessage"];
    let user = field(env, "sourceUuid")?;
    if ![account, aci].contains(&account_id)
        || user == aci
        || env["sourceNumber"] == account
        || !env["syncMessage"].is_null()
        || !env["editMessage"].is_null()
        || [
            "groupInfo",
            "groupV2",
            "reaction",
            "remoteDelete",
            "storyContext",
            "groupId",
        ]
        .iter()
        .any(|key| !msg[*key].is_null())
        || msg["viewOnce"] == true
        || msg["expiresInSeconds"].as_i64().unwrap_or(0) > 0
        || msg["attachments"].as_array().is_some_and(|a| !a.is_empty())
    {
        return None;
    }
    let ts = msg["timestamp"].as_i64()?;
    let parent = if msg["quote"].is_null() {
        None
    } else {
        let quote = &msg["quote"];
        if field(quote, "authorUuid").is_some_and(|author| author != aci)
            || field(quote, "authorNumber").is_some_and(|author| author != account)
        {
            return None;
        }
        Some(quote["id"].as_i64()?.to_string())
    };
    input(
        ImPlatform::Signal,
        direct(user),
        &ts.to_string(),
        seconds(ts),
        field(msg, "message")?,
        parent.as_deref(),
    )
}

pub(super) enum Bridge {
    Whatsapp {
        http: Client,
        base: String,
        token: String,
    },
    Signal {
        http: Client,
        base: String,
        aci: String,
    },
}

impl Bridge {
    pub async fn connect(secret: &PrivateSecret) -> Result<Self> {
        Ok(match &secret.login {
            PrivateLogin::Whatsapp { base_url, token } => {
                let base = whatsapp_root(base_url)?;
                Self::Whatsapp {
                    http: client(&base).await?,
                    base,
                    token: token.clone(),
                }
            }
            PrivateLogin::Signal { account, port } => {
                let base = signal_base(*port);
                ensure!(
                    account == &secret.subject,
                    AssistantImError::StaleGeneration
                );
                Self::Signal {
                    http: client(&base).await?,
                    base,
                    aci: secret
                        .binding
                        .clone()
                        .ok_or(AssistantImError::Unavailable)?,
                }
            }
            _ => return Err(AssistantImError::InvalidInput.into()),
        })
    }

    pub async fn receive(&self, inbox: &PrivateInbox) -> Result<()> {
        let owner = &inbox.lease.subject;
        match self {
            Self::Whatsapp { http, base, token } => {
                // Include a small overlap and re-read recent messages after restart.
                // Only a committed normalized ID consumes an event.
                let mut since = now().saturating_sub(300);
                loop {
                    ensure!(
                        health(http, base, Some(token)).await? == *owner,
                        AssistantImError::StaleGeneration
                    );
                    let data = response(
                        http.get(format!("{base}/api/messages"))
                            .query(&[("since", since)])
                            .bearer_auth(token)
                            .timeout(Duration::from_secs(40)),
                    )
                    .await?;
                    let messages = data["messages"]
                        .as_array()
                        .ok_or(AssistantImError::Unavailable)?;
                    if !messages.is_empty() {
                        ensure!(
                            health(http, base, Some(token)).await? == *owner,
                            AssistantImError::StaleGeneration
                        );
                        for raw in messages {
                            if let Some(at) = raw["timestamp"].as_i64() {
                                since = since.max(seconds(at).min(now()).saturating_sub(1));
                            }
                            if raw["isGroup"] == true
                                || raw["isStatus"] == true
                                || raw["isBroadcast"] == true
                                || raw["isBot"] == true
                                || raw["isEdit"] == true
                            {
                                continue;
                            }
                            if let Ok(msg) = serde_json::from_value(raw.clone()) {
                                if let Some(input) = whatsapp_input(msg, owner) {
                                    inbox.consume(input).await?;
                                }
                            }
                        }
                    }
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
            Self::Signal { http, base, aci } => {
                ensure!(
                    signal_account(http, base, owner).await? == *aci,
                    AssistantImError::StaleGeneration
                );
                let req = http
                    .get(format!("{base}/api/v1/events"))
                    .query(&[("account", owner)])
                    .header("Accept", "text/event-stream");
                let resp = tokio::time::timeout(Duration::from_secs(15), req.send()).await??;
                ensure!(resp.status().is_success(), AssistantImError::Unavailable);
                let mut bytes = resp.bytes_stream();
                let mut decoder = SseDecoder::default();
                while let Some(chunk) = bytes.next().await {
                    for byte in chunk? {
                        if let Some(event) = decoder.push(byte)? {
                            if !matches!(event.event.as_str(), "receive" | "message" | "") {
                                continue;
                            }
                            if let Ok(raw) = serde_json::from_str(&event.data) {
                                if let Some(input) = signal_input(&raw, owner, aci) {
                                    inbox.consume(input).await?;
                                }
                            }
                        }
                    }
                }
                Err(AssistantImError::Unavailable.into())
            }
        }
    }

    pub async fn send(&self, target: &Target<'_>, text: &str) -> Result<String> {
        let owner = &target.lease.subject;
        match self {
            Self::Whatsapp { http, base, token } => {
                ensure!(
                    health(http, base, Some(token)).await? == *owner,
                    AssistantImError::StaleGeneration
                );
                let req = http
                    .post(format!("{base}/api/send"))
                    .bearer_auth(token)
                    .timeout(Duration::from_secs(15))
                    .json(&json!({"chatId":target.peer.chat,"text":text}));
                target.check().await?;
                let result: SendResponse = serde_json::from_value(response(req).await?)?;
                ensure!(
                    result.success != Some(false) && result.delivery_error().is_none(),
                    AssistantImError::Unavailable
                );
                result
                    .message_id
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| AssistantImError::Unavailable.into())
            }
            Self::Signal { http, base, aci } => {
                ensure!(
                    signal_account(http, base, owner).await? == *aci,
                    AssistantImError::StaleGeneration
                );
                target.check().await?;
                let sent = rpc(
                    http,
                    base,
                    "send",
                    json!({"account":owner,"recipient":[target.peer.user],"message":text}),
                )
                .await?;
                if let Some(results) = sent.get("results") {
                    let rows = results
                        .as_array()
                        .filter(|a| a.len() == 1)
                        .ok_or(AssistantImError::Unavailable)?;
                    ensure!(rows[0]["type"] == "SUCCESS", AssistantImError::Unavailable);
                }
                Ok(sent["timestamp"]
                    .as_i64()
                    .filter(|t| *t > 0)
                    .ok_or(AssistantImError::Unavailable)?
                    .to_string())
            }
        }
    }
}
