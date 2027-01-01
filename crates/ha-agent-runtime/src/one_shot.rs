//! Feature-owned unified one-shot LLM adapter.
//!
//! Replaces the four-branch HTTP code that used to live in `side_query.rs` and
//! `context.rs::summarize_direct`. Each provider gets a thin adapter that
//! borrows from the existing `LlmProvider` enum (zero clone), and a single
//! `LlmApiAdapter::one_shot` method covers all three call shapes via
//! [`OneShotMode`]:
//!
//! - [`OneShotMode::Cached`]: reuse the main conversation's
//!   `system_prompt + tool_schemas + history` prefix so prompt-cache hits flow
//!   through. If the snapshot's format mismatches the adapter, falls back to
//!   `Bare`.
//! - [`OneShotMode::Independent`]: fresh request with the given system prompt
//!   and a single user message — including the independent Tier 3 fallback.
//! - [`OneShotMode::SummaryFork`]: a counted native-history checkpoint fork;
//!   preserves the main request's settings and never executes tools.
//! - [`OneShotMode::Bare`]: minimal user-only request, no system, no tools.
//!
//! Tool-loop chat is **not** in scope here. A streaming *sibling*
//! [`LlmApiAdapter::one_shot_stream`] does exist — same body/prefix/SSE
//! machinery as `one_shot`, but it forwards per-token text deltas to a callback
//! (used by the design space's live generation preview). The non-streaming
//! `one_shot` path — and every caller of it (side_query / recap / judge) — is
//! byte-for-byte untouched.

mod summary_reasoning;

use anyhow::Result;
use async_trait::async_trait;
use serde_json::{json, Value};
use summary_reasoning::apply_summary_reasoning;

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use super::config::{app_title_headers, build_api_url, CODEX_API_URL};
use super::errors::parse_error_response;
use super::provider_adapters::anthropic_adapter::parse_anthropic_sse;
use super::provider_adapters::codex_adapter::{
    apply_codex_headers, codex_tool_schemas, codex_user_agent,
};
use super::provider_adapters::openai_chat_adapter::parse_chat_completions_sse;
use super::provider_adapters::openai_responses_adapter::parse_openai_sse;
#[cfg(test)]
use super::types::CacheSafeParams;
use super::types::{AssistantAgent, ChatUsage, LlmProvider, ProviderFormat};
use ha_core::agent::llm_adapter::{
    LlmApiAdapter, OneShotMode, OneShotRequest, OneShotResult, OneShotRuntime,
};

/// Build an error from a non-2xx streaming response by reading its (non-SSE)
/// error body — mirrors [`send_json_request`]'s error path for SSE endpoints
/// where we consume the body stream ourselves.
async fn stream_error(resp: reqwest::Response) -> anyhow::Error {
    let status = resp.status().as_u16();
    let retry_after = resp
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let err_text = resp.text().await.unwrap_or_default();
    crate::failover::ProviderApiError::from_http_response("LLM", status, &err_text)
        .with_retry_after_header(retry_after.as_deref())
        .into()
}

/// The SSE parsers wrap each text increment in the main-loop streaming envelope
/// `{"type":"text_delta","content":"…"}` (via `events::emit_text_delta`) before
/// calling `on_delta`. `one_shot_stream`'s contract is **raw text deltas**, so
/// this unwraps the envelope: forward only `content` for `text_delta` events,
/// dropping `thinking_delta` / `tool_call` envelopes. Keeps the streamed text
/// byte-aligned with the parser's own `collected_text` (which is also text-only).
fn unwrap_text_delta<'a>(
    on_text: &'a (dyn for<'s> Fn(&'s str) + Send + Sync),
) -> impl Fn(&str) + Send + Sync + 'a {
    move |envelope: &str| {
        if let Ok(v) = serde_json::from_str::<Value>(envelope) {
            if v.get("type").and_then(|t| t.as_str()) == Some("text_delta") {
                if let Some(c) = v.get("content").and_then(|c| c.as_str()) {
                    on_text(c);
                }
            }
        }
    }
}

fn as_adapter(provider: &LlmProvider) -> Box<dyn LlmApiAdapter + '_> {
    match provider {
        LlmProvider::Anthropic {
            api_key,
            base_url,
            model,
            workspace_id,
        } => Box::new(AnthropicAdapter {
            key: api_key,
            base_url,
            model,
            workspace_id: workspace_id.as_deref(),
        }),
        LlmProvider::OpenAIChat {
            api_key,
            base_url,
            model,
        } => Box::new(OpenAIChatAdapter {
            key: api_key,
            base_url,
            model,
        }),
        LlmProvider::OpenAIResponses {
            api_key,
            base_url,
            model,
        } => Box::new(OpenAIResponsesAdapter {
            key: api_key,
            base_url,
            model,
        }),
        LlmProvider::Codex {
            access_token,
            account_id,
            model,
        } => Box::new(CodexAdapter {
            token: access_token,
            account_id,
            model,
        }),
    }
}

pub struct Runtime;

#[async_trait]
impl OneShotRuntime for Runtime {
    async fn one_shot(
        &self,
        provider: &LlmProvider,
        client: &reqwest::Client,
        req: OneShotRequest<'_>,
    ) -> Result<OneShotResult> {
        if let OneShotMode::SummaryFork(fork) = req.mode {
            anyhow::ensure!(
                fork.matches_provider(provider),
                "summary prefix provider mismatch"
            );
        }
        let explicit_summary = matches!(req.mode, OneShotMode::Summary { .. });
        as_adapter(provider)
            .one_shot(client, req)
            .await
            .map_err(|error| summary_reasoning::classify_summary_error(explicit_summary, error))
    }

    async fn one_shot_stream(
        &self,
        provider: &LlmProvider,
        client: &reqwest::Client,
        req: OneShotRequest<'_>,
        cancel: &Arc<AtomicBool>,
        on_delta: &(dyn for<'s> Fn(&'s str) + Send + Sync),
    ) -> Result<OneShotResult> {
        anyhow::ensure!(
            !matches!(req.mode, OneShotMode::SummaryFork(_)),
            "Native summary forks require single-response dispatch"
        );
        let explicit_summary = matches!(req.mode, OneShotMode::Summary { .. });
        as_adapter(provider)
            .one_shot_stream(client, req, cancel, on_delta)
            .await
            .map_err(|error| summary_reasoning::classify_summary_error(explicit_summary, error))
    }
}

// ── Anthropic adapter ────────────────────────────────────────────────

pub(super) struct AnthropicAdapter<'a> {
    pub key: &'a str,
    pub base_url: &'a str,
    pub model: &'a str,
    pub workspace_id: Option<&'a str>,
}

#[async_trait]
impl<'a> LlmApiAdapter for AnthropicAdapter<'a> {
    async fn one_shot(
        &self,
        client: &reqwest::Client,
        req: OneShotRequest<'_>,
    ) -> Result<OneShotResult> {
        let mut body = build_anthropic_body(self.model, &req);
        apply_summary_reasoning(
            self.base_url,
            self.model,
            ProviderFormat::Anthropic,
            &req,
            &mut body,
        )?;
        super::provider_adapters::anthropic_adapter::apply_thinking_binding_policy(
            self.base_url,
            self.model,
            &mut body,
        );
        let api_url = build_api_url(self.base_url, "/v1/messages");
        let result = send_json_request(
            client,
            &api_url,
            &body,
            &crate::provider::anthropic_header_pairs(
                self.base_url,
                self.key,
                self.workspace_id,
                true,
            )?,
        )
        .await?;
        super::provider_adapters::anthropic_adapter::report_thinking_transformations(
            result.get("input_transformations"),
            &mut Default::default(),
            &mut String::new(),
            &|_| {},
        );
        Ok(OneShotResult {
            text: summary_text_only(&req, &result, extract_anthropic_text(&result)),
            usage: extract_anthropic_usage(&result),
        })
    }

    async fn one_shot_stream(
        &self,
        client: &reqwest::Client,
        req: OneShotRequest<'_>,
        cancel: &Arc<AtomicBool>,
        on_delta: &(dyn for<'s> Fn(&'s str) + Send + Sync),
    ) -> Result<OneShotResult> {
        let mut body = build_anthropic_body(self.model, &req);
        apply_summary_reasoning(
            self.base_url,
            self.model,
            ProviderFormat::Anthropic,
            &req,
            &mut body,
        )?;
        super::provider_adapters::anthropic_adapter::apply_thinking_binding_policy(
            self.base_url,
            self.model,
            &mut body,
        );
        if let Some(obj) = body.as_object_mut() {
            obj.insert("stream".into(), json!(true));
        }
        let api_url = build_api_url(self.base_url, "/v1/messages");
        let request_start = std::time::Instant::now();
        let resp = client
            .post(&api_url)
            .headers(crate::provider::anthropic_headers(
                self.base_url,
                self.key,
                self.workspace_id,
            )?)
            .header("content-type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("Anthropic stream request failed: {}", e))?;
        if !resp.status().is_success() {
            return Err(stream_error(resp).await);
        }
        let fwd = unwrap_text_delta(on_delta);
        let (text, _tool_calls, _provider_items, _stop, mut usage, _thinking, _ttft) =
            parse_anthropic_sse(resp, request_start, cancel, &fwd).await?;
        usage.last_input_tokens = usage.input_tokens;
        usage.last_cache_creation_input_tokens = usage.cache_creation_input_tokens;
        usage.last_cache_read_input_tokens = usage.cache_read_input_tokens;
        Ok(OneShotResult { text, usage })
    }
}

