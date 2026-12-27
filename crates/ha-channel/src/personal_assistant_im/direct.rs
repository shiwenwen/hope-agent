use super::{
    credentials::{DirectSecret, WechatState},
    network, AssistantImError, PrivateInbox,
};
use crate::channel::{
    feishu::{api::FeishuApi, auth::FeishuAuth, ws_event},
    qqbot::{
        api::{QqBotApi, QQBOT_API_BASE_URL},
        auth::QqBotAuth,
        gateway,
    },
    wechat::api::WeChatApi,
};
use anyhow::Result;
use ha_core::personal_assistant_im::{
    ImPlatform, PollLease, ACTIVATE_PREFIX, DIRECT_ACTIVATE_COMMAND, DIRECT_ACTIVATION_HINT,
    MAX_REPLY_CHARS,
};
use std::sync::Arc;

pub(super) enum DirectClient {
    Feishu(FeishuApi, &'static str),
    Private(Box<super::private::PrivateClient>),
    Qqbot(Box<QqBotApi>),
    Wechat(WeChatApi, String),
}

fn qq_shards(info: &crate::channel::qqbot::api::GatewayBotInfo) -> Result<u64> {
    let count = gateway::normalize_shard_count(info.shards);
    let limit = &info.session_start_limit;
    if count > 64 || (limit.total != 0 && limit.remaining < count) {
        return Err(AssistantImError::Unavailable.into());
    }
    Ok(count)
}

impl DirectClient {
    pub(super) async fn create(secret: &DirectSecret) -> Result<Self> {
        secret.validate()?;
        Ok(match secret.platform {
            ImPlatform::Feishu | ImPlatform::Lark => {
                let (domain, origin, suffix) = if secret.platform == ImPlatform::Lark {
                    ("lark", "https://open.larksuite.com", ".larksuite.com")
                } else {
                    ("feishu", "https://open.feishu.cn", ".feishu.cn")
                };
                let http = network::client(&[origin]).await?;
                let auth =
                    FeishuAuth::with_client(&secret.subject, &secret.token, domain, http.clone());
                Self::Feishu(FeishuApi::with_client(Arc::new(auth), http), suffix)
            }
            ImPlatform::Qqbot => {
                let http = network::client(&["https://bots.qq.com", QQBOT_API_BASE_URL]).await?;
                let auth = QqBotAuth::with_client(&secret.subject, &secret.token, http.clone());
                Self::Qqbot(Box::new(QqBotApi::with_client(
                    Arc::new(auth),
                    QQBOT_API_BASE_URL,
                    http,
                )))
            }
            ImPlatform::Wechat => {
                let origin = network::wechat_base(
                    secret
                        .wechat_base
                        .as_deref()
                        .ok_or(AssistantImError::InvalidInput)?,
                )?;
                let owner = secret
                    .wechat_owner
                    .clone()
                    .ok_or(AssistantImError::InvalidInput)?;
                let http = network::client(&[&origin]).await?;
                Self::Wechat(
                    WeChatApi::with_client(Some(secret.token.clone()), origin, http),
                    owner,
                )
            }
            _ => return Err(AssistantImError::InvalidInput.into()),
        })
    }

    pub(super) async fn verify(secret: &DirectSecret) -> Result<()> {
        match Self::create(secret).await? {
            Self::Feishu(api, suffix) => {
                if api.get_bot_info().await?.open_id.is_empty() {
                    return Err(AssistantImError::Unavailable.into());
                }
                network::gateway_url(&api.get_ws_endpoint().await?.url, suffix)?;
            }
            Self::Qqbot(api) => {
                let info = api.get_gateway_bot_info().await?;
                network::gateway_url(&info.url, ".qq.com")?;
                qq_shards(&info)?;
            }
            Self::Private(_) | Self::Wechat(..) => {
                return Err(AssistantImError::InvalidInput.into())
            }
        }
        Ok(())
    }

    pub(super) async fn receive(&self, inbox: &PrivateInbox) -> Result<()> {
        match self {
            Self::Feishu(api, suffix) => {
                let endpoint = api.get_ws_endpoint().await?;
                let mut socket = network::socket(&endpoint.url, suffix).await?;
                ws_event::receive_private(&mut socket, &endpoint, inbox).await
            }
            Self::Qqbot(api) => {
                let info = api.get_gateway_bot_info().await?;
                let count = qq_shards(&info)?;
                let limit = info.session_start_limit;
                let token = api.auth.get_token().await?;
                let url = &info.url;
                let token = &token;
                futures_util::future::try_join_all((0..count).map(|shard| async move {
                    tokio::time::sleep(gateway::identify_start_delay(shard, limit.max_concurrency))
                        .await;
                    let mut socket = network::socket(url, ".qq.com").await?;
                    gateway::receive_private(&mut socket, token, shard, count, inbox).await
                }))
                .await?;
                Ok(())
            }
            Self::Private(api) => api.receive(inbox).await,
            Self::Wechat(api, owner) => inbox.poll_wechat(api, owner).await,
        }
    }

    /// A single mutation, no split messages, retries or fallback recipient.
    pub(super) async fn send(
        &self,
        db: &Arc<super::SessionDB>,
        lease: &PollLease,
        text: &str,
        activation: Option<&str>,
        reply_id: Option<&str>,
        source: &ha_core::personal_assistant_im::DirectMessageSource,
    ) -> Result<String> {
        let peer = lease
            .peer
            .as_ref()
            .filter(|p| p.valid_for(lease.platform))
            .ok_or(AssistantImError::PermissionDenied)?;
        let body;
        let text = if let Some(callback) = activation {
            let code = callback
                .strip_prefix(ACTIVATE_PREFIX)
                .filter(|v| !v.is_empty() && v.len() <= 64)
                .ok_or(AssistantImError::InvalidInput)?;
            let prefix = super::private::prefix(lease.platform);
            body = format!("{DIRECT_ACTIVATION_HINT}\n{prefix}{DIRECT_ACTIVATE_COMMAND}{code}");
            &body
        } else {
            text
        };
        if text.is_empty() || text.chars().count() > MAX_REPLY_CHARS {
            return Err(AssistantImError::InvalidInput.into());
        }
        match self {
            Self::Private(api) => api.send(db, lease, text, source).await,
            Self::Feishu(api, _)
                if matches!(lease.platform, ImPlatform::Feishu | ImPlatform::Lark) =>
            {
                api.send_message(&peer.chat, text, None).await
            }
            Self::Qqbot(api) if lease.platform == ImPlatform::Qqbot => {
                let result = api.send_c2c_message(&peer.user, text, reply_id).await?;
                if result.get("code").is_some_and(|v| v != 0) {
                    return Err(AssistantImError::Unavailable.into());
                }
                result["id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| AssistantImError::Unavailable.into())
            }
            Self::Wechat(api, owner)
                if lease.platform == ImPlatform::Wechat && owner == &peer.user =>
            {
                let reference = lease.credential_ref.clone();
                let context =
                    ha_core::blocking::run_blocking(move || WechatState::read(&reference)).await?;
                if context.generation != lease.generation
                    || context.user != peer.user
                    || context.context_token.is_empty()
                {
                    return Err(AssistantImError::StaleGeneration.into());
                }
                api.send_text(owner, text, Some(&context.context_token))
                    .await
            }
            _ => Err(AssistantImError::StaleGeneration.into()),
        }
    }
}
