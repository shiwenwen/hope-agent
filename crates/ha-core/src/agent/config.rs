use serde_json::json;

use super::types::CodexModel;
use crate::provider::ThinkingStyle;

pub const CODEX_API_URL: &str = "https://chatgpt.com/backend-api/codex/responses";
#[allow(dead_code)]
pub(super) const ANTHROPIC_API_URL: &str = "https://api.anthropic.com/v1/messages";

/// User-Agent header for all outgoing HTTP requests.
/// Some API providers (e.g. DashScope CodingPlan) use WAF rules that filter
/// requests based on User-Agent. Using a recognized coding-tool-style UA
/// ensures compatibility with these services.
pub const USER_AGENT: &str = "Hope Agent/1.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompleteEndpointKind {
    ChatCompletions,
    Responses,
    Messages,
}

impl CompleteEndpointKind {
    const fn suffix(self) -> &'static str {
        match self {
            Self::ChatCompletions => "/chat/completions",
            Self::Responses => "/responses",
            Self::Messages => "/messages",
        }
    }
}

fn complete_endpoint_kind(url: &str) -> Option<CompleteEndpointKind> {
    let url = url.trim_end_matches('/');
    [
        CompleteEndpointKind::ChatCompletions,
        CompleteEndpointKind::Responses,
        CompleteEndpointKind::Messages,
    ]
    .into_iter()
    .find(|kind| url.ends_with(kind.suffix()))
}

pub fn is_complete_endpoint_url(url: &str) -> bool {
    complete_endpoint_kind(url).is_some()
}

/// Smart URL builder.
///
/// Rules, in order:
/// 1. If `base_url` already ends with the same complete endpoint as `path`,
///    return it unchanged.
/// 2. If `base_url` ends with some other complete endpoint, strip that suffix
///    first and rebuild from the endpoint parent.
/// 3. If the resulting base ends with `/v1`, `/v2`, `/v3`, strip the version
///    prefix from `path` to avoid double-prefixing like `/v3/v1/chat/completions`.
pub fn build_api_url(base_url: &str, path: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let path = path.trim_end_matches('/');

    let base = if let Some(base_kind) = complete_endpoint_kind(base) {
        if complete_endpoint_kind(path) == Some(base_kind) {
            return base.to_string();
        }
        base.trim_end_matches(base_kind.suffix())
            .trim_end_matches('/')
    } else {
        base
    };

    let version_prefixes = ["/v1", "/v2", "/v3"];

    let base_has_version = version_prefixes.iter().any(|p| base.ends_with(p));

    if base_has_version {
        for prefix in &version_prefixes {
            if path.starts_with(prefix) {
                return format!("{}{}", base, &path[prefix.len()..]);
            }
        }
    }

    format!("{}{}", base, path)
}

#[allow(dead_code)]
pub(super) const ANTHROPIC_MODEL: &str = "claude-sonnet-4-6";
pub const ANTHROPIC_API_VERSION: &str = "2023-06-01";
pub const MAX_RETRIES: u32 = 3;
pub const BASE_DELAY_MS: u64 = 1000;
pub(super) const DEFAULT_MAX_TOOL_ROUNDS: u32 = 0;

/// Get the configured max tool rounds from the current agent.
/// Returns 0 for unlimited.
#[doc(hidden)]
pub fn get_max_tool_rounds(agent_id: &str) -> u32 {
    crate::agent_loader::load_agent(agent_id)
        .map(|def| def.config.capabilities.max_tool_rounds)
        .unwrap_or(DEFAULT_MAX_TOOL_ROUNDS)
}

/// Whether `id` matches one of the well-known Codex OAuth model IDs.
/// Cheap linear scan over the fixed list returned by [`get_codex_models`];
/// shared by the Tauri `set_codex_model` command and the HTTP handler so
/// validation stays in sync when the list changes.
pub fn is_valid_codex_model(id: &str) -> bool {
    get_codex_models().iter().any(|m| m.id == id)
}

/// Default Codex model id selected at login / onboarding when the user hasn't
/// picked one. Single source of truth. All auth paths (server / desktop /
/// CLI) reference this instead of hard-coding a model id, so bumping the
/// default is a one-line change.
///
/// Deliberately `gpt-5.6-terra`, not the flagship `gpt-5.6-sol` at the top of
/// [`get_codex_models`]: GPT-5.6 access is plan-tiered — Free/Go ChatGPT plans
/// only get Terra, Sol requires a paid plan or workspace. Every new Codex
/// login is activated on this id via `ActiveModelUpdate::Always` before the
/// app knows the account's plan, so it must stay on the tier every Codex
/// account actually has.
pub const DEFAULT_CODEX_MODEL_ID: &str = "gpt-5.6-terra";

pub fn get_codex_models() -> Vec<CodexModel> {
    vec![
        CodexModel {
            id: "gpt-6.1-sol".into(),
            name: "GPT-6.1 Sol".into(),
        },
        CodexModel {
            id: "gpt-6.1-terra".into(),
            name: "GPT-6.1 Terra".into(),
        },
        CodexModel {
            id: "gpt-6-astra".into(),
            name: "GPT-6 Astra".into(),
        },
        CodexModel {
            id: "gpt-6-sol".into(),
            name: "GPT-6 Sol".into(),
        },
        CodexModel {
            id: "gpt-6-luna".into(),
            name: "GPT-6 Luna".into(),
        },
        CodexModel {
            id: "gpt-5.6-sol".into(),
            name: "GPT-5.6 Sol".into(),
        },
        CodexModel {
            id: DEFAULT_CODEX_MODEL_ID.into(),
            name: "GPT-5.6 Terra".into(),
        },
        CodexModel {
            id: "gpt-5.6-luna".into(),
            name: "GPT-5.6 Luna".into(),
        },
        CodexModel {
            id: "gpt-5.3-codex".into(),
            name: "GPT-5.3 Codex".into(),
        },
        CodexModel {
            id: "gpt-5.2".into(),
            name: "GPT-5.2".into(),
        },
        CodexModel {
            id: "gpt-5.2-codex".into(),
            name: "GPT-5.2 Codex".into(),
        },
        CodexModel {
            id: "gpt-5.1".into(),
            name: "GPT-5.1".into(),
        },
        CodexModel {
            id: "gpt-5.1-codex-max".into(),
            name: "GPT-5.1 Codex Max".into(),
        },
        CodexModel {
            id: "gpt-5.1-codex-mini".into(),
            name: "GPT-5.1 Codex Mini".into(),
        },
    ]
}

/// Read the live reasoning effort from global app state.
///
/// Returns the latest `AppState.reasoning_effort` (treating "none" as `None`)
/// if AppState is initialized, otherwise falls back to the caller-provided
/// value. Provider tool loops call this at the top of every round so a
/// user-side toggle (UI picker, `/thinking` slash, channel command) applies to
/// the very next API request instead of only to the next user message.
pub async fn live_reasoning_effort(fallback: Option<&str>) -> Option<String> {
    live_reasoning_selection(fallback).await.0
}

/// Read the live effort for a fixed-effort [`crate::turn_kernel::TurnRequest`].
///
/// Unlike [`live_reasoning_effort`], this preserves an explicit `none` as the
/// request sentinel. The runtime normalizes that sentinel while retaining its
/// disabled bit, so non-main transports cannot confuse “off” with “unset”.
pub async fn live_reasoning_turn_effort(fallback: Option<&str>) -> Option<String> {
    let selection = live_reasoning_selection(fallback).await;
    reasoning_selection_for_turn(selection)
}