fn build_anthropic_body(model: &str, req: &OneShotRequest<'_>) -> Value {
    if let Some(body) = summary_fork_body(req, ProviderFormat::Anthropic, model) {
        return body;
    }
    if let Some(system) = req.mode.independent_system() {
        return json!({
            "model": model,
            "max_tokens": req.max_tokens,
            "system": system,
            "messages": [{ "role": "user", "content": one_shot_user_content(req) }],
        });
    }

    if let Some(params) = req.mode.cached_for(ProviderFormat::Anthropic) {
        // Tools must be included even though side queries don't execute them:
        // Anthropic's prompt cache requires byte-identical prefix with the main
        // chat request, and the main request always carries tools.
        let system_with_cache = json!([{
            "type": "text",
            "text": &params.system_prompt,
            "cache_control": { "type": "ephemeral" }
        }]);
        let mut tools_with_cache = params.tool_schemas.clone();
        if let Some(last_tool) = tools_with_cache.last_mut() {
            last_tool["cache_control"] = json!({ "type": "ephemeral" });
        }

        let mut messages =
            crate::context_compact::prepare_messages_for_api(&params.conversation_history);
        AssistantAgent::push_user_message(&mut messages, one_shot_user_content(req));

        return json!({
            "model": model,
            "max_tokens": req.max_tokens,
            "system": system_with_cache,
            "tools": tools_with_cache,
            "messages": messages,
        });
    }

    json!({
        "model": model,
        "max_tokens": req.max_tokens,
            "messages": [{ "role": "user", "content": one_shot_user_content(req) }],
    })
}

// ── OpenAI Chat Completions adapter ──────────────────────────────────

pub(super) struct OpenAIChatAdapter<'a> {
    pub key: &'a str,
    pub base_url: &'a str,
    pub model: &'a str,
}

#[async_trait]
impl<'a> LlmApiAdapter for OpenAIChatAdapter<'a> {
    async fn one_shot(
        &self,
        client: &reqwest::Client,
        req: OneShotRequest<'_>,
    ) -> Result<OneShotResult> {
        let mut body = build_openai_chat_body(self.model, &req);
        apply_astra_chat_contract(self.base_url, self.model, &mut body)?;
        apply_summary_reasoning(
            self.base_url,
            self.model,
            ProviderFormat::OpenAIChat,
            &req,
            &mut body,
        )?;
        let api_url = build_api_url(self.base_url, "/v1/chat/completions");
        let bearer = format!("Bearer {}", self.key);
        let title = app_title_headers(&api_url);
        let mut headers = vec![("Authorization", bearer.as_str())];
        for (name, value) in &title {
            headers.push((name.as_str(), value.to_str()?));
        }
        let result = send_json_request(client, &api_url, &body, &headers).await?;
        Ok(OneShotResult {
            text: summary_text_only(&req, &result, extract_chat_text(&result)),
            usage: extract_openai_usage(&result),
        })
    }

    async fn one_shot_stream(
        &self,
        client: &reqwest::Client,
        req: OneShotRequest<'_>,
        cancel: &Arc<AtomicBool>,
        on_delta: &(dyn for<'s> Fn(&'s str) + Send + Sync),
    ) -> Result<OneShotResult> {
        let mut body = build_openai_chat_body(self.model, &req);
        apply_astra_chat_contract(self.base_url, self.model, &mut body)?;
        apply_summary_reasoning(
            self.base_url,
            self.model,
            ProviderFormat::OpenAIChat,
            &req,
            &mut body,
        )?;
        if let Some(obj) = body.as_object_mut() {
            obj.insert("stream".into(), json!(true));
            // Chat Completions only reports usage in the stream when asked.
            obj.insert("stream_options".into(), json!({ "include_usage": true }));
        }
        let api_url = build_api_url(self.base_url, "/v1/chat/completions");
        let bearer = format!("Bearer {}", self.key);
        let request_start = std::time::Instant::now();
        let resp = client
            .post(&api_url)
            .headers(app_title_headers(&api_url))
            .header("content-type", "application/json")
            .header("Authorization", &bearer)
            .json(&body)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("OpenAI chat stream request failed: {}", e))?;
        if !resp.status().is_success() {
            return Err(stream_error(resp).await);
        }
        let fwd = unwrap_text_delta(on_delta);
        let (text, _tool_calls, mut usage, _thinking, _ttft) =
            parse_chat_completions_sse(resp, request_start, false, cancel, &fwd).await?;
        usage.last_input_tokens = usage.input_tokens;
        usage.last_cache_read_input_tokens = usage.cache_read_input_tokens;
        Ok(OneShotResult { text, usage })
    }
}

fn build_openai_chat_body(model: &str, req: &OneShotRequest<'_>) -> Value {
    if let Some(body) = summary_fork_body(req, ProviderFormat::OpenAIChat, model) {
        return body;
    }
    if let Some(system) = req.mode.independent_system() {
        return json!({
            "model": model,
            "max_tokens": req.max_tokens,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": one_shot_user_content(req) },
            ],
        });
    }

    if let Some(params) = req.mode.cached_for(ProviderFormat::OpenAIChat) {
        let mut api_messages = vec![json!({ "role": "system", "content": &params.system_prompt })];
        api_messages.extend(crate::context_compact::prepare_messages_for_api(
            &params.conversation_history,
        ));
        api_messages.push(json!({ "role": "user", "content": one_shot_user_content(req) }));

        let tools_array: Vec<Value> = params
            .tool_schemas
            .iter()
            .map(|t| json!({ "type": "function", "function": t }))
            .collect();

        return json!({
            "model": model,
            "max_tokens": req.max_tokens,
            "messages": api_messages,
            "tools": tools_array,
        });
    }

    json!({
        "model": model,
        "max_tokens": req.max_tokens,
        "messages": [{ "role": "user", "content": one_shot_user_content(req) }],
    })
}

// ── OpenAI Responses adapter ─────────────────────────────────────────

fn apply_astra_chat_contract(base_url: &str, model: &str, body: &mut Value) -> Result<()> {
    if !crate::agent::config::is_direct_openai_astra(base_url, model) {
        return Ok(());
    }
    if body
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| !tools.is_empty())
    {
        return Err(crate::failover::ProviderRequestContractError(
            "GPT-6 Astra tool calling requires the OpenAI Responses API; change this provider's API type in settings.".to_string(),
        ).into());
    }
    body.as_object_mut()
        .expect("chat body is an object")
        .remove("tools");
    body["reasoning_effort"] = json!("low");
    Ok(())
}

pub(super) struct OpenAIResponsesAdapter<'a> {
    pub key: &'a str,
    pub base_url: &'a str,
    pub model: &'a str,
}

#[async_trait]
impl<'a> LlmApiAdapter for OpenAIResponsesAdapter<'a> {
    async fn one_shot(
        &self,
        client: &reqwest::Client,
        req: OneShotRequest<'_>,
    ) -> Result<OneShotResult> {
        let mut body = build_responses_body(self.model, &req, ProviderFormat::OpenAIResponses);
        apply_summary_reasoning(
            self.base_url,
            self.model,
            ProviderFormat::OpenAIResponses,
            &req,
            &mut body,
        )?;
        let api_url = build_api_url(self.base_url, "/v1/responses");
        let bearer = format!("Bearer {}", self.key);
        let result =
            send_json_request(client, &api_url, &body, &[("Authorization", &bearer)]).await?;
        Ok(OneShotResult {
            text: summary_text_only(&req, &result, extract_responses_text(&result)),
            usage: extract_openai_usage(&result),
        })
    }

    async fn one_shot_stream(
        &self,
        client: &reqwest::Client,
        req: OneShotRequest<'_>,
        cancel: &Arc<AtomicBool>,
        on_delta: &(dyn for<'s> Fn(&'s str) + Send + Sync),
    ) -> Result<OneShotResult> {
        let mut body = build_responses_body(self.model, &req, ProviderFormat::OpenAIResponses);
        apply_summary_reasoning(
            self.base_url,
            self.model,
            ProviderFormat::OpenAIResponses,
            &req,
            &mut body,
        )?;
        if let Some(obj) = body.as_object_mut() {
            obj.insert("stream".into(), json!(true));
        }
        let api_url = build_api_url(self.base_url, "/v1/responses");
        let bearer = format!("Bearer {}", self.key);
        let request_start = std::time::Instant::now();
        let resp = client
            .post(&api_url)
            .header("content-type", "application/json")
            .header("Authorization", &bearer)
            .json(&body)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("OpenAI responses stream request failed: {}", e))?;
        if !resp.status().is_success() {
            return Err(stream_error(resp).await);
        }
        let fwd = unwrap_text_delta(on_delta);
        let (text, _tool_calls, _provider_items, mut usage, _thinking, _ttft) =
            parse_openai_sse(resp, request_start, cancel.as_ref(), &fwd).await?;
        usage.last_input_tokens = usage.input_tokens;
        usage.last_cache_read_input_tokens = usage.cache_read_input_tokens;
        Ok(OneShotResult { text, usage })
    }
}

