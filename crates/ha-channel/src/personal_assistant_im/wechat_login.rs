//! A short-lived, owner-only login. Neither the ordinary channel login map
//! nor the renderer ever receives this bot's token.
use super::{credentials::DirectSecret, network, AssistantImError, SessionDB};
use crate::channel::wechat::api::{WeChatApi, DEFAULT_WECHAT_BASE_URL, DEFAULT_WECHAT_BOT_TYPE};
use anyhow::Result;
use ha_core::personal_assistant_im::{ConnectionView, ImPlatform};
use serde::Serialize;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WechatLogin {
    pub login_id: String,
    pub qr_url: Option<String>,
    pub state: &'static str,
    pub subject: Option<String>,
}

struct Pending {
    id: String,
    expires: Instant,
    qr: String,
    base: String,
    expected: Option<ConnectionView>,
    result: Option<DirectSecret>,
}

static LOGIN: Mutex<Option<Pending>> = Mutex::const_new(None);

fn current<'a>(login: &'a mut Option<Pending>, id: &str) -> Result<&'a mut Pending> {
    if login
        .as_ref()
        .is_some_and(|entry| entry.expires <= Instant::now())
    {
        *login = None;
    }
    login
        .as_mut()
        .filter(|entry| entry.id == id)
        .ok_or_else(|| AssistantImError::StaleGeneration.into())
}

pub async fn wechat_login(db: Arc<SessionDB>, login_id: Option<String>) -> Result<WechatLogin> {
    login(&db, login_id).await.map_err(|err| {
        err.downcast_ref::<AssistantImError>()
            .copied()
            .unwrap_or(AssistantImError::Unavailable)
            .into()
    })
}

async fn login(db: &Arc<SessionDB>, login_id: Option<String>) -> Result<WechatLogin> {
    let mut slot = LOGIN.lock().await;
    let Some(id) = login_id else {
        let expected = db.run(|db| db.assistant_im_connection()).await?;
        let client = network::client(&[DEFAULT_WECHAT_BASE_URL]).await?;
        let qr = WeChatApi::fetch_qr_with(&client, DEFAULT_WECHAT_BOT_TYPE).await?;
        if qr.qrcode.is_empty()
            || qr.qrcode.len() > 4096
            || qr.qrcode_img_content.is_empty()
            || qr.qrcode_img_content.len() > 2048
        {
            return Err(AssistantImError::Unavailable.into());
        }
        let id = uuid::Uuid::new_v4().to_string();
        *slot = Some(Pending {
            id: id.clone(),
            expires: Instant::now() + Duration::from_secs(300),
            qr: qr.qrcode,
            base: DEFAULT_WECHAT_BASE_URL.into(),
            expected,
            result: None,
        });
        return Ok(WechatLogin {
            login_id: id,
            qr_url: Some(qr.qrcode_img_content),
            state: "waiting",
            subject: None,
        });
    };
    let pending = current(&mut slot, &id)?;
    let response = if pending.result.is_none() {
        let client = network::client(&[&pending.base]).await?;
        Some(WeChatApi::poll_qr_with(&client, &pending.base, &pending.qr, 3000).await?)
    } else {
        None
    };
    apply_response(&mut slot, id, response)
}

fn apply_response(
    slot: &mut Option<Pending>,
    id: String,
    response: Option<crate::channel::wechat::api::QrStatusResponse>,
) -> Result<WechatLogin> {
    let pending = current(slot, &id)?;
    let mut state = "waiting";
    if let Some(result) = response {
        match result.status.as_deref() {
            Some("scaned" | "scanned") => state = "scanned",
            Some("scaned_but_redirect") => {
                let host = result.redirect_host.ok_or(AssistantImError::Unavailable)?;
                pending.base = network::wechat_base(&format!("https://{host}"))?;
            }
            Some("confirmed") => {
                let base = network::wechat_base(
                    result
                        .baseurl
                        .as_deref()
                        .filter(|v| !v.is_empty())
                        .unwrap_or(&pending.base),
                )?;
                let secret = DirectSecret {
                    platform: ImPlatform::Wechat,
                    subject: result.ilink_bot_id.ok_or(AssistantImError::Unavailable)?,
                    token: result.bot_token.ok_or(AssistantImError::Unavailable)?,
                    wechat_base: Some(base),
                    wechat_owner: result.ilink_user_id,
                };
                secret.validate()?;
                pending.result = Some(secret);
            }
            Some("expired" | "canceled" | "cancelled") => {
                *slot = None;
                return Err(AssistantImError::StaleGeneration.into());
            }
            Some("wait") | None => (),
            _ => return Err(AssistantImError::Unavailable.into()),
        }
    }
    let subject = pending.result.as_ref().map(|value| value.subject.clone());
    if subject.is_some() {
        state = "ready";
    }
    Ok(WechatLogin {
        login_id: id,
        qr_url: None,
        state,
        subject,
    })
}

/// Scanning only stages the credentials. Replacing a connection still needs
/// an explicit owner save for this exact unexpired login.
pub(super) async fn take(id: &str) -> Result<(DirectSecret, Option<ConnectionView>)> {
    let mut slot = LOGIN.lock().await;
    let pending = current(&mut slot, id)?;
    let result = pending
        .result
        .take()
        .ok_or(AssistantImError::InvalidInput)?;
    let expected = pending.expected.take();
    *slot = None;
    Ok((result, expected))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::wechat::api::QrStatusResponse;

    fn pending() -> Pending {
        Pending {
            id: "requested".into(),
            expires: Instant::now() + Duration::from_secs(60),
            qr: "private-qr".into(),
            base: DEFAULT_WECHAT_BASE_URL.into(),
            expected: None,
            result: None,
        }
    }
    fn confirmed() -> QrStatusResponse {
        QrStatusResponse {
            status: Some("confirmed".into()),
            bot_token: Some("synthetic-token".into()),
            ilink_user_id: Some("owner@im.wechat".into()),
            ilink_bot_id: Some("bot@im.bot".into()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn owner_save_requires_this_unexpired_complete_login_exactly_once() {
        let mut slot = Some(pending());
        let id = "requested";
        assert!(apply_response(&mut slot, "old".into(), Some(confirmed())).is_err());
        let mut missing_owner = confirmed();
        missing_owner.ilink_user_id = None;
        assert!(apply_response(&mut slot, id.into(), Some(missing_owner)).is_err());
        let redirect = QrStatusResponse {
            status: Some("scaned_but_redirect".into()),
            redirect_host: Some("example.invalid".into()),
            ..Default::default()
        };
        assert!(apply_response(&mut slot, id.into(), Some(redirect)).is_err());
        assert!(slot.as_ref().unwrap().result.is_none());
        slot.as_mut().unwrap().expires = Instant::now();
        assert!(apply_response(&mut slot, id.into(), Some(confirmed())).is_err());
        assert!(slot.is_none());
        slot = Some(pending());
        let public = apply_response(&mut slot, id.into(), Some(confirmed())).unwrap();
        assert_eq!(public.state, "ready");
        assert_eq!(public.subject.as_deref(), Some("bot@im.bot"));
        let view = serde_json::to_string(&public).unwrap();
        for private in ["private-qr", "synthetic-token", "owner@im.wechat"] {
            assert!(!view.contains(private));
        }
        *LOGIN.lock().await = slot;
        assert!(take("old").await.is_err());
        let (secret, expected) = take(id).await.unwrap();
        assert!(expected.is_none());
        assert_eq!(secret.wechat_owner.as_deref(), Some("owner@im.wechat"));
        assert_eq!(secret.token, "synthetic-token");
        assert!(take(id).await.is_err());
    }
}
