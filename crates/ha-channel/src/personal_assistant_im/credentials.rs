use std::path::{Path, PathBuf};

use anyhow::Result;
use ha_core::personal_assistant_im::{AssistantImError, ImPlatform, PollLease};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DirectSecret {
    pub platform: ImPlatform,
    pub subject: String,
    pub token: String,
    pub wechat_base: Option<String>,
    pub wechat_owner: Option<String>,
}

impl DirectSecret {
    pub fn validate(&self) -> Result<()> {
        if super::private::uses_login(self.platform)
            || !self.platform.valid_subject(&self.subject)
            || self.token.is_empty()
            || self.token.len() > 4096
            || !self.token.bytes().all(|b| b.is_ascii_graphic())
            || self.wechat_base.is_some() != (self.platform == ImPlatform::Wechat)
            || self.wechat_owner.is_some() != (self.platform == ImPlatform::Wechat)
            || self
                .wechat_owner
                .as_ref()
                .is_some_and(|id| !ImPlatform::Wechat.valid_subject(id))
            || (matches!(self.platform, ImPlatform::Feishu | ImPlatform::Lark)
                && self.subject != self.subject.to_ascii_lowercase())
        {
            return Err(AssistantImError::InvalidInput.into());
        }
        Ok(())
    }
}

fn direct_path(dir: &Path, reference: &str, suffix: &str) -> Result<PathBuf> {
    let id = uuid::Uuid::parse_str(reference).map_err(|_| AssistantImError::InvalidInput)?;
    Ok(dir.join(format!("personal-assistant-im-{id}.{suffix}")))
}

pub(super) fn publish_private(secret: &super::private::PrivateSecret) -> Result<String> {
    let reference = uuid::Uuid::new_v4().to_string();
    let file = direct_path(&ha_core::paths::credentials_dir()?, &reference, "json")?;
    let bytes = serde_json::to_vec(secret)?;
    if bytes.len() > 32768 {
        return Err(AssistantImError::InvalidInput.into());
    }
    ha_core::platform::write_secure_file(&file, &bytes)?;
    Ok(reference)
}

pub(super) fn read_private(lease: &PollLease) -> Result<super::private::PrivateSecret> {
    let file = direct_path(
        &ha_core::paths::credentials_dir()?,
        &lease.credential_ref,
        "json",
    )?;
    if std::fs::metadata(&file)?.len() > 32768 {
        return Err(AssistantImError::Unavailable.into());
    }
    let secret: super::private::PrivateSecret = serde_json::from_slice(&std::fs::read(file)?)?;
    if secret.login.platform() != lease.platform || secret.subject != lease.subject {
        return Err(AssistantImError::StaleGeneration.into());
    }
    Ok(secret)
}

pub(super) fn publish_direct(secret: &DirectSecret) -> Result<String> {
    secret.validate()?;
    let reference = uuid::Uuid::new_v4().to_string();
    let file = direct_path(&ha_core::paths::credentials_dir()?, &reference, "json")?;
    ha_core::platform::write_secure_file(&file, &serde_json::to_vec(secret)?)?;
    Ok(reference)
}

pub(super) fn read_direct(lease: &PollLease) -> Result<DirectSecret> {
    let file = direct_path(
        &ha_core::paths::credentials_dir()?,
        &lease.credential_ref,
        "json",
    )?;
    if std::fs::metadata(&file)?.len() > 16384 {
        return Err(AssistantImError::Unavailable.into());
    }
    let secret: DirectSecret = serde_json::from_slice(&std::fs::read(file)?)?;
    secret.validate()?;
    if secret.platform != lease.platform || secret.subject != lease.subject {
        return Err(AssistantImError::StaleGeneration.into());
    }
    Ok(secret)
}

/// Stored outside sessions.db, config, ordinary account state and owner DTOs.
/// One file per immutable credential. Only the inbound worker updates it.
#[derive(Default, Serialize, Deserialize)]
pub(super) struct WechatState {
    pub cursor: String,
    pub generation: i64,
    pub user: String,
    pub context_token: String,
    pub observed_at: i64,
}

impl WechatState {
    pub fn read(reference: &str) -> Result<Self> {
        let file = direct_path(&ha_core::paths::credentials_dir()?, reference, "context")?;
        match std::fs::metadata(&file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Ok(m) if m.len() <= 262144 => Ok(serde_json::from_slice(&std::fs::read(file)?)?),
            _ => Err(AssistantImError::Unavailable.into()),
        }
    }

    pub fn save(&self, reference: &str) -> Result<()> {
        let dir = ha_core::paths::credentials_dir()?;
        if !direct_path(&dir, reference, "json")?.is_file() {
            return Err(AssistantImError::StaleGeneration.into());
        }
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() > 262144 {
            return Err(AssistantImError::InvalidInput.into());
        }
        ha_core::platform::write_secure_file(&direct_path(&dir, reference, "context")?, &bytes)?;
        Ok(())
    }
}

fn path(directory: &Path, reference: &str) -> Result<PathBuf> {
    uuid::Uuid::parse_str(reference).map_err(|_| AssistantImError::InvalidInput)?;
    Ok(directory.join(format!("personal-assistant-telegram-{reference}.token")))
}

fn valid_token(token: &str) -> bool {
    let Some((id, secret)) = token.split_once(':') else {
        return false;
    };
    !id.is_empty()
        && id.len() <= 20
        && id.bytes().all(|byte| byte.is_ascii_digit())
        && (20..=256).contains(&secret.len())
        && secret
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// A new immutable credential path is published before swapping the DB
/// reference. Readers never fall back to the old file after a rotation.
pub(super) fn publish(token: &str) -> Result<String> {
    publish_in(&ha_core::paths::credentials_dir()?, token)
}

fn publish_in(directory: &Path, token: &str) -> Result<String> {
    if !valid_token(token) {
        return Err(AssistantImError::InvalidInput.into());
    }
    std::fs::create_dir_all(directory)?;
    let reference = uuid::Uuid::new_v4().to_string();
    ha_core::platform::write_secure_file(&path(directory, &reference)?, token.as_bytes())?;
    Ok(reference)
}

pub(super) fn read(reference: &str) -> Result<String> {
    read_in(&ha_core::paths::credentials_dir()?, reference)
}

fn read_in(directory: &Path, reference: &str) -> Result<String> {
    let file = path(directory, reference)?;
    if std::fs::metadata(&file)?.len() > 512 {
        return Err(AssistantImError::Unavailable.into());
    }
    let token = std::fs::read_to_string(file)?;
    if !valid_token(&token) {
        return Err(AssistantImError::Unavailable.into());
    }
    Ok(token)
}

pub(super) fn remove(reference: &str) -> Result<()> {
    let dir = ha_core::paths::credentials_dir()?;
    for file in [
        path(&dir, reference)?,
        direct_path(&dir, reference, "json")?,
        direct_path(&dir, reference, "context")?,
    ] {
        match std::fs::remove_file(file) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn immutable_secret_files_cannot_select_an_arbitrary_path() {
        let dir = tempfile::tempdir().unwrap();
        let first = "12345:abcdefghijklmnopqrstuvwxyz";
        let second = "12345:ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let a = publish_in(dir.path(), first).unwrap();
        let b = publish_in(dir.path(), second).unwrap();
        assert_ne!(a, b);
        assert_eq!(read_in(dir.path(), &a).unwrap(), first);
        assert_eq!(read_in(dir.path(), &b).unwrap(), second);
        assert!(read_in(dir.path(), "../config").is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(path(dir.path(), &a).unwrap())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }
}
