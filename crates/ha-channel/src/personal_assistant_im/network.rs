//! No caller-provided API origins, implicit redirects, ambient credentials
//! or transport retries. Pin checked destinations for the private clients.
use super::AssistantImError;
use anyhow::Result;
use ha_core::security::ssrf::{check_url, resolve_checked_destination, SsrfPolicy};
use std::time::Duration;
use url::Url;

fn origin(url: &Url, scheme: &str, suffix: &str) -> Result<()> {
    if url.scheme() != scheme
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port_or_known_default() != Some(443)
        || url.fragment().is_some()
        || !url.host_str().is_some_and(|host| host.ends_with(suffix))
    {
        return Err(AssistantImError::InvalidInput.into());
    }
    Ok(())
}

pub(super) fn wechat_base(value: &str) -> Result<String> {
    let url = Url::parse(value)?;
    origin(&url, "https", ".weixin.qq.com")?;
    if url.path() != "/" || url.query().is_some() {
        return Err(AssistantImError::InvalidInput.into());
    }
    Ok(url.origin().ascii_serialization())
}

pub(super) async fn client(origins: &[&str]) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20));
    for value in origins {
        let url = check_url(value, SsrfPolicy::Strict, &[]).await?;
        let host = url.host_str().ok_or(AssistantImError::InvalidInput)?;
        let addresses = resolve_checked_destination(host, 443, SsrfPolicy::Strict, &[]).await?;
        builder = builder.resolve_to_addrs(host, &addresses);
    }
    Ok(builder.build()?)
}

pub(super) fn gateway_url(value: &str, suffix: &str) -> Result<Url> {
    let url = Url::parse(value)?;
    origin(&url, "wss", suffix)?;
    Ok(url)
}

pub(super) async fn socket(value: &str, suffix: &str) -> Result<crate::channel::ws::WsConnection> {
    let mut url = gateway_url(value, suffix)?;
    url.set_scheme("https")
        .map_err(|_| AssistantImError::InvalidInput)?;
    url.set_query(None);
    check_url(url.as_str(), SsrfPolicy::Strict, &[]).await?;
    let addresses = resolve_checked_destination(
        url.host_str().ok_or(AssistantImError::InvalidInput)?,
        443,
        SsrfPolicy::Strict,
        &[],
    )
    .await?;
    Ok(tokio::time::timeout(
        Duration::from_secs(15),
        crate::channel::ws::WsConnection::connect_pinned(value, &addresses),
    )
    .await??)
}
