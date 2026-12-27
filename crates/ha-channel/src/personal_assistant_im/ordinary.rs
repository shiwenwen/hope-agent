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
    match id {
        ChannelId::Feishu => Some(ImPlatform::Feishu),
        ChannelId::QqBot => Some(ImPlatform::Qqbot),
        ChannelId::WeChat => Some(ImPlatform::Wechat),
        _ => None,
    }
}

fn subject(platform: ImPlatform, credentials: &Value) -> Option<String> {
    let key = if platform == ImPlatform::Wechat {
        "remoteAccountId"
    } else {
        "appId"
    };
    let id = credentials.get(key)?.as_str()?.trim();
    let canonical = match platform {
        ImPlatform::Qqbot => id.trim_start_matches('0').to_owned(),
        ImPlatform::Feishu => id.to_ascii_lowercase(),
        _ => id.to_owned(),
    };
    platform.valid_subject(&canonical).then_some(canonical)
}

pub(crate) async fn guard(id: &ChannelId, credentials: &Value) -> Result<Option<std::fs::File>> {
    let Some(platform) = platform(id) else {
        return Ok(None);
    };
    let guard = purpose_guard().await?;
    let subject = subject(platform, credentials);
    let db = ha_core::get_session_db().ok_or(AssistantImError::Unavailable)?;
    db.run(move |db| db.check_ordinary_direct_bot(platform, subject.as_deref()))
        .await?;
    Ok(Some(guard))
}

pub(crate) async fn claim_start(account: &ChannelAccountConfig) -> Result<()> {
    let Some(platform) = platform(&account.channel_id) else {
        return Ok(());
    };
    let subject = subject(platform, &account.credentials);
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
    let config =
        ha_core::blocking::run_blocking(ha_core::config::reload_config_snapshot_from_disk).await?;
    for account in config
        .channels
        .accounts
        .iter()
        .filter(|a| platform(&a.channel_id) == Some(selected))
    {
        let id = subject(selected, &account.credentials).ok_or(AssistantImError::IdentityInUse)?;
        db.run(move |db| db.claim_ordinary_direct_bot(selected, &id))
            .await?;
    }
    Ok(())
}