/// Read the live effort while preserving whether the user explicitly selected
/// `none`. The effort remains normalized for provider request construction,
/// while the boolean lets response adapters discard unsolicited reasoning.
pub async fn live_reasoning_selection(fallback: Option<&str>) -> (Option<String>, bool) {
    if let Some(cell) = crate::globals::get_reasoning_effort_cell() {
        return normalize_live_reasoning_selection(cell.lock().await.clone());
    }
    (
        fallback.map(|s| s.to_string()),
        matches!(fallback, Some("none")),
    )
}

fn normalize_live_reasoning_selection(effort: String) -> (Option<String>, bool) {
    if effort == "none" {
        (None, true)
    } else {
        (Some(effort), false)
    }
}

fn reasoning_selection_for_turn(
    (effort, explicitly_disabled): (Option<String>, bool),
) -> Option<String> {
    if explicitly_disabled {
        Some("none".to_string())
    } else {
        effort
    }
}

pub const VALID_REASONING_EFFORTS: [&str; 7] =
    ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

pub fn is_valid_reasoning_effort(effort: &str) -> bool {
    VALID_REASONING_EFFORTS.contains(&effort)
}

/// Apply Astra's contract only to the verified direct HTTPS endpoint and exact
/// model ID. A relay with a similar name may implement a different protocol.
pub fn is_direct_openai_astra(base_url: &str, model: &str) -> bool {
    model == "gpt-6-astra" && is_direct_openai_gpt6(base_url, model)
}

pub fn is_gpt6_model(model: &str) -> bool {
    matches!(
        model,
        "gpt-6-astra" | "gpt-6.1-sol" | "gpt-6.1-terra" | "gpt-6-sol" | "gpt-6-luna"
    )
}

/// Model-specific GPT-6 rules only apply to the exact official HTTPS host.
pub fn is_direct_openai_gpt6(base_url: &str, model: &str) -> bool {
    is_gpt6_model(model)
        && url::Url::parse(base_url).is_ok_and(|url| {
            url.scheme() == "https"
                && url.host_str() == Some("api.openai.com")
                && url.port_or_known_default() == Some(443)
                && url.username().is_empty()
                && url.password().is_none()
        })
}

/// The direct DeepSeek contract must not leak to similarly named relays.
pub fn is_direct_deepseek(base_url: &str, model: &str) -> bool {
    matches!(
        model,
        "deepseek-flash" | "deepseek-v4-flash" | "deepseek-v4-flash-vision-exp" | "deepseek-v4-pro"
    ) && url::Url::parse(base_url).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str() == Some("api.deepseek.com")
            && url.port_or_known_default() == Some(443)
            && url.username().is_empty()
            && url.password().is_none()
    })
}

/// Kimi K3.1 Pro on Ark has a fixed sampling contract and always-on reasoning.
/// Scope those rules to its exact official mainland China endpoint and model ID.
pub fn is_direct_volcengine_kimi_k3_1_pro(base_url: &str, model: &str) -> bool {
    model == "kimi-k3-1-pro-261024" && has_exact_https_host(base_url, "ark.cn-beijing.volces.com")
}

/// DeepSeek V4.1 Flash on Ark accepts the OpenAI reasoning_effort field,
/// including `none`; keep this mapping scoped to its exact official endpoint.
pub fn is_direct_volcengine_deepseek_v4_1_flash(base_url: &str, model: &str) -> bool {
    model == "deepseek-v4-1-flash-261017"
        && has_exact_https_host(base_url, "ark.cn-beijing.volces.com")
}

/// Direct Moonshot Kimi K3.1 Pro variants use public model IDs and a fixed
/// sampling/always-on reasoning contract on the official host.
pub fn is_direct_moonshot_kimi_k3_1_pro(base_url: &str, model: &str) -> bool {
    matches!(model, "kimi-k3.1-pro" | "kimi-k3.1-pro-highspeed")
        && has_exact_https_host(base_url, "api.moonshot.ai")
}

pub fn is_direct_kimi_k3_1_pro(base_url: &str, model: &str) -> bool {
    is_direct_moonshot_kimi_k3_1_pro(base_url, model)
        || is_direct_volcengine_kimi_k3_1_pro(base_url, model)
}

/// Fixed app name for TrustedRouter's usage attribution. Only the exact
/// official host receives it, and it carries no user or device data.
pub fn app_title_headers(url: &str) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    if has_exact_https_host(url, "api.trustedrouter.com") {
        headers.insert(
            "x-title",
            reqwest::header::HeaderValue::from_static("Hope Agent"),
        );
    }
    headers
}

fn has_exact_https_host(base_url: &str, expected_host: &str) -> bool {
    url::Url::parse(base_url).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str() == Some(expected_host)
            && url.port_or_known_default() == Some(443)
            && url.username().is_empty()
            && url.password().is_none()
    })
}

pub fn astra_reasoning_effort(effort: Option<&str>) -> &str {
    match effort {
        Some(effort @ ("low" | "medium" | "high" | "xhigh" | "max")) => effort,
        Some("minimal" | "none") | None => "low",
        _ => "medium",
    }
}

/// Preserve an unset effort so the API chooses its documented model default.
/// Terra, Sol, and Luna permit an explicit none; Astra/6.1 Sol require at least low.
pub fn gpt6_api_reasoning_effort(model: &str, effort: Option<&str>) -> Option<&'static str> {
    Some(match effort? {
        "none" if matches!(model, "gpt-6.1-terra" | "gpt-6-sol" | "gpt-6-luna") => "none",
        "low" | "minimal" | "none" => "low",
        "medium" => "medium",
        "high" => "high",
        "xhigh" => "xhigh",
        "max" => "max",
        _ => "medium",
    })
}

/// Resolve the round's effort before it is frozen into RoundRequest. The
/// generic clamp would otherwise erase Astra's max before the adapter sees it.
pub fn provider_reasoning_effort(
    provider: &super::types::LlmProvider,
    effort: Option<&str>,
) -> Option<String> {
    match provider {
        super::types::LlmProvider::OpenAIChat {
            base_url, model, ..
        } if is_direct_volcengine_kimi_k3_1_pro(base_url, model) => {
            effort.and_then(|effort| clamp_reasoning_effort(model, effort))
        }
        super::types::LlmProvider::OpenAIChat {
            base_url, model, ..
        } if is_direct_volcengine_deepseek_v4_1_flash(base_url, model) => effort.map(|effort| {
            match effort {
                "none" => "none",
                "minimal" | "low" => "low",
                "medium" | "xhigh" => "high",
                "max" => "max",
                _ => "high",
            }
            .to_string()
        }),
        super::types::LlmProvider::OpenAIChat {
            base_url, model, ..
        } if is_direct_deepseek(base_url, model) => Some(
            match effort {
                Some("minimal" | "low") => "low",
                Some("max") => "max",
                Some("none") | None => "none",
                _ => "high",
            }
            .to_string(),
        ),
        super::types::LlmProvider::OpenAIChat {
            base_url, model, ..
        } if is_direct_openai_astra(base_url, model) => {
            Some(astra_reasoning_effort(effort).to_string())
        }
        super::types::LlmProvider::OpenAIResponses {
            base_url, model, ..
        } if is_direct_openai_gpt6(base_url, model) => {
            gpt6_api_reasoning_effort(model, effort).map(str::to_string)
        }
        super::types::LlmProvider::Codex { model, .. } if is_gpt6_model(model) => {
            effort.map(|effort| astra_reasoning_effort(Some(effort)).to_string())
        }
        _ => effort.and_then(|effort| clamp_reasoning_effort(provider.model(), effort)),
    }
}