// ── Codex adapter (OpenAI Responses protocol + OAuth headers) ────────

pub(super) struct CodexAdapter<'a> {
    pub token: &'a str,
    pub account_id: &'a str,
    pub model: &'a str,
}

#[async_trait]
impl<'a> LlmApiAdapter for CodexAdapter<'a> {
    async fn one_shot(
        &self,
        client: &reqwest::Client,
        req: OneShotRequest<'_>,
    ) -> Result<OneShotResult> {
        // Codex already streams internally (its backend rejects `stream:false`);
        // the non-streaming path just discards deltas via a noop, exactly as
        // before this method was factored into `codex_call`.
        let cancel = AtomicBool::new(false);
        self.codex_call(client, req, &cancel, &|_: &str| {}).await
    }

    async fn one_shot_stream(
        &self,
        client: &reqwest::Client,
        req: OneShotRequest<'_>,
        cancel: &Arc<AtomicBool>,
        on_delta: &(dyn for<'s> Fn(&'s str) + Send + Sync),
    ) -> Result<OneShotResult> {
        // Unwrap the text_delta envelope here (not in codex_call) so the
        // non-streaming `one_shot` noop path stays envelope-parse-free.
        let fwd = unwrap_text_delta(on_delta);
        self.codex_call(client, req, cancel.as_ref(), &fwd).await
    }
}

impl<'a> CodexAdapter<'a> {
    async fn codex_call(
        &self,
        client: &reqwest::Client,
        req: OneShotRequest<'_>,
        cancel: &AtomicBool,
        on_delta: &(dyn for<'s> Fn(&'s str) + Send + Sync),
    ) -> Result<OneShotResult> {
        let mut body = build_responses_body(self.model, &req, ProviderFormat::Codex);
        apply_summary_reasoning(
            CODEX_API_URL,
            self.model,
            ProviderFormat::Codex,
            &req,
            &mut body,
        )?;
        let body_size = serde_json::to_string(&body).map(|s| s.len()).unwrap_or(0);
        let input_count = body
            .get("input")
            .and_then(|v| v.as_array())
            .map(|arr| arr.len())
            .unwrap_or(0);
        let tool_count = body
            .get("tools")
            .and_then(|v| v.as_array())
            .map(|arr| arr.len())
            .unwrap_or(0);
        let instructions_present = body
            .get("instructions")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        let request_start = std::time::Instant::now();
        let resp = match apply_codex_headers(
            client.post(CODEX_API_URL),
            self.token,
            self.account_id,
            codex_user_agent(),
        )
        .json(&body)
        .send()
        .await
        {
            Ok(resp) => resp,
            Err(e) => {
                app_warn!(
                    "agent",
                    "codex_one_shot",
                    "Codex one-shot network error: model={} has_token={} has_account_id={} instructions_present={} input_count={} tool_count={} body={}B err={}",
                    self.model,
                    !self.token.is_empty(),
                    !self.account_id.is_empty(),
                    instructions_present,
                    input_count,
                    tool_count,
                    body_size,
                    e
                );
                return Err(anyhow::anyhow!("Codex one-shot request failed: {}", e));
            }
        };

        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let err_text = resp.text().await.unwrap_or_default();
            let friendly = parse_error_response(status, &err_text);
            let error_fingerprint = crate::cache_routing::audit_fingerprint(
                "codex-one-shot-error",
                err_text.as_bytes(),
            );
            if let Some(logger) = crate::get_logger() {
                logger.log(
                    "error",
                    "agent",
                    "agent::codex_one_shot::error",
                    &format!(
                        "Codex one-shot API error ({}): model={} has_token={} has_account_id={} instructions_present={} input_count={} tool_count={} body={}B",
                        status,
                        self.model,
                        !self.token.is_empty(),
                        !self.account_id.is_empty(),
                        instructions_present,
                        input_count,
                        tool_count,
                        body_size
                    ),
                    Some(
                        json!({
                            "status": status,
                            "model": self.model,
                            "has_token": !self.token.is_empty(),
                            "has_account_id": !self.account_id.is_empty(),
                            "instructions_present": instructions_present,
                            "input_count": input_count,
                            "tool_count": tool_count,
                            "body_size_bytes": body_size,
                            "error_bytes": err_text.len(),
                            "error_fingerprint": &error_fingerprint[..24],
                        })
                        .to_string(),
                    ),
                    None,
                    None,
                );
            }
            return Err(anyhow::anyhow!("{}", friendly));
        }

        // 合并语义：设计流式要求 cancel / on_delta 真透传（HEAD），SSE 解析随 main 升级为
        // 6 元组（多出 provider_items，一次性调用不消费）。
        let (mut text, tool_calls, _provider_items, mut usage, _thinking, _ttft) =
            match parse_openai_sse(resp, request_start, cancel, on_delta).await {
                Ok(parsed) => parsed,
                Err(e) => {
                    let parse_error = e.to_string();
                    let error_fingerprint = crate::cache_routing::audit_fingerprint(
                        "codex-one-shot-sse",
                        parse_error.as_bytes(),
                    );
                    app_warn!(
                        "agent",
                        "codex_one_shot",
                        "Codex one-shot SSE parse failed: model={} has_token={} has_account_id={} instructions_present={} input_count={} tool_count={} body={}B error_bytes={} error_fingerprint={}",
                        self.model,
                        !self.token.is_empty(),
                        !self.account_id.is_empty(),
                        instructions_present,
                        input_count,
                        tool_count,
                        body_size,
                        parse_error.len(),
                        &error_fingerprint[..24]
                    );
                    return Err(e);
                }
            };
        if matches!(req.mode, OneShotMode::SummaryFork(_)) && !tool_calls.is_empty() {
            // Preserve real usage but reject this candidate at the existing
            // summary validator. No one-shot path executes returned tools.
            text.clear();
        }
        // One-shot is single-round: last == only round.
        usage.last_input_tokens = usage.input_tokens;
        usage.last_cache_creation_input_tokens = usage.cache_creation_input_tokens;
        usage.last_cache_read_input_tokens = usage.cache_read_input_tokens;

        Ok(OneShotResult { text, usage })
    }
}

// ── Shared Responses-protocol body builder ───────────────────────────

/// Build a Responses-protocol body for OpenAI Responses or Codex.
///
/// Codex diverges from OpenAI Responses on two fields only:
/// - `stream: true` (Codex backend rejects `stream: false` with
///   `{"detail":"Stream must be set to true"}`).
/// - no `max_output_tokens` (Codex rejects it as unsupported).
///
/// Side queries deliberately don't forward temperature / awareness suffixes
/// from the main turn — see [`OneShotRequest`]. Reasoning effort is pinned
/// to `low` here (rather than inherited or omitted) because side_query is
/// always a short, low-stakes background task: recall-shortlist selection,
/// title generation, memory extraction, summary. Omitting the field falls
/// back to the account/model default (often `medium`), which on reasoning
/// models routinely blows past the bounded timeouts (active_memory's 3–8s,
/// title 10s) before the first token arrives.
const BARE_RESPONSES_INSTRUCTIONS: &str =
    "You are a helpful assistant. Follow the user's instruction exactly.";

fn build_responses_body(
    model: &str,
    req: &OneShotRequest<'_>,
    expected_format: ProviderFormat,
) -> Value {
    if let Some(body) = summary_fork_body(req, expected_format, model) {
        return body;
    }
    let is_codex = matches!(expected_format, ProviderFormat::Codex);
    let stream = is_codex;

    let mut body = match req.mode {
        OneShotMode::Independent { system } | OneShotMode::Summary { system, .. } => json!({
            "model": model,
            "store": false,
            "stream": stream,
            "instructions": system,
            "input": [{ "role": "user", "content": one_shot_user_content(req) }],
        }),
        _ => {
            if let Some(params) = req.mode.cached_for(expected_format) {
                let mut input =
                    AssistantAgent::normalize_history_for_responses(&params.conversation_history);
                input = crate::context_compact::prepare_messages_for_api(&input);
                AssistantAgent::push_user_message(&mut input, one_shot_user_content(req));
                json!({
                    "model": model,
                    "store": false,
                    "stream": stream,
                    "instructions": &params.system_prompt,
                    "input": input,
                    "tools": if is_codex {
                        codex_tool_schemas(&params.tool_schemas)
                    } else {
                        params.tool_schemas.clone()
                    },
                })
            } else {
                json!({
                    "model": model,
                    "store": false,
                    "stream": stream,
                    "instructions": BARE_RESPONSES_INSTRUCTIONS,
                    "input": [{ "role": "user", "content": one_shot_user_content(req) }],
                })
            }
        }
    };
    let body_obj = body.as_object_mut().expect("json! always produces object");
    if !is_codex {
        body_obj.insert("max_output_tokens".into(), json!(req.max_tokens));
    }
    body_obj.insert("reasoning".into(), json!({ "effort": "low" }));
    body
}

