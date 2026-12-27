//! Signed webhook transports use their own route on the loopback listener.
//! No ordinary "message" handler, attachments or callbacks for UI actions.
use super::private::{
    direct, field, input, pinned, response, seconds, timestamp, PrivateLogin, PrivateSecret, Target,
};
use super::{AssistantImError, PrivateInbox};
use crate::channel::{
    googlechat::{auth::GoogleChatAuth, jwt::GoogleChatJwtVerifier},
    line::webhook::verify_signature,
    webhook_server::{
        get_or_start_webhook_server, WebhookHandlerFn, WebhookRequest, WebhookResponse,
        WebhookServer,
    },
};
use anyhow::{ensure, Result};
use ha_core::personal_assistant_im::{DirectInput, DirectPeer, ImPlatform};
use reqwest::Client;
use serde_json::{json, Value};
use std::sync::Arc;

const GOOGLE: &str = "https://chat.googleapis.com/v1";
const GOOGLE_TOKEN: &str = "https://oauth2.googleapis.com/token";
const LINE: &str = "https://api.line.me/v2/bot";

pub(super) fn google_project(raw: &str) -> Option<String> {
    let v: Value = serde_json::from_str(raw).ok()?;
    let project = field(&v, "project_id")?;
    let email = field(&v, "client_email")?;
    if v["type"] != "service_account"
        || v["token_uri"] != GOOGLE_TOKEN
        || !email.ends_with(&format!("@{project}.iam.gserviceaccount.com"))
        || !project
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        || !ImPlatform::Googlechat.valid_subject(project)
    {
        return None;
    }
    Some(project.into())
}

async fn google_auth(raw: &str) -> Result<GoogleChatAuth> {
    ensure!(
        google_project(raw).is_some(),
        AssistantImError::InvalidInput
    );
    Ok(GoogleChatAuth::from_json(raw)?.with_client(pinned(GOOGLE_TOKEN).await?))
}

pub(super) async fn verify_google(raw: &str) -> Result<String> {
    let auth = google_auth(raw).await?;
    let token = auth.get_access_token().await?;
    response(
        pinned(GOOGLE)
            .await?
            .get(format!("{GOOGLE}/spaces?pageSize=1"))
            .bearer_auth(token),
    )
    .await?;
    google_project(raw).ok_or_else(|| AssistantImError::InvalidInput.into())
}

pub(super) async fn line_identity(token: &str) -> Result<String> {
    let me = response(
        pinned(LINE)
            .await?
            .get(format!("{LINE}/info"))
            .bearer_auth(token),
    )
    .await?;
    let id = field(&me, "userId").ok_or(AssistantImError::Unavailable)?;
    ensure!(
        ImPlatform::Line.valid_subject(id),
        AssistantImError::InvalidInput
    );
    Ok(id.into())
}

pub(super) enum Verification {
    Line(String),
    Google(String, GoogleChatJwtVerifier),
}

pub(super) enum Authorization {
    Line(String),
    Google(GoogleChatAuth),
}

pub(super) struct Webhook {
    pub http: Client,
    pub base: String,
    pub verification: Arc<Verification>,
    pub auth: Authorization,
}

impl Webhook {
    pub async fn connect(secret: &PrivateSecret) -> Result<Self> {
        match &secret.login {
            PrivateLogin::Line {
                channel_access_token,
                channel_secret,
            } => {
                ensure!(
                    line_identity(channel_access_token).await? == secret.subject,
                    AssistantImError::StaleGeneration
                );
                Ok(Self {
                    http: pinned(LINE).await?,
                    base: LINE.to_owned(),
                    verification: Arc::new(Verification::Line(channel_secret.clone())),
                    auth: Authorization::Line(channel_access_token.clone()),
                })
            }
            PrivateLogin::Googlechat {
                credentials_json,
                project_number,
            } => {
                ensure!(
                    google_project(credentials_json).as_ref() == Some(&secret.subject),
                    AssistantImError::StaleGeneration
                );
                let verifier =
                    GoogleChatJwtVerifier::with_client(pinned("https://www.googleapis.com").await?);
                Ok(Self {
                    http: pinned(GOOGLE).await?,
                    base: GOOGLE.into(),
                    verification: Arc::new(Verification::Google(project_number.clone(), verifier)),
                    auth: Authorization::Google(google_auth(credentials_json).await?),
                })
            }
            _ => Err(AssistantImError::InvalidInput.into()),
        }
    }

    pub async fn receive(&self, inbox: &PrivateInbox) -> Result<()> {
        let server = get_or_start_webhook_server().await?;
        let name = format!(
            "{}-{}",
            inbox.lease.platform.key(),
            inbox.lease.connection_id
        );
        let handler = handler(self.verification.clone(), inbox.clone());
        server.register_handler("pa", &name, handler.clone()).await;
        let _registration = Registration {
            server,
            name,
            handler,
        };
        std::future::pending().await
    }