/// Clamp reasoning effort to valid range for the given model
pub fn clamp_reasoning_effort(model: &str, effort: &str) -> Option<String> {
    if effort == "none" {
        return None;
    }
    if !is_valid_reasoning_effort(effort) {
        return Some("medium".to_string());
    }
    let model = model.to_ascii_lowercase();
    if model.contains("kimi-k3") || model.contains("kimi_k3") {
        return match effort {
            "minimal" | "low" | "medium" => Some("low".to_string()),
            "high" => Some("high".to_string()),
            "xhigh" | "max" => Some("max".to_string()),
            _ => None,
        };
    }
    if model.contains("gpt-5.6") {
        return match effort {
            "minimal" => Some("low".to_string()),
            "low" | "medium" | "high" | "xhigh" | "max" => Some(effort.to_string()),
            _ => None,
        };
    }
    if is_claude_5_model(&model) {
        return match effort {
            "minimal" => Some("low".to_string()),
            "xhigh" if model.starts_with("claude-haiku-5-5") => Some("xhigh".to_string()),
            "xhigh" => Some("max".to_string()),
            "low" | "medium" | "high" | "max" => Some(effort.to_string()),
            _ => None,
        };
    }
    if model.contains("5.1-codex-mini") {
        return match effort {
            "minimal" | "low" => Some("medium".to_string()),
            "xhigh" | "max" => Some("high".to_string()),
            _ => Some(effort.to_string()),
        };
    }
    if model.contains("5.1") {
        return match effort {
            "minimal" => Some("low".to_string()),
            "xhigh" | "max" => Some("high".to_string()),
            _ => Some(effort.to_string()),
        };
    }
    Some(match effort {
        "max" => "xhigh".to_string(),
        _ => effort.to_string(),
    })
}

#[doc(hidden)]
pub fn is_claude_5_model(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    [
        "claude-fable-5",
        "claude-mythos-5",
        "claude-sonnet-5",
        "claude-opus-5",
        "claude-haiku-5-5",
    ]
    .iter()
    .any(|prefix| model.starts_with(prefix))
}

/// Map reasoning effort to Anthropic/ZAI thinking parameter.
/// Anthropic/ZAI uses `thinking: { type: "enabled", budget_tokens: N }` format.
/// Returns None if thinking should be disabled.
pub fn map_think_anthropic_style(
    effort: Option<&str>,
    max_tokens: u32,
) -> Option<serde_json::Value> {
    let effort = effort?;
    if effort == "none" {
        return None;
    }
    // Map effort level to budget_tokens
    let budget: u32 = match effort {
        "low" => 1024,
        "medium" => 4096,
        "high" => 8192,
        "xhigh" | "max" => 16384,
        _ => return None,
    };
    // Anthropic requires budget_tokens < max_tokens specified in request
    let capped_budget = budget.min(max_tokens.saturating_sub(1));
    Some(json!({
        "type": "enabled",
        "budget_tokens": capped_budget
    }))
}

/// Map reasoning effort to OpenAI `reasoning_effort` parameter.
/// Conservative compatibility baseline; the adapter refines verified
/// first-party endpoint/model pairs that support additional effort levels.
/// Returns None if thinking should be disabled.
fn map_think_openai_style(effort: Option<&str>) -> Option<String> {
    let effort = effort?;
    match effort {
        "none" => None,
        "xhigh" | "max" => Some("high".to_string()),
        "minimal" | "low" | "medium" | "high" => Some(effort.to_string()),
        _ => None,
    }
}

/// Map reasoning effort to Qwen `enable_thinking` parameter.
/// Returns None if thinking should be disabled.
fn map_think_qwen_style(effort: Option<&str>) -> Option<bool> {
    let effort = effort?;
    match effort {
        "none" => Some(false),
        "low" | "medium" | "high" | "xhigh" | "max" => Some(true),
        _ => None,
    }
}

/// Apply thinking parameters to an OpenAI Chat Completions body based on ThinkingStyle.
pub fn apply_thinking_to_chat_body(
    body: &mut serde_json::Value,
    thinking_style: &ThinkingStyle,
    reasoning_effort: Option<&str>,
    max_tokens: u32,
) {
    match thinking_style {
        ThinkingStyle::Openai => {
            if let Some(effort) = map_think_openai_style(reasoning_effort) {
                body["reasoning_effort"] = json!(effort);
            }
        }
        ThinkingStyle::Anthropic | ThinkingStyle::Zai => {
            if let Some(think_config) = map_think_anthropic_style(reasoning_effort, max_tokens) {
                body["thinking"] = think_config;
            }
        }
        ThinkingStyle::Qwen => {
            if let Some(enable) = map_think_qwen_style(reasoning_effort) {
                body["enable_thinking"] = json!(enable);
            }
        }
        ThinkingStyle::None => {
            // Do not send any thinking/reasoning parameters
        }
    }
}

/// Build the full system prompt.
/// Uses the new system_prompt module with AgentDefinition if available,
/// otherwise falls back to legacy behavior for backward compatibility.
pub fn build_system_prompt(agent_id: &str, model: &str, provider: &str) -> String {
    build_system_prompt_with_session(agent_id, model, provider, None)
}

pub(crate) struct SystemPromptBuild {
    pub prompt: String,
    pub static_memory_refs: Vec<super::active_memory::UsedMemoryRef>,
    pub static_memory_manifest: crate::memory::context_manifest::StaticMemoryContextManifest,
    pub core_memory_snapshot: Option<crate::memory::core_repository::CoreMemorySnapshot>,
    pub legacy_memory_selection: Option<super::types::LegacyMemorySelectionSnapshot>,
}

fn route_legacy_memory_entries(
    entries: Vec<crate::memory::MemoryEntry>,
    dynamic_selection: bool,
    budget: usize,
) -> (
    Vec<crate::memory::MemoryEntry>,
    Option<super::types::LegacyMemorySelectionSnapshot>,
) {
    if !dynamic_selection {
        return (entries, None);
    }

    let (full_fallback, full_fallback_refs) =
        super::format_legacy_dynamic_memory(&entries, budget, "injected");
    (
        Vec::new(),
        Some(super::types::LegacyMemorySelectionSnapshot {
            candidates: std::sync::Arc::new(entries),
            full_fallback: (!full_fallback.is_empty()).then(|| std::sync::Arc::new(full_fallback)),
            full_fallback_refs: std::sync::Arc::new(full_fallback_refs),
            budget,
        }),
    )
}

fn core_memory_ref(
    scope: &crate::memory::core_repository::CoreMemoryScope,
    canonical_repository: bool,
) -> super::active_memory::UsedMemoryRef {
    let scope_label = scope.key();
    let path = crate::memory::core_repository::paths(scope)
        .ok()
        .map(|paths| {
            if canonical_repository {
                paths.canonical
            } else {
                paths.legacy.unwrap_or(paths.canonical)
            }
        })
        .map(|path| path.display().to_string());
    super::active_memory::UsedMemoryRef {
        kind: "memory".to_string(),
        id: format!("core-memory:{scope_label}"),
        source_type: "core_memory_index".to_string(),
        scope: scope_label,
        origin: "core_memory".to_string(),
        role: "injected".to_string(),
        // Keep the wire preview language-neutral. The UI localizes the origin
        // and source labels; exact byte/token counts live in the manifest.
        preview: "MEMORY.md".to_string(),
        path,
        line: None,
        col: None,
        heading_path: None,
        block_id: None,
        score: None,
        confidence: None,
        salience: None,
    }
}