fn one_shot_user_content(req: &OneShotRequest<'_>) -> Value {
    req.user_content
        .clone()
        .unwrap_or_else(|| json!(req.instruction))
}

fn summary_fork_body(
    req: &OneShotRequest<'_>,
    format: ProviderFormat,
    model: &str,
) -> Option<Value> {
    match req.mode {
        OneShotMode::SummaryFork(fork) => fork.body_for(format, model),
        _ => None,
    }
}

fn summary_text_only(req: &OneShotRequest<'_>, response: &Value, text: String) -> String {
    fn has_tool_calls(value: &Value) -> bool {
        match value {
            Value::Array(values) => values.iter().any(has_tool_calls),
            Value::Object(object) => {
                matches!(
                    object.get("type").and_then(Value::as_str),
                    Some("tool_use" | "server_tool_use" | "function_call")
                ) || object
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .is_some_and(|calls| !calls.is_empty())
                    || object.values().any(has_tool_calls)
            }
            _ => false,
        }
    }
    if matches!(req.mode, OneShotMode::SummaryFork(_)) && has_tool_calls(response) {
        String::new()
    } else {
        text
    }
}

// ── Shared HTTP + response-extraction helpers ───────────────────────

/// Send a JSON request and parse the JSON response.
pub(super) async fn send_json_request(
    client: &reqwest::Client,
    url: &str,
    body: &Value,
    headers: &[(&str, &str)],
) -> Result<Value> {
    let mut req = client
        .post(url)
        .header("content-type", "application/json")
        .json(body);

    for (key, value) in headers {
        let mut value = reqwest::header::HeaderValue::from_str(value).map_err(|_| {
            crate::failover::ProviderRequestContractError("Invalid provider request header.".into())
        })?;
        value.set_sensitive(
            key.eq_ignore_ascii_case("authorization")
                || key.eq_ignore_ascii_case("x-api-key")
                || key.eq_ignore_ascii_case("anthropic-workspace-id"),
        );
        req = req.header(*key, value);
    }

    let resp = req
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("LLM request failed: {}", e))?;

    if !resp.status().is_success() {
        return Err(stream_error(resp).await);
    }

    resp.json()
        .await
        .map_err(|e| anyhow::anyhow!("Failed to parse LLM response: {}", e))
}

/// Extract text from Anthropic Messages API response.
pub(super) fn extract_anthropic_text(result: &Value) -> String {
    result
        .get("content")
        .and_then(|c| c.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
        })
        .and_then(|b| b.get("text"))
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string()
}

/// Extract text from OpenAI Chat Completions response.
pub(super) fn extract_chat_text(result: &Value) -> String {
    result
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string()
}