    pub async fn send(&self, target: &Target<'_>, text: &str) -> Result<String> {
        let peer = target.peer;
        match &self.auth {
            Authorization::Line(token) => {
                let request = self
                    .http
                    .post(format!("{}/message/push", self.base))
                    .bearer_auth(token)
                    .json(&json!({"to":peer.user,"messages":[{"type":"text","text":text}]}));
                target.check().await?;
                let result = response(request).await?;
                let messages = result["sentMessages"]
                    .as_array()
                    .filter(|v| v.len() == 1)
                    .ok_or(AssistantImError::Unavailable)?;
                Ok(field(&messages[0], "id")
                    .ok_or(AssistantImError::Unavailable)?
                    .into())
            }
            Authorization::Google(auth) => {
                let token = auth.get_access_token().await?;
                let space = response(
                    self.http
                        .get(format!("{}/{}", self.base, peer.chat))
                        .bearer_auth(&token),
                )
                .await?;
                ensure!(
                    space["name"] == peer.chat && google_dm(&space),
                    AssistantImError::PermissionDenied
                );
                let url = format!("{}/{}/messages", self.base, peer.chat);
                let request = self
                    .http
                    .post(url)
                    .bearer_auth(token)
                    .json(&json!({"text":text}));
                target.check().await?;
                let result = response(request).await?;
                let name = field(&result, "name").ok_or(AssistantImError::Unavailable)?;
                ensure!(
                    message_in_space(name, &peer.chat),
                    AssistantImError::Unavailable
                );
                Ok(name.into())
            }
        }
    }
}

// A reconnect can register a new callback before the old future drops.
struct Registration {
    server: Arc<WebhookServer>,
    name: String,
    handler: WebhookHandlerFn,
}
impl Drop for Registration {
    fn drop(&mut self) {
        let (server, name, handler) =
            (self.server.clone(), self.name.clone(), self.handler.clone());
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                server.unregister_if_current("pa", &name, &handler).await;
            });
        }
    }
}

pub(super) fn handler(verifier: Arc<Verification>, inbox: PrivateInbox) -> WebhookHandlerFn {
    Arc::new(move |req: WebhookRequest| {
        let inbox = inbox.clone();
        let verification = verifier.clone();
        Box::pin(async move {
            let status = match decode(&verification, &req, &inbox.lease.subject).await {
                Err(_) => 403,
                Ok(messages) => {
                    for input in messages {
                        if inbox.consume(input).await.is_err() {
                            return WebhookResponse {
                                status: 503,
                                body: "{}".into(),
                            };
                        }
                    }
                    200
                }
            };
            WebhookResponse {
                status,
                body: "{}".into(),
            }
        })
    })
}

async fn decode(
    key: &Verification,
    req: &WebhookRequest,
    subject: &str,
) -> Result<Vec<DirectInput>> {
    ensure!(
        req.body.len() <= 1024 * 1024,
        AssistantImError::InvalidInput
    );
    match key {
        Verification::Line(secret) => {
            let signature = req
                .headers
                .get("x-line-signature")
                .ok_or(AssistantImError::PermissionDenied)?;
            ensure!(
                verify_signature(&req.body, signature, secret),
                AssistantImError::PermissionDenied
            );
            let body: Value = serde_json::from_slice(&req.body)?;
            ensure!(
                body["destination"] == subject,
                AssistantImError::PermissionDenied
            );
            let events = body["events"]
                .as_array()
                .filter(|v| v.len() <= 100)
                .ok_or(AssistantImError::InvalidInput)?;
            Ok(events
                .iter()
                .filter_map(|e| line_input(e, subject))
                .collect())
        }
        Verification::Google(project, verifier) => {
            verifier
                .verify_authz_header(
                    req.headers.get("authorization").map(String::as_str),
                    project,
                )
                .await?;
            let body = serde_json::from_slice(&req.body)?;
            Ok(google_input(&body).into_iter().collect())
        }
    }
}

pub(super) fn line_input(event: &Value, bot: &str) -> Option<DirectInput> {
    let source = &event["source"];
    let message = &event["message"];
    let user = field(source, "userId")?;
    if event["type"] != "message"
        || event["mode"] != "active"
        || message["type"] != "text"
        || source["type"] != "user"
        || user == bot
        || !source["groupId"].is_null()
        || !source["roomId"].is_null()
    {
        return None;
    }
    input(
        ImPlatform::Line,
        direct(user),
        field(message, "id")?,
        seconds(event["timestamp"].as_i64()?),
        field(message, "text")?,
        field(message, "quotedMessageId"),
    )
}

fn google_dm(space: &Value) -> bool {
    space["singleUserBotDm"] != false
        && (space["spaceType"] == "DIRECT_MESSAGE"
            || (space["spaceType"].is_null() && space["type"] == "DM"))
}

fn message_in_space(name: &str, space: &str) -> bool {
    name.strip_prefix(space)
        .and_then(|s| s.strip_prefix("/messages/"))
        .is_some_and(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|v| v.is_ascii_alphanumeric() || b"._-".contains(&v))
        })
}

pub(super) fn google_input(body: &Value) -> Option<DirectInput> {
    let message = &body["message"];
    let space = &body["space"];
    let chat = field(space, "name")?;
    let user = field(&message["sender"], "name")?;
    let name = field(message, "name")?;
    if body["type"] != "MESSAGE"
        || !google_dm(space)
        || !message_in_space(name, chat)
        || ["attachment", "cards", "cardsV2"]
            .iter()
            .any(|key| super::inbound::nonempty(&message[*key]))
        || message["sender"]["type"] != "HUMAN"
        || body["user"]["name"] != user
        || !message["lastUpdateTime"].is_null()
            && message["lastUpdateTime"] != message["createTime"]
        || field(&message["space"], "name").is_some_and(|s| s != chat)
    {
        return None;
    }
    let parent = field(&message["quotedMessageMetadata"], "name");
    if !message["quotedMessageMetadata"].is_null()
        && parent.is_none_or(|p| !message_in_space(p, chat))
    {
        return None;
    }
    input(
        ImPlatform::Googlechat,
        DirectPeer {
            user: user.into(),
            chat: chat.into(),
            tenant: None,
        },
        name,
        timestamp(field(message, "createTime")?)?,
        field(message, "text")?,
        parent,
    )
}