/// Project-aware variant of [`build_system_prompt`]. When `session_id` is
/// supplied and its session is attached to a project, the system prompt
/// includes a "Current Project" section, the project's shared-file catalog,
/// and memories that are scoped to that project.
pub fn build_system_prompt_with_session(
    agent_id: &str,
    model: &str,
    provider: &str,
    session_id: Option<&str>,
) -> String {
    build_system_prompt_bundle_with_session(agent_id, model, provider, session_id).prompt
}

/// Build the system prompt and the exact static-memory references represented
/// in it from the same snapshot. Keeping these together avoids a second pass
/// over agent files, session/project state, memory SQLite, profiles and claims.
pub(crate) fn build_system_prompt_bundle_with_session(
    agent_id: &str,
    model: &str,
    provider: &str,
    session_id: Option<&str>,
) -> SystemPromptBuild {
    build_system_prompt_bundle_with_session_db(
        agent_id,
        model,
        provider,
        session_id,
        crate::get_session_db().map(std::sync::Arc::as_ref),
        None,
    )
}

/// Bound-database variant used by chat-engine turns. Supplying a database is
/// authoritative: missing rows fail closed instead of falling back to the
/// process-global store and mixing isolated eval/headless state with desktop
/// session state.
pub(crate) fn build_system_prompt_bundle_with_session_db(
    agent_id: &str,
    model: &str,
    provider: &str,
    session_id: Option<&str>,
    session_db: Option<&crate::session::SessionDB>,
    existing_core_snapshot: Option<&crate::memory::core_repository::CoreMemorySnapshot>,
) -> SystemPromptBuild {
    let session_meta = resolve_prompt_session_meta(session_id, session_db);
    let incognito = session_meta
        .as_ref()
        .map(|session| session.incognito)
        .unwrap_or(session_id.is_some() && session_db.is_some());

    if session_meta.as_ref().is_some_and(|session| {
        matches!(
            session.kind,
            crate::session::SessionKind::PersonalAssistantIm
                | crate::session::SessionKind::PersonalAssistantResearch
        )
    }) {
        return SystemPromptBuild {
            prompt: if session_meta.as_ref().is_some_and(|session| {
                session.kind == crate::session::SessionKind::PersonalAssistantResearch
            }) {
                crate::personal_assistant::research::SYSTEM_PROMPT
            } else {
                crate::personal_assistant_im::SYSTEM_PROMPT
            }
            .to_owned(),
            static_memory_refs: Vec::new(),
            static_memory_manifest: Default::default(),
            core_memory_snapshot: None,
            legacy_memory_selection: None,
        };
    }

    // Try loading the agent definition
    if let Ok(definition) = crate::agent_loader::load_agent(agent_id) {
        // Resolve the current project (if any) via session → session.project_id.
        let project = session_meta
            .as_ref()
            .and_then(|s| s.project_id.clone())
            .and_then(|pid| crate::get_project_db()?.get(&pid).ok().flatten());

        // Load candidate memory entries (unscoped raw list). Budget-based
        // filtering and per-section sub-budgets are applied downstream by
        // `system_prompt::build` so that Layer 1/2 (Core MEMORY.md files) can
        // consume the total budget first and Layer 3 picks up only the residual.
        let app_cfg = crate::config::cached_config();
        let memory_runtime_enabled = app_cfg
            .memory
            .effective_enabled(app_cfg.memory_extract.enabled);
        let session_memory_access =
            crate::memory::effective_session_memory_access(session_id, session_db);
        let memory_use_enabled = memory_runtime_enabled && session_memory_access.use_memories;
        let core_memory_enabled = !app_cfg.memory.rollout.enabled || app_cfg.memory.core.enabled;
        let core_repository_enabled = app_cfg.memory.core_repository_enabled();
        let long_term_memory_enabled = memory_use_enabled;
        let legacy_static_memory = app_cfg.memory.legacy_static_injection_enabled();
        let core_prompt_enabled = memory_use_enabled
            && core_memory_enabled
            && definition.config.memory.enabled
            && !incognito;
        let project_id = project.as_ref().map(|project| project.id.as_str());
        let core_memory_snapshot = if core_repository_enabled && core_prompt_enabled {
            let shared_global = definition.config.memory.shared;
            if let Some(session_id) = session_id {
                // The repository map is the session-level authority. Owner
                // reload, policy changes, compaction and backup restore all
                // invalidate it; preferring the Agent object's local copy here
                // would make those explicit refresh boundaries ineffective.
                crate::memory::core_repository::session_snapshot(
                    session_id,
                    agent_id,
                    project_id,
                    shared_global,
                )
                .ok()
            } else {
                existing_core_snapshot
                    .filter(|snapshot| {
                        snapshot.matches_context(agent_id, project_id, shared_global)
                    })
                    .cloned()
                    .or_else(|| {
                        crate::memory::core_repository::CoreMemorySnapshot::capture(
                            agent_id,
                            project_id,
                            shared_global,
                        )
                        .ok()
                    })
            }
        } else {
            None
        };
        let agent_core_memory = if core_repository_enabled {
            core_memory_snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.agent.as_ref())
                .map(|layer| layer.content.as_str())
        } else {
            core_prompt_enabled
                .then_some(definition.memory_md.as_deref())
                .flatten()
        };
        let global_core_memory = if core_repository_enabled {
            core_memory_snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.global.as_ref())
                .map(|layer| layer.content.as_str())
        } else {
            core_prompt_enabled
                .then_some(definition.global_memory_md.as_deref())
                .flatten()
        };

        // Project Auto Memory mirrors the progressive-disclosure contract used
        // by modern coding agents: only the bounded MEMORY.md index enters the
        // stable prompt; topic files remain on disk until `project_memory`
        // explicitly reads one. Load it in this same blocking snapshot so the
        // prompt and `used_memory_refs` cannot disagree.
        let project_auto_memory_index = if core_repository_enabled {
            core_memory_snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.project.as_ref())
                .map(|layer| layer.content.clone())
        } else if long_term_memory_enabled
            && core_memory_enabled
            && definition.config.memory.enabled
            && !incognito
        {
            project.as_ref().map(|project| {
                crate::project::memory::load_index(&project.id)
                    .ok()
                    .flatten()
                    .unwrap_or_default()
            })
        } else {
            None
        };

        let loaded_legacy_memory_entries: Vec<crate::memory::MemoryEntry> =
            if long_term_memory_enabled
                && definition.config.memory.enabled
                && !incognito
                && legacy_static_memory
            {
                crate::get_memory_backend()
                    .and_then(|b| {
                        b.load_prompt_candidates_with_project(
                            agent_id,
                            project.as_ref().map(|p| p.id.as_str()),
                            definition.config.memory.shared,
                        )
                        .ok()
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
        // A full V1 rollback still keeps query-dependent selection out of the
        // stable system prefix. Freeze the complete scoped candidate set and
        // its budgeted fallback alongside the prompt instead. The dynamic
        // selector publishes that fallback before any optional/fallible work
        // and replaces it only after a valid selection is ready.
        let (memory_entries, legacy_memory_selection) = route_legacy_memory_entries(
            loaded_legacy_memory_entries,
            app_cfg.memory.legacy_selection_replacer_enabled(),
            definition.config.memory.prompt_budget,
        );

        // Resolve the effective memory budget (agent override wins over global).
        let memory_budget = crate::agent_config::effective_memory_budget(
            &definition.config.memory,
            &app_cfg.memory_budget,
        );

        // Memory Profile snapshot (next-gen Dreaming Phase 4): when profile
        // synthesis is enabled and a snapshot exists, it renders the
        // `## User Profile` section in place of the legacy profile-tagged
        // memories; otherwise the legacy rendering is the fallback (so disabling
        // synthesis — the default — never blanks the section). Global +
        // current-agent snapshots are concatenated here; the project profile is
        // shown in the read-only view but injected via the Context Pack later.
        let mut profile_refs: Vec<super::active_memory::UsedMemoryRef> = Vec::new();
        let profile_snapshot: Option<String> = if long_term_memory_enabled
            && definition.config.memory.enabled
            && !incognito
            && legacy_static_memory
            && app_cfg.dreaming.profile_synthesis.enabled
        {
            let mut parts: Vec<String> = Vec::new();
            for (scope_type, scope_id) in [("global", ""), ("agent", agent_id)] {
                if let Some(body) =
                    crate::memory::dreaming::latest_profile_body(scope_type, scope_id)
                {
                    let body = body.trim();
                    if !body.is_empty() {
                        if let Some(source_ref) =
                            super::profile_snapshot_ref(scope_type, scope_id, body)
                        {
                            profile_refs.push(source_ref);
                        }
                        parts.push(body.to_string());
                    }
                }
            }
            (!parts.is_empty()).then(|| parts.join("\n"))
        } else {
            None
        };

        // Context Pack — static Pinned Claims segment (next-gen Dreaming Phase 5,
        // design §4.8). Built once here (query-independent, cache-stable) and
        // folded into the system prompt prefix by `build_memory_section`. Same
        // gate as the profile snapshot: memory on + not incognito. Empty on the
        // dual-track default (no claims yet) → None → no injection. Dynamic
        // per-turn claim recall is served separately by Active Memory v2.
        let context_pack = if long_term_memory_enabled
            && definition.config.memory.enabled
            && !incognito
            && legacy_static_memory
        {
            let mut scopes = vec![
                crate::memory::MemoryScope::Global,
                crate::memory::MemoryScope::Agent {
                    id: agent_id.to_string(),
                },
            ];
            if let Some(p) = project.as_ref() {
                scopes.push(crate::memory::MemoryScope::Project { id: p.id.clone() });
            }
            let pack = crate::memory::dreaming::build_context_pack(
                &scopes,
                &crate::memory::dreaming::ContextPackOptions::default(),
            );
            if !pack.source_digest.is_empty() {
                crate::app_debug!(
                    "memory",
                    "context_pack",
                    "context pack: {} pinned claim(s) for agent {}",
                    pack.source_digest.len(),
                    agent_id
                );
            }
            (!pack.is_empty()).then_some(pack)
        } else {
            None
        };

        // Resolve agent home directory
        let agent_home = crate::paths::agent_home_dir(agent_id)
            .ok()
            .map(|p| p.to_string_lossy().to_string());
        // Single source of truth: session-level dir → project's explicit dir →
        // project's lazily-created default workspace. Editing the project
        // default applies immediately to sessions that haven't overridden it.
        let session_working_dir = session_meta
            .as_ref()
            .and_then(crate::session::effective_working_dir_for_meta);
        let permission_mode = session_meta
            .as_ref()
            .map(|m| m.permission_mode)
            .unwrap_or_default();
        let execution_mode = session_meta
            .as_ref()
            .map(|m| m.execution_mode)
            .unwrap_or_default();
        let workflow_mode = session_meta
            .as_ref()
            .map(|m| m.workflow_mode)
            .unwrap_or_default();
        let channel_info = session_meta.as_ref().and_then(|m| m.channel_info.as_ref());
        let model_context_window =
            crate::provider::model_context_window(&app_cfg.providers, provider, model);
        let core_budget_status = crate::memory::CoreMemoryBudgetStatus::resolve(
            &app_cfg.memory.core,
            model_context_window,
        );
        let rendered_v2_core = core_repository_enabled.then(|| {
            crate::system_prompt::render_core_memory_v2_for_context(
                global_core_memory,
                agent_core_memory,
                project_auto_memory_index.as_deref(),
                &app_cfg.memory.core,
                model_context_window,
            )
        });
        let (rendered_agent_core, rendered_global_core, rendered_project_core) =
            if let Some(rendered) = rendered_v2_core.as_ref() {
                (
                    rendered.agent.clone(),
                    rendered.global.clone(),
                    rendered.project.clone(),
                )
            } else {
                let (agent, global) = crate::system_prompt::rendered_core_memory_bodies(
                    agent_core_memory,
                    global_core_memory,
                    &memory_budget,
                );
                (agent, global, project_auto_memory_index.clone())
            };
        let legacy_core_agent = (!core_repository_enabled)
            .then_some(agent_core_memory)
            .flatten();
        let legacy_core_global = (!core_repository_enabled)
            .then_some(global_core_memory)
            .flatten();
        let mut static_memory_refs = context_pack
            .as_ref()
            .map(|pack| {
                crate::system_prompt::rendered_pinned_memory_sources(
                    legacy_core_agent,
                    legacy_core_global,
                    &memory_budget,
                    pack,
                )
                .into_iter()
                .map(|source| super::active_memory::UsedMemoryRef {
                    kind: "claim".to_string(),
                    id: source.claim_id,
                    source_type: source.claim_type,
                    scope: super::static_memory_scope_label(
                        &source.scope_type,
                        source.scope_id.as_deref(),
                    ),
                    origin: match source.section.as_str() {
                        "pinned" => "pinned_memory".to_string(),
                        other => format!("context_pack:{other}"),
                    },
                    role: "injected".to_string(),
                    preview: source.preview,
                    path: None,
                    line: None,
                    col: None,
                    heading_path: None,
                    block_id: None,
                    score: None,
                    confidence: None,
                    salience: None,
                })
                .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        for (scope, content) in [
            (
                crate::memory::core_repository::CoreMemoryScope::Global,
                rendered_global_core.as_deref(),
            ),
            (
                crate::memory::core_repository::CoreMemoryScope::Agent {
                    id: agent_id.to_string(),
                },
                rendered_agent_core.as_deref(),
            ),
        ] {
            if content.is_some() {
                static_memory_refs.push(core_memory_ref(&scope, core_repository_enabled));
            }
        }
        if let (Some(project), Some(_)) = (project.as_ref(), rendered_project_core.as_deref()) {
            static_memory_refs.push(core_memory_ref(
                &crate::memory::core_repository::CoreMemoryScope::Project {
                    id: project.id.clone(),
                },
                true,
            ));
        }

        // Legacy project-auto-memory trace only. Under the V2 Core repository
        // the same canonical MEMORY.md content is already represented by the
        // project Core ref above; adding both would double-count one prompt
        // source in chips, manifests, and diagnostics.
        if !core_repository_enabled {
            if let (Some(project), Some(index)) =
                (project.as_ref(), rendered_project_core.as_deref())
            {
                let topic_count = index
                    .lines()
                    .filter(|line| line.trim_start().starts_with("- ["))
                    .count();
                if topic_count > 0 {
                    static_memory_refs.push(super::active_memory::UsedMemoryRef {
                        kind: "memory".to_string(),
                        id: format!("project-auto-memory-index:{}", project.id),
                        source_type: "project_auto_memory_index".to_string(),
                        scope: format!("project:{}", project.id),
                        origin: "project_auto_memory".to_string(),
                        role: "injected".to_string(),
                        preview: "MEMORY.md".to_string(),
                        path: crate::project::memory::memory_dir(&project.id)
                            .ok()
                            .map(|dir| {
                                dir.join(crate::project::memory::INDEX_FILE)
                                    .display()
                                    .to_string()
                            }),
                        line: None,
                        col: None,
                        heading_path: None,
                        block_id: None,
                        score: None,
                        confidence: None,
                        salience: None,
                    });
                }
            }
        }

        let mut rendered_legacy_static_block: Option<String> = None;
        let has_profile_snapshot = profile_snapshot
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        let sqlite_cap = crate::system_prompt::sqlite_memory_budget_after_static_layers(
            legacy_core_agent,
            legacy_core_global,
            &memory_budget,
            context_pack.as_ref(),
        );
        if (!memory_entries.is_empty() || has_profile_snapshot) && sqlite_cap > 0 {
            let scaled = memory_budget.sqlite_sections.scaled_to(sqlite_cap);
            let summary = crate::memory::sqlite::format_prompt_summary_v2_with_refs(
                &memory_entries,
                &scaled,
                sqlite_cap,
                memory_budget.sqlite_entry_max_chars,
                profile_snapshot.as_deref(),
            );
            if !summary.text.is_empty() {
                rendered_legacy_static_block = Some(summary.text.clone());
            }
            if !profile_refs.is_empty() && summary.text.contains("## User Profile") {
                static_memory_refs.extend(profile_refs);
            }
            static_memory_refs.extend(summary.refs.into_iter().map(|source| {
                super::active_memory::UsedMemoryRef {
                    kind: "memory".to_string(),
                    id: source.id.to_string(),
                    source_type: source.memory_type,
                    scope: source.scope,
                    origin: "static_memory".to_string(),
                    role: "injected".to_string(),
                    preview: source.preview,
                    path: None,
                    line: None,
                    col: None,
                    heading_path: None,
                    block_id: None,
                    score: None,
                    confidence: None,
                    salience: None,
                }
            }));
        }

        let static_memory_manifest =
            crate::memory::context_manifest::StaticMemoryContextManifest::from_sources(
                memory_use_enabled && definition.config.memory.enabled,
                incognito,
                legacy_static_memory,
                core_memory_snapshot.as_ref(),
                rendered_agent_core.as_deref(),
                rendered_global_core.as_deref(),
                rendered_project_core.as_deref(),
                profile_snapshot.as_deref(),
                rendered_legacy_static_block.as_deref(),
                legacy_memory_selection
                    .as_ref()
                    .map_or(memory_entries.len(), |snapshot| snapshot.candidates.len()),
                context_pack
                    .as_ref()
                    .map_or(0, |pack| pack.source_digest.len()),
                &static_memory_refs,
                core_repository_enabled.then_some(&core_budget_status),
            );

        // A CoreMemorySnapshot is immutable for the session. Override the
        // freshly loaded AgentDefinition with that snapshot before rendering,
        // otherwise an on-disk edit could silently churn the stable prefix on
        // the next round even though diagnostics still report the old hash.
        let mut prompt_definition = definition.clone();
        if !memory_use_enabled {
            prompt_definition.config.memory.enabled = false;
        }
        if core_repository_enabled {
            prompt_definition.memory_md = agent_core_memory.map(str::to_owned);
            prompt_definition.global_memory_md = global_core_memory.map(str::to_owned);
        }
        let prompt = crate::system_prompt::build_with_resolved_session(
            &prompt_definition,
            Some(model),
            Some(provider),
            &memory_entries,
            &memory_budget,
            profile_snapshot.as_deref(),
            context_pack.as_ref(),
            project_auto_memory_index.as_deref(),
            agent_home.as_deref(),
            project.as_ref(),
            session_id,
            incognito,
            session_working_dir.as_deref(),
            channel_info,
            permission_mode,
            execution_mode,
            workflow_mode,
            None,
            None,
        );
        return SystemPromptBuild {
            prompt,
            static_memory_refs,
            static_memory_manifest,
            core_memory_snapshot,
            legacy_memory_selection,
        };
    }
    // Fallback: legacy prompt
    SystemPromptBuild {
        prompt: crate::system_prompt::build_legacy(Some(model), Some(provider), incognito),
        static_memory_refs: Vec::new(),
        static_memory_manifest:
            crate::memory::context_manifest::StaticMemoryContextManifest::default(),
        core_memory_snapshot: None,
        legacy_memory_selection: None,
    }
}

#[cfg(test)]
fn resolve_prompt_session_state(
    session_id: Option<&str>,
    session_db: Option<&crate::session::SessionDB>,
) -> (
    Option<crate::session::SessionMeta>,
    Option<crate::goal::GoalSnapshot>,
) {
    let session_meta = resolve_prompt_session_meta(session_id, session_db);
    let incognito = session_meta
        .as_ref()
        .map(|session| session.incognito)
        .unwrap_or(session_id.is_some() && session_db.is_some());
    let active_goal = if incognito {
        None
    } else {
        session_id.and_then(|sid| {
            session_db
                .and_then(|db| db.active_goal_for_session(sid).ok())
                .flatten()
        })
    };
    (session_meta, active_goal)
}

fn resolve_prompt_session_meta(
    session_id: Option<&str>,
    session_db: Option<&crate::session::SessionDB>,
) -> Option<crate::session::SessionMeta> {
    session_id.and_then(|sid| {
        session_db.and_then(|db| match db.get_session(sid) {
            Ok(meta) => meta,
            Err(error) => {
                crate::app_warn!(
                    "session",
                    "prompt_session_meta",
                    "bound prompt meta lookup for {} failed: {}",
                    sid,
                    error
                );
                None
            }
        })
    })
}

#[cfg(test)]
mod build_api_url_tests {
    use super::{
        build_api_url, clamp_reasoning_effort, is_complete_endpoint_url,
        resolve_prompt_session_state, route_legacy_memory_entries,
    };

    fn memory_entry(id: i64, content: &str) -> crate::memory::MemoryEntry {
        crate::memory::MemoryEntry {
            id,
            memory_type: crate::memory::MemoryType::User,
            scope: crate::memory::MemoryScope::Global,
            content: content.to_string(),
            tags: Vec::new(),
            source: "user".to_string(),
            source_session_id: None,
            pinned: false,
            created_at: "2026-08-10T00:00:00Z".to_string(),
            updated_at: "2026-08-10T00:00:00Z".to_string(),
            relevance_score: None,
            retrieval_evidence: None,
            attachment_path: None,
            attachment_mime: None,
        }
    }

    #[test]
    fn v1_selection_routes_full_fallback_to_dynamic_snapshot_without_static_duplicates() {
        let entries = vec![
            memory_entry(1, "prefers concise release notes"),
            memory_entry(2, "project uses deterministic migrations"),
        ];

        let (static_entries, snapshot) = route_legacy_memory_entries(entries, true, 5_000);
        let snapshot = snapshot.expect("V1 rollback snapshot");
        let fallback = snapshot.full_fallback.expect("full fallback");

        assert!(static_entries.is_empty());
        assert_eq!(snapshot.candidates.len(), 2);
        assert!(fallback.contains("prefers concise release notes"));
        assert!(fallback.contains("project uses deterministic migrations"));
        assert_eq!(snapshot.full_fallback_refs.len(), 2);
        assert!(snapshot
            .full_fallback_refs
            .iter()
            .all(|reference| reference.origin == "legacy_memory" && reference.role == "injected"));
    }

    #[test]
    fn static_legacy_mode_keeps_rows_out_of_dynamic_snapshot() {
        let entries = vec![memory_entry(1, "stable legacy memory")];

        let (static_entries, snapshot) = route_legacy_memory_entries(entries, false, 5_000);

        assert_eq!(static_entries.len(), 1);
        assert!(snapshot.is_none());
    }

    #[test]
    fn prompt_session_state_reads_bound_database_goal() {
        let dir = tempfile::tempdir().expect("temp session db dir");
        let db = std::sync::Arc::new(
            crate::session::SessionDB::open_ephemeral_for_test(&dir.path().join("sessions.db"))
                .expect("open isolated session db"),
        );
        crate::channel::ChannelDB::new(db.clone())
            .migrate()
            .expect("migrate channel tables");
        let session = db.create_session("ha-main").expect("create session");
        let goal = db
            .create_goal(crate::goal::CreateGoalInput {
                session_id: session.id.clone(),
                objective: "Bound database objective".to_string(),
                completion_criteria: "Bound database criterion".to_string(),
                domain: None,
                workflow_template_id: None,
                workflow_template_version: None,
                workflow_task_type: None,
                budget_token_limit: None,
                budget_time_limit_secs: None,
                budget_turn_limit: None,
            })
            .expect("create isolated goal");

        let (meta, active_goal) =
            resolve_prompt_session_state(Some(&session.id), Some(db.as_ref()));

        assert_eq!(meta.expect("bound session meta").id, session.id);
        assert_eq!(
            active_goal.expect("bound active goal").goal.id,
            goal.goal.id
        );
    }

    #[test]
    fn plain_host_appends_full_path() {
        assert_eq!(
            build_api_url("https://api.openai.com", "/v1/chat/completions"),
            "https://api.openai.com/v1/chat/completions"
        );
    }

    #[test]
    fn v1_suffix_strips_from_path() {
        assert_eq!(
            build_api_url("https://api.openai.com/v1", "/v1/chat/completions"),
            "https://api.openai.com/v1/chat/completions"
        );
    }

    #[test]
    fn trailing_slash_is_trimmed() {
        assert_eq!(
            build_api_url("https://api.openai.com/v1/", "/v1/chat/completions"),
            "https://api.openai.com/v1/chat/completions"
        );
    }

    #[test]
    fn full_endpoint_is_passthrough_for_matching_path() {
        assert_eq!(
            build_api_url(
                "https://aigc.sankuai.com/v1/openai/native/chat/completions",
                "/v1/chat/completions"
            ),
            "https://aigc.sankuai.com/v1/openai/native/chat/completions"
        );
        assert_eq!(
            build_api_url("https://host/custom/responses", "/v1/responses"),
            "https://host/custom/responses"
        );
        assert_eq!(
            build_api_url("https://host/proxy/messages", "/v1/messages"),
            "https://host/proxy/messages"
        );
    }

    #[test]
    fn full_endpoint_rebuilds_other_paths_from_parent_base() {
        assert_eq!(
            build_api_url("https://api.openai.com/v1/responses", "/v1/models"),
            "https://api.openai.com/v1/models"
        );
        assert_eq!(
            build_api_url(
                "https://api.openai.com/v1/responses",
                "/v1/chat/completions"
            ),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            build_api_url(
                "https://host/v1/openai/native/chat/completions",
                "/v1/models"
            ),
            "https://host/v1/openai/native/v1/models"
        );
    }

    #[test]
    fn complete_endpoint_detection_matches_supported_suffixes() {
        assert!(is_complete_endpoint_url(
            "https://gateway/v1/openai/native/chat/completions"
        ));
        assert!(is_complete_endpoint_url(
            "https://gateway/v1/openai/native/responses"
        ));
        assert!(is_complete_endpoint_url("https://gateway/v1/messages"));
        assert!(!is_complete_endpoint_url("https://gateway/v1"));
    }

    #[test]
    fn reasoning_effort_is_clamped_per_model_without_mutating_preference() {
        let cases = [
            ("gpt-5.6-sol", "minimal", Some("low")),
            ("gpt-5.6-sol", "max", Some("max")),
            ("kimi-k3", "medium", Some("low")),
            ("kimi-k3", "xhigh", Some("max")),
            ("claude-opus-5", "xhigh", Some("max")),
            ("claude-haiku-5-5", "minimal", Some("low")),
            ("claude-haiku-5-5", "xhigh", Some("xhigh")),
            ("claude-haiku-5-5", "max", Some("max")),
            ("claude-haiku-5-5", "none", None),
            ("claude-sonnet-4-6", "max", Some("xhigh")),
            ("gpt-5.1-codex-mini", "max", Some("high")),
            ("legacy-compatible", "max", Some("xhigh")),
            ("gpt-5.6-terra", "none", None),
        ];

        for (model, requested, expected) in cases {
            assert_eq!(
                clamp_reasoning_effort(model, requested).as_deref(),
                expected,
                "model={model}, requested={requested}"
            );
        }
    }
}

#[cfg(test)]
mod provider_effort_tests {
    use super::*;
    use crate::agent::LlmProvider;

    #[test]
    fn live_none_keeps_an_explicit_disabled_signal_after_normalization() {
        assert_eq!(
            normalize_live_reasoning_selection("none".to_string()),
            (None, true)
        );
        assert_eq!(
            normalize_live_reasoning_selection("medium".to_string()),
            (Some("medium".to_string()), false)
        );
    }

    #[test]
    fn fixed_turn_effort_preserves_the_disabled_sentinel() {
        assert_eq!(
            reasoning_selection_for_turn((None, true)).as_deref(),
            Some("none")
        );
        assert_eq!(
            reasoning_selection_for_turn((Some("medium".to_string()), false)).as_deref(),
            Some("medium")
        );
        assert_eq!(reasoning_selection_for_turn((None, false)), None);
    }

    #[test]
    fn gpt6_provider_efforts_are_exact_and_preserve_native_max() {
        for model in [
            "gpt-6.1-sol",
            "gpt-6.1-terra",
            "gpt-6-astra",
            "gpt-6-sol",
            "gpt-6-luna",
        ] {
            let codex = LlmProvider::Codex {
                access_token: "synthetic".into(),
                account_id: "fixture".into(),
                model: model.into(),
            };
            assert_eq!(
                provider_reasoning_effort(&codex, Some("max")).as_deref(),
                Some("max")
            );
            assert_eq!(
                provider_reasoning_effort(&codex, Some("none")).as_deref(),
                Some("low")
            );
            assert_eq!(provider_reasoning_effort(&codex, None), None);
            // New Responses rules must not leak to unimplemented Chat contracts.
            if model != "gpt-6-astra" {
                let chat = LlmProvider::OpenAIChat {
                    api_key: "synthetic".into(),
                    base_url: "https://api.openai.com".into(),
                    model: model.into(),
                };
                assert_eq!(
                    provider_reasoning_effort(&chat, Some("max")).as_deref(),
                    Some("xhigh")
                );
                assert_eq!(provider_reasoning_effort(&chat, Some("none")), None);
                assert_eq!(provider_reasoning_effort(&chat, None), None);
            }
            let direct = LlmProvider::OpenAIResponses {
                api_key: "synthetic".into(),
                base_url: "https://api.openai.com".into(),
                model: model.into(),
            };
            assert_eq!(provider_reasoning_effort(&direct, None), None);
            assert_eq!(
                provider_reasoning_effort(&direct, Some("none")).as_deref(),
                Some(
                    if matches!(model, "gpt-6.1-terra" | "gpt-6-sol" | "gpt-6-luna") {
                        "none"
                    } else {
                        "low"
                    }
                )
            );
            for base in [
                "https://api.openai.com",
                "https://relay.example",
                "http://api.openai.com",
                "https://api.openai.com:444",
                "https://api.openai.com.evil.example",
                "https://user@api.openai.com",
            ] {
                let direct = base == "https://api.openai.com";
                let provider = LlmProvider::OpenAIResponses {
                    api_key: "synthetic".into(),
                    base_url: base.into(),
                    model: model.into(),
                };
                assert_eq!(
                    provider_reasoning_effort(&provider, Some("max")).as_deref(),
                    Some(if direct { "max" } else { "xhigh" })
                );
            }
        }
        assert!(!is_direct_openai_gpt6(
            "https://api.openai.com",
            "gpt-6-sol-custom"
        ));
    }

    #[test]
    fn app_title_is_sent_to_trustedrouter_only() {
        let url = build_api_url("https://api.trustedrouter.com/v1", "/v1/chat/completions");
        assert_eq!(super::app_title_headers(&url)["x-title"], "Hope Agent");
        for url in [
            "https://openrouter.ai/api/v1/chat/completions",
            "https://api.trustedrouter.com.evil.test/v1/chat/completions",
            "http://api.trustedrouter.com/v1/chat/completions",
        ] {
            assert!(super::app_title_headers(url).is_empty());
        }
    }

    #[test]
    fn ark_kimi_k31_provider_rules_require_exact_endpoint_and_model() {
        let endpoint = "https://ark.cn-beijing.volces.com/api/v3";
        assert!(is_direct_volcengine_kimi_k3_1_pro(
            endpoint,
            "kimi-k3-1-pro-261024"
        ));
        assert!(is_direct_moonshot_kimi_k3_1_pro(
            "https://api.moonshot.ai/v1",
            "kimi-k3.1-pro"
        ));
        assert!(is_direct_moonshot_kimi_k3_1_pro(
            "https://api.moonshot.ai/v1",
            "kimi-k3.1-pro-highspeed"
        ));
        for (base_url, model) in [
            (
                "http://ark.cn-beijing.volces.com/api/v3",
                "kimi-k3-1-pro-261024",
            ),
            (
                "https://ark.cn-beijing.volces.com.evil.test/api/v3",
                "kimi-k3-1-pro-261024",
            ),
            ("https://relay.example/api/v3", "kimi-k3-1-pro-261024"),
            (endpoint, "kimi-k3-1-pro-custom"),
            ("https://api.moonshot.ai.evil.test/v1", "kimi-k3.1-pro"),
            (
                "https://api.moonshot.ai.evil.test/v1",
                "kimi-k3.1-pro-highspeed",
            ),
        ] {
            assert!(!is_direct_kimi_k3_1_pro(base_url, model));
        }

        for (base_url, model) in [
            (endpoint, "kimi-k3-1-pro-261024"),
            ("https://api.moonshot.ai/v1", "kimi-k3.1-pro"),
            ("https://api.moonshot.ai/v1", "kimi-k3.1-pro-highspeed"),
        ] {
            let provider = LlmProvider::OpenAIChat {
                api_key: "synthetic".into(),
                base_url: base_url.into(),
                model: model.into(),
            };
            for (effort, expected) in [
                ("minimal", Some("low")),
                ("low", Some("low")),
                ("medium", Some("low")),
                ("high", Some("high")),
                ("xhigh", Some("max")),
                ("max", Some("max")),
                ("none", None),
            ] {
                assert_eq!(
                    provider_reasoning_effort(&provider, Some(effort)).as_deref(),
                    expected
                );
            }
        }
    }

    #[test]
    fn ark_deepseek_v41_effort_requires_exact_endpoint_and_model() {
        let endpoint = "https://ark.cn-beijing.volces.com/api/v3";
        assert!(is_direct_volcengine_deepseek_v4_1_flash(
            endpoint,
            "deepseek-v4-1-flash-261017"
        ));
        for (base_url, model) in [
            (
                "http://ark.cn-beijing.volces.com/api/v3",
                "deepseek-v4-1-flash-261017",
            ),
            (
                "https://ark.cn-beijing.volces.com.evil.test/api/v3",
                "deepseek-v4-1-flash-261017",
            ),
            ("https://relay.example/api/v3", "deepseek-v4-1-flash-261017"),
            (endpoint, "deepseek-v4-1-flash-260910"),
        ] {
            assert!(!is_direct_volcengine_deepseek_v4_1_flash(base_url, model));
        }

        let provider = LlmProvider::OpenAIChat {
            api_key: "synthetic".into(),
            base_url: endpoint.into(),
            model: "deepseek-v4-1-flash-261017".into(),
        };
        for (effort, expected) in [
            ("none", "none"),
            ("minimal", "low"),
            ("low", "low"),
            ("medium", "high"),
            ("high", "high"),
            ("xhigh", "high"),
            ("max", "max"),
        ] {
            assert_eq!(
                provider_reasoning_effort(&provider, Some(effort)).as_deref(),
                Some(expected)
            );
        }
        assert_eq!(provider_reasoning_effort(&provider, None), None);
    }

    #[test]
    fn provider_round_effort_does_not_preclamp_direct_astra_max() {
        for chat in [false, true] {
            for direct in [false, true] {
                let base_url = if direct {
                    "https://api.openai.com"
                } else {
                    "https://relay.example"
                }
                .to_string();
                let provider = if chat {
                    LlmProvider::OpenAIChat {
                        api_key: "".into(),
                        base_url,
                        model: "gpt-6-astra".into(),
                    }
                } else {
                    LlmProvider::OpenAIResponses {
                        api_key: "".into(),
                        base_url,
                        model: "gpt-6-astra".into(),
                    }
                };
                assert_eq!(
                    provider_reasoning_effort(&provider, Some("max")).as_deref(),
                    Some(if direct { "max" } else { "xhigh" })
                );
                assert_eq!(
                    provider_reasoning_effort(&provider, Some("none")).as_deref(),
                    if direct { Some("low") } else { None }
                );
            }
        }
    }
    #[test]
    fn direct_deepseek_preserves_max_before_request_construction() {
        let provider = super::super::types::LlmProvider::OpenAIChat {
            api_key: "synthetic".into(),
            base_url: "https://api.deepseek.com".into(),
            model: "deepseek-flash".into(),
        };
        assert_eq!(
            provider_reasoning_effort(&provider, Some("max")).as_deref(),
            Some("max")
        );
        assert_eq!(
            provider_reasoning_effort(&provider, None).as_deref(),
            Some("none")
        );
    }
}