/// Extract text from OpenAI Responses API non-streaming response.
pub(super) fn extract_responses_text(result: &Value) -> String {
    result
        .get("output")
        .and_then(|o| o.as_array())
        .map(|items| {
            items
                .iter()
                .filter(|item| item.get("type").and_then(|t| t.as_str()) == Some("message"))
                .filter_map(|item| item.get("content").and_then(|c| c.as_array()))
                .flat_map(|blocks| blocks.iter())
                .filter(|block| block.get("type").and_then(|t| t.as_str()) == Some("output_text"))
                .filter_map(|block| block.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

/// Extract usage from Anthropic Messages API response.
pub(super) fn extract_anthropic_usage(result: &Value) -> ChatUsage {
    let usage = result.get("usage");
    let input_present = usage
        .and_then(|u| u.get("input_tokens"))
        .and_then(Value::as_u64)
        .is_some();
    let output_present = usage
        .and_then(|u| u.get("output_tokens"))
        .and_then(Value::as_u64)
        .is_some();
    let input_tokens = usage
        .and_then(|u| u.get("input_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cache_creation = usage
        .and_then(|u| u.get("cache_creation_input_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cache_read = usage
        .and_then(|u| u.get("cache_read_input_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let mut parsed = ChatUsage {
        input_tokens,
        output_tokens: usage
            .and_then(|u| u.get("output_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        cache_creation_input_tokens: cache_creation,
        cache_read_input_tokens: cache_read,
        context_input_tokens: input_tokens
            .saturating_add(cache_creation)
            .saturating_add(cache_read),
        fresh_input_tokens: input_tokens.saturating_add(cache_creation),
        last_input_tokens: input_tokens
            .saturating_add(cache_creation)
            .saturating_add(cache_read),
        last_context_input_tokens: input_tokens
            .saturating_add(cache_creation)
            .saturating_add(cache_read),
        last_fresh_input_tokens: input_tokens.saturating_add(cache_creation),
        last_cache_creation_input_tokens: cache_creation,
        last_cache_read_input_tokens: cache_read,
        input_coverage: if input_present {
            crate::token_accounting::UsageCoverage::Complete
        } else {
            crate::token_accounting::UsageCoverage::Missing
        },
        output_coverage: if output_present {
            crate::token_accounting::UsageCoverage::Complete
        } else {
            crate::token_accounting::UsageCoverage::Missing
        },
        rounds_observed: 1,
        token_accounting_observations: Vec::new(),
        cache_receipt: Default::default(),
    };
    parsed.cache_receipt.read = usage
        .and_then(|u| u.get("cache_read_input_tokens"))
        .and_then(Value::as_u64);
    parsed.cache_receipt.write = usage
        .and_then(|u| u.get("cache_creation_input_tokens"))
        .and_then(Value::as_u64);
    parsed.normalize_anthropic_round();
    parsed
}

/// Extract usage from OpenAI Chat/Responses API response.
pub(super) fn extract_openai_usage(result: &Value) -> ChatUsage {
    let usage = result.get("usage");
    let input_present = usage
        .and_then(|u| u.get("input_tokens").or_else(|| u.get("prompt_tokens")))
        .and_then(Value::as_u64)
        .is_some();
    let output_present = usage
        .and_then(|u| {
            u.get("output_tokens")
                .or_else(|| u.get("completion_tokens"))
        })
        .and_then(Value::as_u64)
        .is_some();
    let cached_receipt = usage.and_then(|u| {
        u.get("cache_read_input_tokens")
            .and_then(Value::as_u64)
            .or_else(|| {
                u.pointer("/input_tokens_details/cached_tokens")
                    .and_then(Value::as_u64)
            })
            .or_else(|| {
                u.pointer("/prompt_tokens_details/cached_tokens")
                    .and_then(Value::as_u64)
            })
            .or_else(|| u.get("cached_tokens").and_then(Value::as_u64))
            .or_else(|| u.get("prompt_cache_hit_tokens").and_then(Value::as_u64))
    });
    let write_receipt = usage.and_then(|u| {
        u.get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
            .or_else(|| {
                u.pointer("/input_tokens_details/cache_write_tokens")
                    .and_then(Value::as_u64)
            })
            .or_else(|| {
                u.pointer("/prompt_tokens_details/cache_write_tokens")
                    .and_then(Value::as_u64)
            })
    });
    let cached = cached_receipt.unwrap_or(0);
    let input_tokens = usage
        .and_then(|u| u.get("input_tokens").or_else(|| u.get("prompt_tokens")))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let mut parsed = ChatUsage {
        input_tokens,
        output_tokens: usage
            .and_then(|u| {
                u.get("output_tokens")
                    .or_else(|| u.get("completion_tokens"))
            })
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        cache_creation_input_tokens: write_receipt.unwrap_or(0),
        cache_read_input_tokens: cached,
        context_input_tokens: input_tokens,
        fresh_input_tokens: input_tokens.saturating_sub(cached),
        // One-shot calls are single-round: last == only == total.
        last_input_tokens: input_tokens,
        last_context_input_tokens: input_tokens,
        last_fresh_input_tokens: input_tokens.saturating_sub(cached),
        last_cache_creation_input_tokens: write_receipt.unwrap_or(0),
        last_cache_read_input_tokens: cached,
        input_coverage: if input_present {
            crate::token_accounting::UsageCoverage::Complete
        } else {
            crate::token_accounting::UsageCoverage::Missing
        },
        output_coverage: if output_present {
            crate::token_accounting::UsageCoverage::Complete
        } else {
            crate::token_accounting::UsageCoverage::Missing
        },
        rounds_observed: 1,
        token_accounting_observations: Vec::new(),
        cache_receipt: Default::default(),
    };
    parsed.cache_receipt.read = cached_receipt;
    parsed.cache_receipt.write = write_receipt;
    parsed.normalize_openai_round();
    parsed
}

// ── Tests ────────────────────────────────────────────────────────────
//
// The body builders are pure functions, so we can verify their output
// shape without any HTTP. These protect rendered prompt prefixes and native
// cache annotations; JSON object key ordering alone is not a cache identity.

#[cfg(test)]
mod tests {
    #[test]
    fn cache_usage_receipts_distinguish_omission_zero_and_responses_details() {
        let deepseek = super::extract_openai_usage(&serde_json::json!({"usage": {
            "prompt_tokens": 100, "completion_tokens": 10,
            "prompt_cache_hit_tokens": 80, "prompt_cache_miss_tokens": 20
        }}));
        assert_eq!(deepseek.cache_read_input_tokens, 80);
        assert_eq!(deepseek.cache_receipt.read, Some(80));
        assert_eq!(deepseek.cache_receipt.context, Some(100));
        assert_eq!(deepseek.cache_receipt.fresh, Some(20));
        assert_eq!(deepseek.cache_receipt.write, None);
        let absent = super::extract_openai_usage(
            &serde_json::json!({"usage": {"input_tokens": 100, "output_tokens": 10}}),
        );
        assert_eq!(absent.cache_receipt.read, None);
        assert_eq!(absent.cache_receipt.write, None);
        assert_eq!(absent.cache_receipt.context, Some(100));
        assert_eq!(absent.cache_receipt.fresh, None);
        let zero = super::extract_openai_usage(
            &serde_json::json!({"usage": {"input_tokens": 100, "output_tokens": 10, "input_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 0}}}),
        );
        assert_eq!(zero.cache_receipt.read, Some(0));
        assert_eq!(zero.cache_receipt.write, Some(0));
        assert_eq!(zero.cache_receipt.fresh, Some(100));
        let responses = super::extract_openai_usage(
            &serde_json::json!({"usage": {"input_tokens": 100, "output_tokens": 10, "input_tokens_details": {"cached_tokens": 80, "cache_write_tokens": 5}}}),
        );
        assert_eq!(responses.cache_read_input_tokens, 80);
        assert_eq!(responses.cache_receipt.write, Some(5));
        assert_eq!(responses.cache_receipt.context, Some(100));
        let anthropic = super::extract_anthropic_usage(
            &serde_json::json!({"usage": {"input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 80, "cache_creation_input_tokens": 10}}),
        );
        assert_eq!(anthropic.cache_receipt.context, Some(100));
        assert_eq!(anthropic.cache_receipt.fresh, Some(20));
        let missing = super::extract_anthropic_usage(
            &serde_json::json!({"usage": {"input_tokens": 10, "output_tokens": 5}}),
        );
        assert_eq!(missing.cache_receipt.read, None);
        assert_eq!(missing.cache_receipt.context, None);
    }

    #[test]
    fn astra_background_chat_contract_refuses_cached_tools_and_preserves_relays() {
        let tools = serde_json::json!({"model":"gpt-6-astra","tools":[{"type":"function","function":{"name":"read"}}]});
        let mut direct = tools.clone();
        assert!(super::apply_astra_chat_contract(
            "https://api.openai.com",
            "gpt-6-astra",
            &mut direct
        )
        .is_err());
        let mut relay = tools.clone();
        super::apply_astra_chat_contract("https://relay.example", "gpt-6-astra", &mut relay)
            .unwrap();
        assert_eq!(relay, tools);
        let mut text = serde_json::json!({"model":"gpt-6-astra","tools":[]});
        super::apply_astra_chat_contract("https://api.openai.com", "gpt-6-astra", &mut text)
            .unwrap();
        assert!(text.get("tools").is_none());
        assert_eq!(text["reasoning_effort"], "low");
    }
    use super::*;

    /// The app title belongs to Chat requests. Conversation and one-shot calls
    /// send real requests to the HTTPS host, which resolves to a loopback TLS
    /// server here.
    #[tokio::test]
    async fn only_chat_requests_to_trustedrouter_carry_the_app_title() {
        use crate::provider_adapters::{
            anthropic_adapter::AnthropicStreamingAdapter,
            openai_chat_adapter::OpenAIChatStreamingAdapter,
            openai_responses_adapter::OpenAIResponsesStreamingAdapter, test_support::round_request,
        };
        use crate::streaming_adapter::StreamingChatAdapter;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_rustls::rustls;
        const HOST: &str = "api.trustedrouter.com";
        const REFUSED: &[u8] =
            b"HTTP/1.1 400 Bad Request\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";

        let signed = rcgen::generate_simple_self_signed([HOST.to_string()]).unwrap();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![signed.cert.der().clone()],
            signed.key_pair.serialize_der().try_into().unwrap(),
        )
        .unwrap();
        let tls = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = reqwest::Client::builder()
            .no_proxy()
            .resolve(HOST, listener.local_addr().unwrap())
            .danger_accept_invalid_certs(true)
            .build()
            .unwrap();

        // Read one whole request, refuse it and return its lowercase head.
        let receive = || async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = tls.accept(socket).await.unwrap();
            let mut bytes = Vec::new();
            loop {
                let mut chunk = [0; 2048];
                let n = socket.read(&mut chunk).await.unwrap();
                assert!(n > 0 && bytes.len() + n <= 65536);
                bytes.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let length: usize = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .and_then(|value| value.trim().parse().ok())
                    .unwrap();
                if body.len() >= length {
                    socket.write_all(REFUSED).await.unwrap();
                    socket.shutdown().await.unwrap();
                    return head.to_string();
                }
            }
        };

        let base_url = format!("https://{HOST}/v1");
        let (api_key, base_url, model) = ("synthetic-key", base_url.as_str(), "synthetic-model");
        let style = crate::provider::ThinkingStyle::Openai;
        let cases: [(LlmProvider, Box<dyn StreamingChatAdapter>, &str, bool); 3] = [
            (
                LlmProvider::OpenAIChat {
                    api_key: api_key.into(),
                    base_url: base_url.into(),
                    model: model.into(),
                },
                Box::new(OpenAIChatStreamingAdapter {
                    api_key,
                    base_url,
                    model,
                    thinking_style: &style,
                    provider_config: None,
                    vision_runtime_disabled: Arc::new(AtomicBool::new(false)),
                    vision_notice_emitted: Arc::new(AtomicBool::new(false)),
                    prepared_history_had_images: AtomicBool::new(false),
                }),
                "/v1/chat/completions",
                true,
            ),
            (
                LlmProvider::OpenAIResponses {
                    api_key: api_key.into(),
                    base_url: base_url.into(),
                    model: model.into(),
                },
                Box::new(OpenAIResponsesStreamingAdapter {
                    api_key,
                    base_url,
                    model,
                    reasoning: None,
                }),
                "/v1/responses",
                false,
            ),
            (
                LlmProvider::Anthropic {
                    api_key: api_key.into(),
                    base_url: base_url.into(),
                    model: model.into(),
                    workspace_id: None,
                },
                Box::new(AnthropicStreamingAdapter {
                    api_key,
                    base_url,
                    model,
                    workspace_id: None,
                }),
                "/v1/messages",
                false,
            ),
        ];
        let history = [json!({"role": "user", "content": "hello"})];
        let cancel = Arc::new(AtomicBool::new(false));
        for (provider, adapter, path, titled) in &cases {
            for call in ["conversation", "one-shot", "streamed one-shot"] {
                let send = async {
                    let req = OneShotRequest {
                        instruction: "hello",
                        max_tokens: 64,
                        mode: OneShotMode::Bare,
                        user_content: None,
                    };
                    match call {
                        "conversation" => adapter
                            .chat_round(&client, round_request(&history), &cancel, &|_| {})
                            .await
                            .is_err(),
                        "one-shot" => Runtime.one_shot(provider, &client, req).await.is_err(),
                        _ => Runtime
                            .one_shot_stream(provider, &client, req, &cancel, &|_| {})
                            .await
                            .is_err(),
                    }
                };
                let (refused, head) =
                    tokio::time::timeout(std::time::Duration::from_secs(5), async {
                        tokio::join!(send, receive())
                    })
                    .await
                    .unwrap();
                assert!(refused);
                assert!(head.starts_with(&format!("post {path} ")), "{head}");
                assert_eq!(
                    head.contains("\r\nx-title: hope agent"),
                    *titled,
                    "{path}, {call}"
                );
            }
        }
    }

    fn native_summary_fork(
        format: ProviderFormat,
    ) -> (
        LlmProvider,
        ha_core::agent::summary_fork::SummaryForkRequest,
        Value,
    ) {
        use crate::agent::streaming_adapter::{RoundRequest, StreamingChatAdapter};
        use crate::provider_adapters::{
            anthropic_adapter::AnthropicStreamingAdapter, codex_adapter::CodexStreamingAdapter,
            openai_chat_adapter::OpenAIChatStreamingAdapter,
            openai_responses_adapter::OpenAIResponsesStreamingAdapter,
        };
        let source = vec![
            json!({"role":"user","content":"original request"}),
            json!({"role":"assistant","content":"completed work"}),
            json!({"role":"user","content":"protected recent request"}),
        ];
        let tools = match format {
            ProviderFormat::Anthropic => vec![
                json!({"name":"read","description":"read a file","input_schema":{"type":"object"}}),
            ],
            ProviderFormat::OpenAIChat => vec![
                json!({"name":"read","description":"read a file","parameters":{"type":"object"}}),
            ],
            _ => vec![
                json!({"type":"function","name":"read","description":"read a file","parameters":{"type":"object"}}),
            ],
        };
        let req = RoundRequest {
            session_id: None,
            system_prompt: "stable system",
            run_instruction_suffix: Some("trusted run frame"),
            run_data_suffix: None,
            awareness_suffix: Some("untrusted changing observation"),
            active_memory_suffix: None,
            legacy_memory_suffix: None,
            coding_profile_suffix: None,
            procedure_memory_suffix: None,
            related_notes_suffix: None,
            attached_knowledge_suffix: None,
            capability_catalog_suffix: None,
            user_profile_suffix: None,
            environment_context_suffix: None,
            lsp_diagnostics_suffix: None,
            task_reminder_suffix: None,
            tool_schemas: &tools,
            deferred_tool_schemas: &[],
            eager_tool_count: 1,
            deferred_tool_count: 0,
            activated_tool_count: 0,
            prompt_cache_key: Some("same-route"),
            history_for_api: &source,
            vision_bridge_available: false,
            reasoning_effort: Some("medium"),
            reasoning_disabled: false,
            temperature: Some(0.2),
            max_tokens: 8192,
            is_final_round: false,
            round: 0,
        };
        let reasoning = Some(crate::agent::api_types::ReasoningConfig {
            effort: "medium".into(),
            summary: Some("auto".into()),
        });
        let provider = match format {
            ProviderFormat::Anthropic => LlmProvider::Anthropic {
                api_key: "synthetic".into(),
                base_url: "https://synthetic.example".into(),
                model: "test-model".into(),
                workspace_id: None,
            },
            ProviderFormat::OpenAIChat => LlmProvider::OpenAIChat {
                api_key: "synthetic".into(),
                base_url: "https://synthetic.example".into(),
                model: "test-model".into(),
            },
            ProviderFormat::OpenAIResponses => LlmProvider::OpenAIResponses {
                api_key: "synthetic".into(),
                base_url: "https://synthetic.example".into(),
                model: "test-model".into(),
            },
            ProviderFormat::Codex => LlmProvider::Codex {
                access_token: "synthetic".into(),
                account_id: "synthetic-account".into(),
                model: "test-model".into(),
            },
        };
        let thinking_style = crate::provider::ThinkingStyle::Openai;
        let adapter: Box<dyn StreamingChatAdapter> = match format {
            ProviderFormat::Anthropic => Box::new(AnthropicStreamingAdapter {
                api_key: "synthetic",
                base_url: "https://synthetic.example",
                model: "test-model",
                workspace_id: None,
            }),
            ProviderFormat::OpenAIChat => Box::new(OpenAIChatStreamingAdapter {
                api_key: "synthetic",
                base_url: "https://synthetic.example",
                model: "test-model",
                thinking_style: &thinking_style,
                provider_config: None,
                vision_runtime_disabled: Arc::new(AtomicBool::new(false)),
                vision_notice_emitted: Arc::new(AtomicBool::new(false)),
                prepared_history_had_images: AtomicBool::new(false),
            }),
            ProviderFormat::OpenAIResponses => Box::new(OpenAIResponsesStreamingAdapter {
                api_key: "synthetic",
                base_url: "https://synthetic.example",
                model: "test-model",
                reasoning,
            }),
            ProviderFormat::Codex => Box::new(CodexStreamingAdapter {
                access_token: "synthetic",
                account_id: "synthetic-account",
                model: "test-model",
                reasoning,
            }),
        };
        let prepared = adapter.prepare_round_request(&req).unwrap();
        let original: Value = serde_json::from_slice(&prepared.body()).unwrap();
        let template = ha_core::agent::summary_fork::SummaryForkTemplate::from_prepared(
            &provider, &prepared, &source,
        )
        .unwrap_or_else(|| panic!("native summary template rejected for {format:?}"));
        let fork = template
            .build(&source[..2], "checkpoint only", 8192, 100_000)
            .unwrap();
        (provider, fork, original)
    }

    #[test]
    fn summary_fork_roundtrips_real_main_request_builders_without_resetting_prefix_settings() {
        for format in [
            ProviderFormat::Anthropic,
            ProviderFormat::OpenAIChat,
            ProviderFormat::OpenAIResponses,
            ProviderFormat::Codex,
        ] {
            let (_provider, fork, original) = native_summary_fork(format);
            let req = OneShotRequest {
                instruction: "must not serialize a second history",
                max_tokens: 8192,
                mode: OneShotMode::SummaryFork(&fork),
                user_content: None,
            };
            let body = match format {
                ProviderFormat::Anthropic => build_anthropic_body("test-model", &req),
                ProviderFormat::OpenAIChat => build_openai_chat_body("test-model", &req),
                _ => build_responses_body("test-model", &req, format),
            };
            for field in [
                "system",
                "instructions",
                "tools",
                "thinking",
                "output_config",
                "reasoning",
                "reasoning_effort",
                "temperature",
                "prompt_cache_key",
            ] {
                assert_eq!(
                    body.get(field),
                    original.get(field),
                    "changed {field} for {format:?}"
                );
            }
            assert_eq!(body.to_string().matches("original request").count(), 1);
            assert_eq!(body.to_string().matches("checkpoint only").count(), 1);
            assert!(!body.to_string().contains("protected recent request"));
            assert!(!body.to_string().contains("second history"));
            assert!(!body.to_string().contains("changing observation"));
            assert_eq!(body["stream"], format == ProviderFormat::Codex);
            if format != ProviderFormat::Codex {
                assert!(body.get("stream_options").is_none());
            }
        }
    }

    #[test]
    fn summary_fork_tool_responses_cannot_be_installed_as_summaries() {
        let (_, fork, _) = native_summary_fork(ProviderFormat::Anthropic);
        let req = OneShotRequest {
            instruction: "checkpoint",
            max_tokens: 8192,
            mode: OneShotMode::SummaryFork(&fork),
            user_content: None,
        };
        for response in [
            json!({"content":[{"type":"text","text":"summary"},{"type":"tool_use","id":"call","name":"write","input":{"path":"must-not-run"}}]}),
            json!({"choices":[{"message":{"content":"summary","tool_calls":[{"id":"call","function":{"name":"write"}}]}}]}),
            json!({"output":[{"type":"function_call","name":"write","arguments":"{}"}]}),
        ] {
            assert!(summary_text_only(&req, &response, "summary".into()).is_empty());
        }
        assert_eq!(
            summary_text_only(
                &req,
                &json!({"content":[{"type":"text","text":"summary"}]}),
                "summary".into()
            ),
            "summary"
        );
    }

    #[test]
    fn summary_fork_reuses_explicit_responses_history_boundary_without_caching_directive() {
        use crate::provider_adapters::openai_responses_adapter::OpenAIResponsesStreamingAdapter;
        use crate::streaming_adapter::StreamingChatAdapter;
        let source = vec![
            json!({"role":"user","content":"original request"}),
            json!({"role":"assistant","content":"old answer"}),
            json!({"role":"user","content":"protected current request"}),
        ];
        let mut req = crate::provider_adapters::test_support::round_request(&source);
        req.awareness_suffix = Some("volatile data");
        let provider = LlmProvider::OpenAIResponses {
            api_key: "synthetic".into(),
            base_url: "https://api.openai.com".into(),
            model: "gpt-5.6".into(),
        };
        let adapter = OpenAIResponsesStreamingAdapter {
            api_key: "synthetic",
            base_url: "https://api.openai.com",
            model: "gpt-5.6",
            reasoning: None,
        };
        let prepared = adapter.prepare_round_request(&req).unwrap();
        let main: Value = serde_json::from_slice(&prepared.body()).unwrap();
        let template = ha_core::agent::summary_fork::SummaryForkTemplate::from_prepared(
            &provider, &prepared, &source,
        )
        .unwrap();
        let fork = template
            .build(&source[..2], "checkpoint only", 4096, 200_000)
            .unwrap();
        let body = build_responses_body(
            "gpt-5.6",
            &OneShotRequest {
                instruction: "unused",
                max_tokens: 4096,
                mode: OneShotMode::SummaryFork(&fork),
                user_content: None,
            },
            ProviderFormat::OpenAIResponses,
        );
        assert_eq!(body["prompt_cache_options"], main["prompt_cache_options"]);
        assert_eq!(body["input"][1], main["input"][1]);
        assert_eq!(
            body["input"][1]["content"][0]["prompt_cache_breakpoint"]["mode"],
            "explicit"
        );
        assert_eq!(
            body["input"].as_array().unwrap().last().unwrap()["content"],
            "checkpoint only"
        );
        assert!(!body.to_string().contains("volatile data"));
        assert!(!body.to_string().contains("protected current request"));
    }

    #[tokio::test]
    async fn summary_fork_provider_mismatch_is_rejected_before_network_io() {
        let (_, fork, _) = native_summary_fork(ProviderFormat::Anthropic);
        let provider = LlmProvider::Anthropic {
            api_key: "different-account".into(),
            base_url: "https://synthetic.example".into(),
            model: "test-model".into(),
            workspace_id: None,
        };
        let error = Runtime
            .one_shot(
                &provider,
                &reqwest::Client::new(),
                OneShotRequest {
                    instruction: "checkpoint",
                    max_tokens: 8192,
                    mode: OneShotMode::SummaryFork(&fork),
                    user_content: None,
                },
            )
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("prefix provider mismatch"));
    }

    #[tokio::test]
    async fn summary_fork_cannot_enter_the_general_streaming_path() {
        let (provider, fork, _) = native_summary_fork(ProviderFormat::Anthropic);
        let error = Runtime
            .one_shot_stream(
                &provider,
                &reqwest::Client::new(),
                OneShotRequest {
                    instruction: "checkpoint",
                    max_tokens: 8192,
                    mode: OneShotMode::SummaryFork(&fork),
                    user_content: None,
                },
                &Arc::new(AtomicBool::new(false)),
                &|_| {},
            )
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("single-response dispatch"));
    }

    fn cached_anthropic() -> CacheSafeParams {
        CacheSafeParams {
            system_prompt: "SYS".to_string(),
            tool_schemas: vec![
                json!({"name": "tool_a", "input_schema": {}}),
                json!({"name": "tool_b", "input_schema": {}}),
            ],
            conversation_history: vec![
                json!({"role": "user", "content": "hello"}),
                json!({"role": "assistant", "content": "hi"}),
            ],
            provider_format: ProviderFormat::Anthropic,
        }
    }

    fn cached_openai_chat() -> CacheSafeParams {
        CacheSafeParams {
            provider_format: ProviderFormat::OpenAIChat,
            ..cached_anthropic()
        }
    }

    fn cached_responses() -> CacheSafeParams {
        CacheSafeParams {
            provider_format: ProviderFormat::OpenAIResponses,
            ..cached_anthropic()
        }
    }

    fn cached_codex() -> CacheSafeParams {
        CacheSafeParams {
            provider_format: ProviderFormat::Codex,
            ..cached_anthropic()
        }
    }

    // ── Anthropic ────────────────────────────────────────────────────

    #[test]
    fn side_snapshot_metadata_never_reaches_one_shot_bodies() {
        for mut params in [
            cached_anthropic(),
            cached_openai_chat(),
            cached_responses(),
            cached_codex(),
        ] {
            crate::context_compact::mark_side_snapshot(&mut params.conversation_history[0]);
            let req = OneShotRequest {
                instruction: "query",
                max_tokens: 100,
                mode: OneShotMode::Cached(&params),
                user_content: None,
            };
            let body = match params.provider_format {
                ProviderFormat::Anthropic => build_anthropic_body("test", &req),
                ProviderFormat::OpenAIChat => build_openai_chat_body("test", &req),
                format => build_responses_body("test", &req, format),
            };
            assert!(!body.to_string().contains("_ha_side_snapshot"));
            assert!(crate::context_compact::is_side_snapshot(
                &params.conversation_history[0]
            ));
        }
    }

    #[test]
    fn anthropic_cache_friendly_body_shape() {
        let params = cached_anthropic();
        let req = OneShotRequest {
            instruction: "do X",
            max_tokens: 100,
            mode: OneShotMode::Cached(&params),
            user_content: None,
        };
        let body = build_anthropic_body("claude-test", &req);
        assert_eq!(
            body,
            json!({
                "model": "claude-test",
                "max_tokens": 100,
                "system": [{
                    "type": "text",
                    "text": "SYS",
                    "cache_control": { "type": "ephemeral" }
                }],
                "tools": [
                    {"name": "tool_a", "input_schema": {}},
                    {"name": "tool_b", "input_schema": {}, "cache_control": {"type": "ephemeral"}},
                ],
                "messages": [
                    {"role": "user", "content": "hello"},
                    {"role": "assistant", "content": "hi"},
                    {"role": "user", "content": "do X"},
                ],
            })
        );
    }

    #[test]
    fn anthropic_system_override_body_matches_summarize_direct() {
        let req = OneShotRequest {
            instruction: "PROMPT",
            max_tokens: 4096,
            mode: OneShotMode::Independent {
                system: "SUMMARIZER",
            },
            user_content: None,
        };
        let body = build_anthropic_body("claude-test", &req);
        assert_eq!(
            body,
            json!({
                "model": "claude-test",
                "max_tokens": 4096,
                "system": "SUMMARIZER",
                "messages": [{"role": "user", "content": "PROMPT"}],
            })
        );
    }

    #[test]
    fn anthropic_fallback_body_when_no_cache_no_override() {
        let req = OneShotRequest {
            instruction: "X",
            max_tokens: 100,
            mode: OneShotMode::Bare,
            user_content: None,
        };
        let body = build_anthropic_body("claude-test", &req);
        assert_eq!(
            body,
            json!({
                "model": "claude-test",
                "max_tokens": 100,
                "messages": [{"role": "user", "content": "X"}],
            })
        );
    }

    #[test]
    fn anthropic_format_mismatch_falls_back() {
        // cached is OpenAIChat format → Anthropic adapter degrades to bare.
        let params = cached_openai_chat();
        let req = OneShotRequest {
            instruction: "X",
            max_tokens: 100,
            mode: OneShotMode::Cached(&params),
            user_content: None,
        };
        let body = build_anthropic_body("claude-test", &req);
        assert_eq!(
            body,
            json!({
                "model": "claude-test",
                "max_tokens": 100,
                "messages": [{"role": "user", "content": "X"}],
            })
        );
    }

    // ── OpenAI Chat ──────────────────────────────────────────────────

    #[test]
    fn openai_chat_cache_friendly_body_shape() {
        let params = cached_openai_chat();
        let req = OneShotRequest {
            instruction: "do X",
            max_tokens: 100,
            mode: OneShotMode::Cached(&params),
            user_content: None,
        };
        let body = build_openai_chat_body("gpt-test", &req);
        assert_eq!(
            body,
            json!({
                "model": "gpt-test",
                "max_tokens": 100,
                "messages": [
                    {"role": "system", "content": "SYS"},
                    {"role": "user", "content": "hello"},
                    {"role": "assistant", "content": "hi"},
                    {"role": "user", "content": "do X"},
                ],
                "tools": [
                    {"type": "function", "function": {"name": "tool_a", "input_schema": {}}},
                    {"type": "function", "function": {"name": "tool_b", "input_schema": {}}},
                ],
            })
        );
    }

    #[test]
    fn openai_chat_system_override_body_matches_summarize_direct() {
        let req = OneShotRequest {
            instruction: "PROMPT",
            max_tokens: 4096,
            mode: OneShotMode::Independent {
                system: "SUMMARIZER",
            },
            user_content: None,
        };
        let body = build_openai_chat_body("gpt-test", &req);
        assert_eq!(
            body,
            json!({
                "model": "gpt-test",
                "max_tokens": 4096,
                "messages": [
                    {"role": "system", "content": "SUMMARIZER"},
                    {"role": "user", "content": "PROMPT"},
                ],
            })
        );
    }

    // ── Responses (OpenAI Responses + Codex) ─────────────────────────

    #[test]
    fn responses_cache_friendly_body_shape() {
        let params = cached_responses();
        let req = OneShotRequest {
            instruction: "do X",
            max_tokens: 100,
            mode: OneShotMode::Cached(&params),
            user_content: None,
        };
        let body = build_responses_body("gpt-5", &req, ProviderFormat::OpenAIResponses);
        assert_eq!(
            body,
            json!({
                "model": "gpt-5",
                "store": false,
                "stream": false,
                "instructions": "SYS",
                "input": [
                    {"role": "user", "content": "hello"},
                    {"role": "assistant", "content": "hi"},
                    {"role": "user", "content": "do X"},
                ],
                "tools": [
                    {"name": "tool_a", "input_schema": {}},
                    {"name": "tool_b", "input_schema": {}},
                ],
                "max_output_tokens": 100,
                "reasoning": {"effort": "low"},
            })
        );
    }

    // With `store: false`, *any* reasoning item replayed in a follow-up
    // request 404s on the server (id is a dangling reference; even
    // encrypted_content-bearing items get looked up by id first). The
    // cached body must therefore drop every reasoning item, not just the
    // ones missing encrypted_content.
    #[test]
    fn responses_cached_body_drops_all_reasoning_items() {
        let mut params = cached_responses();
        params.conversation_history.push(json!({
            "type": "reasoning",
            "id": "rs_missing",
            "summary": [],
            "status": "completed"
        }));
        params.conversation_history.push(json!({
            "type": "reasoning",
            "id": "rs_with_payload",
            "summary": [],
            "encrypted_content": "enc",
            "status": "completed"
        }));
        let req = OneShotRequest {
            instruction: "do X",
            max_tokens: 100,
            mode: OneShotMode::Cached(&params),
            user_content: None,
        };

        let body = build_responses_body("gpt-5", &req, ProviderFormat::OpenAIResponses);
        let input = body.get("input").and_then(|v| v.as_array()).unwrap();
        let reasoning_items: Vec<&serde_json::Value> = input
            .iter()
            .filter(|item| item.get("type").and_then(|t| t.as_str()) == Some("reasoning"))
            .collect();

        assert!(
            reasoning_items.is_empty(),
            "reasoning item leaked into cached body: {:?}",
            reasoning_items
        );
    }

    #[test]
    fn responses_cached_body_preserves_native_role_content_blocks() {
        let native_message = json!({
            "role": "user",
            "content": [
                { "type": "input_text", "text": "describe this image" },
                {
                    "type": "input_image",
                    "image_url": "data:image/png;base64,AAAA"
                }
            ]
        });
        let mut params = cached_responses();
        params.conversation_history = vec![
            native_message.clone(),
            json!({ "role": "assistant", "content": "ready" }),
        ];
        let req = OneShotRequest {
            instruction: "continue",
            max_tokens: 100,
            mode: OneShotMode::Cached(&params),
            user_content: None,
        };

        let body = build_responses_body("gpt-5", &req, ProviderFormat::OpenAIResponses);
        let input = body
            .get("input")
            .and_then(serde_json::Value::as_array)
            .expect("Responses body input");

        assert_eq!(input.first(), Some(&native_message));
        assert_eq!(
            input.last(),
            Some(&json!({
                "role": "user",
                "content": "continue"
            }))
        );
    }

    #[test]
    fn responses_system_override_uses_responses_protocol_not_chat_completions() {
        // Regression guard: legacy summarize_direct sent a Chat Completions
        // body here (worked by accident on dual-protocol providers, 404'd on
        // Codex). The unified adapter must use the proper Responses body.
        let req = OneShotRequest {
            instruction: "PROMPT",
            max_tokens: 4096,
            mode: OneShotMode::Independent {
                system: "SUMMARIZER",
            },
            user_content: None,
        };
        let body = build_responses_body("gpt-5", &req, ProviderFormat::OpenAIResponses);
        assert_eq!(
            body,
            json!({
                "model": "gpt-5",
                "store": false,
                "stream": false,
                "instructions": "SUMMARIZER",
                "input": [{"role": "user", "content": "PROMPT"}],
                "max_output_tokens": 4096,
                "reasoning": {"effort": "low"},
            })
        );
    }

    #[test]
    fn codex_body_diverges_from_openai_responses_on_dialect_only() {
        // Codex and OpenAIResponses speak the same Responses protocol but
        // diverge in exactly two places:
        //   - Codex demands `stream: true` (the backend rejects `false`).
        //   - Codex rejects `max_output_tokens` as unsupported.
        // Anything else MUST stay identical, so downstream prompt-cache
        // invariants and tool-call dispatch keep working uniformly.
        let params = cached_codex();
        let req = OneShotRequest {
            instruction: "do X",
            max_tokens: 100,
            mode: OneShotMode::Cached(&params),
            user_content: None,
        };
        let codex_body = build_responses_body("gpt-5", &req, ProviderFormat::Codex);
        assert_eq!(
            codex_body,
            json!({
                "model": "gpt-5",
                "store": false,
                "stream": true,
                "instructions": "SYS",
                "input": [
                    {"role": "user", "content": "hello"},
                    {"role": "assistant", "content": "hi"},
                    {"role": "user", "content": "do X"},
                ],
                "tools": [
                    {"name": "tool_a", "input_schema": {}},
                    {"name": "tool_b", "input_schema": {}},
                ],
                "reasoning": {"effort": "low"},
            })
        );

        // Cross-check the two dialects against each other: strip the known
        // diffs from the OpenAI body and the remainder must match Codex.
        let params2 = cached_responses();
        let req2 = OneShotRequest {
            instruction: "do X",
            max_tokens: 100,
            mode: OneShotMode::Cached(&params2),
            user_content: None,
        };
        let mut responses_body =
            build_responses_body("gpt-5", &req2, ProviderFormat::OpenAIResponses);
        let responses_obj = responses_body.as_object_mut().unwrap();
        responses_obj.insert("stream".to_string(), Value::Bool(true));
        responses_obj.remove("max_output_tokens");
        assert_eq!(codex_body, responses_body);
    }

    #[test]
    fn codex_bare_body_still_sends_required_instructions() {
        let req = OneShotRequest {
            instruction: "pick the relevant memory",
            max_tokens: 100,
            mode: OneShotMode::Bare,
            user_content: None,
        };
        let body = build_responses_body("gpt-5", &req, ProviderFormat::Codex);

        let instructions = body
            .get("instructions")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        assert!(
            !instructions.trim().is_empty(),
            "Codex rejects one-shot requests without instructions"
        );
    }

    #[test]
    fn codex_cached_side_query_preserves_optional_tool_arguments() {
        let mut params = cached_codex();
        let parameters = json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "limit": {"type": "integer"}
            },
            "required": ["path"]
        });
        params.tool_schemas = vec![json!({
            "type": "function", "name": "read", "parameters": parameters
        })];
        let request = OneShotRequest {
            instruction: "summarize the cached conversation",
            max_tokens: 100,
            mode: OneShotMode::Cached(&params),
            user_content: None,
        };
        let body = build_responses_body("gpt-6.1-sol", &request, ProviderFormat::Codex);
        assert_eq!(body["tools"][0]["strict"], false);
        assert_eq!(body["tools"][0]["parameters"], parameters);
        assert!(params.tool_schemas[0].get("strict").is_none());
    }

    #[test]
    fn responses_format_mismatch_falls_back() {
        let params = cached_anthropic(); // wrong format for Responses adapter
        let req = OneShotRequest {
            instruction: "X",
            max_tokens: 100,
            mode: OneShotMode::Cached(&params),
            user_content: None,
        };
        let body = build_responses_body("gpt-5", &req, ProviderFormat::OpenAIResponses);
        assert_eq!(
            body,
            json!({
                "model": "gpt-5",
                "store": false,
                "stream": false,
                "instructions": BARE_RESPONSES_INSTRUCTIONS,
                "input": [{"role": "user", "content": "X"}],
                "max_output_tokens": 100,
                "reasoning": {"effort": "low"},
            })
        );
    }

    // ── Response parsing ─────────────────────────────────────────────

    #[test]
    fn unwrap_text_delta_forwards_only_raw_text_content() {
        use std::sync::Mutex;
        let acc = Mutex::new(String::new());
        let sink: &(dyn for<'s> Fn(&'s str) + Send + Sync) =
            &|s: &str| acc.lock().unwrap().push_str(s);
        let fwd = unwrap_text_delta(sink);
        // text_delta → content forwarded; thinking / tool / non-JSON envelopes dropped.
        fwd(&json!({"type": "text_delta", "content": "<<<CSS>>>\n"}).to_string());
        fwd(&json!({"type": "thinking_delta", "content": "pondering"}).to_string());
        fwd(&json!({"type": "tool_call", "name": "x"}).to_string());
        fwd(&json!({"type": "text_delta", "content": "body{}"}).to_string());
        fwd("not json at all");
        let out = acc.lock().unwrap().clone();
        // Streamed text is byte-identical to the model's raw output — the JSON
        // envelope never leaks into the design preview parser.
        assert_eq!(out, "<<<CSS>>>\nbody{}");
        assert!(!out.contains("thinking"));
        assert!(!out.contains("text_delta"));
    }

    #[test]
    fn extract_anthropic_text_picks_first_text_block() {
        let resp = json!({
            "content": [
                {"type": "text", "text": "hello"},
                {"type": "tool_use", "name": "x"},
            ]
        });
        assert_eq!(extract_anthropic_text(&resp), "hello");
    }

    #[test]
    fn extract_responses_text_concatenates_output_text_blocks() {
        let resp = json!({
            "output": [
                {"type": "reasoning", "summary": "thinking"},
                {"type": "message", "content": [
                    {"type": "output_text", "text": "part1"},
                    {"type": "output_text", "text": "part2"},
                ]},
            ]
        });
        assert_eq!(extract_responses_text(&resp), "part1part2");
    }

    #[test]
    fn extract_openai_usage_handles_both_chat_and_responses_field_names() {
        // Chat Completions style.
        let chat_resp = json!({
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": 50,
                "prompt_tokens_details": { "cached_tokens": 80 },
            }
        });
        let usage = extract_openai_usage(&chat_resp);
        assert_eq!(usage.input_tokens, 100);
        assert_eq!(usage.output_tokens, 50);
        assert_eq!(usage.cache_read_input_tokens, 80);
        assert_eq!(usage.last_input_tokens, 100);

        // Responses style.
        let responses_resp = json!({
            "usage": {
                "input_tokens": 200,
                "output_tokens": 150,
                "prompt_tokens_details": { "cached_tokens": 180 },
            }
        });
        let usage2 = extract_openai_usage(&responses_resp);
        assert_eq!(usage2.input_tokens, 200);
        assert_eq!(usage2.output_tokens, 150);
        assert_eq!(usage2.cache_read_input_tokens, 180);
    }

    #[test]
    fn extract_usage_distinguishes_explicit_zero_from_missing() {
        use crate::token_accounting::UsageCoverage;

        for usage in [
            extract_anthropic_usage(&json!({
                "usage": { "input_tokens": 0, "output_tokens": 0 }
            })),
            extract_openai_usage(&json!({
                "usage": { "input_tokens": 0, "output_tokens": 0 }
            })),
        ] {
            assert_eq!(usage.input_tokens, 0);
            assert_eq!(usage.output_tokens, 0);
            assert_eq!(usage.input_coverage, UsageCoverage::Complete);
            assert_eq!(usage.output_coverage, UsageCoverage::Complete);
        }

        for usage in [
            extract_anthropic_usage(&json!({})),
            extract_openai_usage(&json!({})),
        ] {
            assert_eq!(usage.input_tokens, 0);
            assert_eq!(usage.output_tokens, 0);
            assert_eq!(usage.input_coverage, UsageCoverage::Missing);
            assert_eq!(usage.output_coverage, UsageCoverage::Missing);
        }
    }
}
