//! An assistant never starts a second consumer on an ordinary bot. Both
//! config writers use the same lock. Worker startup additionally checks the
//! durable role in case it received a stale or manually edited snapshot.
use super::{purpose_guard, AssistantImError, SessionDB};
use anyhow::Result;
use ha_core::channel::types::{ChannelAccountConfig, ChannelId};
use ha_core::personal_assistant_im::ImPlatform;
use serde_json::Value;
use std::sync::Arc;

fn platform(id: &ChannelId) -> Option<ImPlatform> {
    Some(match id {
        ChannelId::Feishu => ImPlatform::Feishu,
        ChannelId::QqBot => ImPlatform::Qqbot,
        ChannelId::WeChat => ImPlatform::Wechat,
        ChannelId::WeCom => ImPlatform::Wecom,
        ChannelId::Discord => ImPlatform::Discord,
        ChannelId::Slack => ImPlatform::Slack,
        ChannelId::WhatsApp => ImPlatform::Whatsapp,
        ChannelId::Signal => ImPlatform::Signal,
        ChannelId::IMessage => ImPlatform::Imessage,
        ChannelId::Line => ImPlatform::Line,
        ChannelId::GoogleChat => ImPlatform::Googlechat,
        ChannelId::Irc => ImPlatform::Irc,
        _ => return None,
    })
}

pub(super) fn local_subject(platform: ImPlatform, credentials: &Value) -> Option<String> {
    let get = |key: &str| {
        credentials
            .get(key)?
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let id = match platform {
        ImPlatform::Feishu | ImPlatform::Lark => get("appId")?.to_ascii_lowercase(),
        ImPlatform::Qqbot => get("appId")?.trim_start_matches('0').to_owned(),
        ImPlatform::Wechat => get("remoteAccountId")?.to_owned(),
        ImPlatform::Wecom => get("botId")?.to_owned(),
        ImPlatform::Slack => super::gateway::slack_app(get("appToken")?)?.to_owned(),
        ImPlatform::Googlechat => super::callbacks::google_project(get("credentialsJson")?)?,
        ImPlatform::Imessage => "macos".into(),
        ImPlatform::Signal => get("account")?.to_owned(),
        ImPlatform::Irc => {
            let nick = get("nick")?;
            let account = get("saslUsername")
                .or_else(|| get("account"))
                .unwrap_or(nick);
            // An authenticated alias cannot safely prove disjoint ownership.
            if !account.eq_ignore_ascii_case(nick) {
                return None;
            }
            super::live::irc_identity(get("server")?.trim_end_matches('.'), nick)?
        }
        _ => return None,
    };
    platform.valid_subject(&id).then_some(id)
}

// Do not add a network dependency to ordinary accounts without a conflicting
// PA role. For opaque tokens, only the provider (or bridge) can identify the
// account. Never derive an id by hashing a token or trusting a display name.
async fn subject(
    db: &Arc<SessionDB>,
    platform: ImPlatform,
    credentials: &Value,
    registering: bool,
) -> Option<String> {
    if !matches!(
        platform,
        ImPlatform::Line | ImPlatform::Whatsapp | ImPlatform::Discord
    ) {
        return local_subject(platform, credentials);
    }
    if !registering
        && db
            .run(move |db| db.check_ordinary_direct_bot(platform, None))
            .await
            .is_ok()
    {
        return None;
    }
    let get = |key: &str| {
        credentials
            .get(key)?
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    match platform {
        ImPlatform::Line => super::callbacks::line_identity(get("channelAccessToken")?)
            .await
            .ok(),
        ImPlatform::Whatsapp => super::bridge::whatsapp_identity(get("baseUrl")?, get("token"))
            .await
            .ok(),
        ImPlatform::Discord => super::gateway::discord_identity(get("token")?).await.ok(),
        _ => None,
    }
}

pub(crate) async fn guard(id: &ChannelId, credentials: &Value) -> Result<Option<std::fs::File>> {
    let Some(platform) = platform(id) else {
        return Ok(None);
    };
    let guard = purpose_guard().await?;
    let db = ha_core::get_session_db().ok_or(AssistantImError::Unavailable)?;
    let subject = subject(db, platform, credentials, false).await;
    db.run(move |db| db.check_ordinary_direct_bot(platform, subject.as_deref()))
        .await?;
    Ok(Some(guard))
}

pub(crate) async fn claim_start(account: &ChannelAccountConfig) -> Result<()> {
    let Some(platform) = platform(&account.channel_id) else {
        return Ok(());
    };
    claim_identity(platform, local_subject(platform, &account.credentials)).await
}

// Workers with opaque credentials already authenticate before starting their
// receiver. Use the provider's response for a durable claim, even if this is
// the very first account and there is no private connection on disk yet.
pub(crate) async fn claim_verified(account: &ChannelAccountConfig, id: Option<&str>) -> Result<()> {
    let platform = platform(&account.channel_id).ok_or(AssistantImError::InvalidInput)?;
    let subject = match platform {
        ImPlatform::Whatsapp => id.and_then(super::bridge::phone),
        ImPlatform::Discord | ImPlatform::Line => {
            id.filter(|s| platform.valid_subject(s)).map(str::to_owned)
        }
        _ => return Err(AssistantImError::InvalidInput.into()),
    };
    claim_identity(platform, subject).await
}

async fn claim_identity(platform: ImPlatform, subject: Option<String>) -> Result<()> {
    let db = ha_core::get_session_db().ok_or(AssistantImError::Unavailable)?;
    db.run(move |db| match subject {
        Some(id) => db.claim_ordinary_direct_bot(platform, &id),
        None => db.check_ordinary_direct_bot(platform, None),
    })
    .await
}

/// Called with purpose_guard held. Include disabled accounts. We cannot
/// prove that a legacy WeChat token with no bot id names a different bot.
pub(super) async fn register(db: &Arc<SessionDB>, selected: ImPlatform) -> Result<()> {
    let selected = if selected == ImPlatform::Lark {
        ImPlatform::Feishu
    } else {
        selected
    };
    let config =
        ha_core::blocking::run_blocking(ha_core::config::reload_config_snapshot_from_disk).await?;
    for account in config
        .channels
        .accounts
        .iter()
        .filter(|a| platform(&a.channel_id) == Some(selected))
    {
        let id = subject(db, selected, &account.credentials, true)
            .await
            .ok_or(AssistantImError::IdentityInUse)?;
        db.run(move |db| db.claim_ordinary_direct_bot(selected, &id))
            .await?;
    }
    Ok(())
}
