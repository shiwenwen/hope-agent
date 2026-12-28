//! Decision engine — single entry point that consumes all rule layers and
//! returns a final [`super::Decision`].
//!
//! Priority (high → low):
//! 1. Plan Mode — overrides everything (even YOLO).
//! 2. YOLO (global / session) — bypasses approvals, but emits `app_warn!`
//!    audit logs for strict hits. Raw CDP, macOS background presses and
//!    foreground takeover still require explicit per-call approval.
//! 3. Protected paths / dangerous commands / external connector mutations —
//!    strict ask, no AllowAlways.
//! 4. AllowAlways accumulators (project / session / agent_home / global).
//! 5. Session mode preset:
//!    - Default → hardcoded edit-class + edit-command match + agent
//!      `custom_approval_tools` extras
//!    - Smart  → `_confidence` self-tag or `judge_model`
//! 6. Default fallback — Allow.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::judge::{self, JudgeVerdict};
use super::mode::{SandboxMode, SessionMode, SmartFallback, SmartModeConfig, SmartStrategy};
use super::rules::extract_path_arg;
use super::{AskReason, Decision};

/// Context passed to [`resolve`] for a tool call. Decoupled from
/// `ToolExecContext` so the engine has a stable, narrow contract.
#[derive(Debug)]
pub struct ResolveContext<'a> {
    /// The tool name being invoked.
    pub tool_name: &'a str,
    /// The tool_call args JSON.
    pub args: &'a Value,
    /// Per-session permission mode.
    pub session_mode: SessionMode,
    /// Per-session sandbox mode. Used only for soft approval relaxation after
    /// strict gates and AllowAlways have already been evaluated.
    pub sandbox_mode: SandboxMode,
    /// `true` if global YOLO is enabled in `AppConfig.permission.global_yolo`.
    pub global_yolo: bool,
    /// `true` if the session is currently in Plan Mode.
    pub plan_mode: bool,
    /// Plan mode's whitelist of allowed tools (only consumed when `plan_mode`).
    pub plan_mode_allowed_tools: &'a [String],
    /// Plan mode's "needs explicit ask before each call" list (only consumed
    /// when `plan_mode`). Default plan agent puts `exec` here so the engine
    /// still pops the approval dialog even though the tool is whitelisted.
    pub plan_mode_ask_tools: &'a [String],
    /// Agent-level "custom tool approval" toggle.
    pub agent_custom_approval_enabled: bool,
    /// Agent-level list of tool names to require approval for (Default mode only).
    pub agent_custom_approval_tools: &'a [String],
    /// Optional session ID used for in-memory session-scoped allowlist lookup.
    pub session_id: Option<&'a str>,
    /// Optional project ID used for project-scoped allowlist lookup.
    pub project_id: Option<&'a str>,
    /// Optional agent ID used for agent_home-scoped allowlist lookup.
    pub agent_id: Option<&'a str>,
    /// Default path used to resolve relative AllowAlways path matchers.
    pub default_path: Option<&'a str>,
    /// `true` if the tool is internal (per `ToolDefinition.internal`); these
    /// always bypass approval regardless of mode.
    pub is_internal_tool: bool,
    /// `true` only when `read_context_resource` names an immutable resource
    /// already bound to this exact session, turn, and agent principal. The
    /// execution adapter derives this from `ToolExecContext`; the handler
    /// repeats the scope check before dereferencing bytes.
    pub bound_context_resource_read: bool,
    /// Smart-mode configuration snapshot. Only consumed when
    /// `session_mode == Smart`. `None` = treat Smart like Default.
    pub smart_config: Option<&'a SmartModeConfig>,
    /// `true` when no human can approve this call (a scheduled/cron run). Only
    /// consumed by the Smart judge to calibrate for an unattended, pre-authorized
    /// task; it never relaxes strict gates or the fail-closed surface.
    pub unattended: bool,
    /// The user's pre-authorized task intent (the cron prompt), if any. Passed
    /// to the Smart judge so it can allow in-scope actions and deny out-of-scope
    /// / injected ones. `None` for interactive sessions (judge unchanged).
    pub task_intent: Option<&'a str>,
}

impl<'a> ResolveContext<'a> {
    /// Effective Smart strategy iff session is in Smart mode. `None` for
    /// every other mode — used to short-circuit Smart-only branches.
    fn active_smart_strategy(&self) -> Option<SmartStrategy> {
        if self.session_mode != SessionMode::Smart {
            return None;
        }
        Some(self.smart_config.map(|c| c.strategy).unwrap_or_default())
    }
}

/// Hardcoded edit-class tool names — these always require approval in
/// Default mode. Memoized as a slice rather than a HashSet for cheap matches.
///
/// `feishu_drive_download_media` writes arbitrary bytes to a local path the
/// model picks, so it must clear the same approval bar as `write` —
/// otherwise the protected-paths gate is the only line of defense and a
/// model could quietly overwrite ordinary workspace / home files in Default
/// mode without prompting.
const EDIT_TOOLS: &[&str] = &[
    "write",
    "edit",
    "apply_patch",
    crate::tool_defs::feishu_names::TOOL_DRIVE_DOWNLOAD_MEDIA,
];

fn is_edit_tool(name: &str) -> bool {
    EDIT_TOOLS.contains(&name)
}

/// Classify connector tools that mutate another system of record.
///
/// This is deliberately conservative for MCP/plugin tools: it requires both a
/// known connector-ish name and a mutating verb. Built-in Feishu tools are
/// exact-match because their names and effects are stable in this crate.
pub fn classify_external_connector_action(
    tool_name: &str,
    args: &Value,
) -> Option<(String, String)> {
    use crate::tool_defs::feishu_names as feishu;

    let exact = match tool_name {
        feishu::TOOL_DOCX_CREATE => Some(("feishu_docx", "create document")),
        feishu::TOOL_DOCX_APPEND_BLOCK => Some(("feishu_docx", "append document block")),
        feishu::TOOL_DOCX_UPDATE_BLOCK_TEXT => Some(("feishu_docx", "update document block")),
        feishu::TOOL_BITABLE_CREATE_RECORD => Some(("feishu_bitable", "create record")),
        feishu::TOOL_BITABLE_BATCH_UPDATE_RECORDS => {
            Some(("feishu_bitable", "batch update records"))
        }
        feishu::TOOL_DRIVE_UPLOAD_MEDIA => Some(("feishu_drive", "upload media")),
        feishu::TOOL_APPROVAL_CREATE_INSTANCE => {
            Some(("feishu_approval", "create approval instance"))
        }
        feishu::TOOL_APPROVAL_CANCEL_INSTANCE => {
            Some(("feishu_approval", "cancel approval instance"))
        }
        feishu::TOOL_APPROVAL_SUBSCRIBE => Some(("feishu_approval", "subscribe approval events")),
        feishu::TOOL_CALENDAR_CREATE_EVENT => Some(("feishu_calendar", "create calendar event")),
        feishu::TOOL_CALENDAR_UPDATE_EVENT => Some(("feishu_calendar", "update calendar event")),
        feishu::TOOL_CALENDAR_DELETE_EVENT => Some(("feishu_calendar", "delete calendar event")),
        feishu::TOOL_CALENDAR_ATTENDEES_CREATE => {
            Some(("feishu_calendar", "add calendar attendees"))
        }
        _ => None,
    };
    if let Some((connector, action)) = exact {
        return Some((connector.to_string(), action.to_string()));
    }

    classify_mcp_external_connector_action(tool_name, args)
}

fn classify_mcp_external_connector_action(
    tool_name: &str,
    args: &Value,
) -> Option<(String, String)> {
    if !tool_name.starts_with("mcp__") {
        return None;
    }
    let lower_name = tool_name.to_ascii_lowercase();
    let args_text = args.to_string().to_ascii_lowercase();
    let haystack = format!("{lower_name} {args_text}");
    let connector = connector_keyword(&haystack)?;
    let action = mutating_action_phrase(&haystack)?;
    Some((connector.to_string(), action.to_string()))
}

fn connector_keyword(text: &str) -> Option<&'static str> {
    const CONNECTORS: &[(&str, &[&str])] = &[
        ("gmail", &["gmail", "google_mail", "mail"]),
        (
            "google_calendar",
            &["google_calendar", "gcalendar", "calendar"],
        ),
        (
            "google_drive",
            &["google_drive", "gdrive", "drive", "docs", "document"],
        ),
        (
            "google_sheets",
            &["google_sheets", "gsheets", "sheets", "spreadsheet"],
        ),
        ("slack", &["slack"]),
        ("notion", &["notion"]),
        ("jira", &["jira"]),
        ("github", &["github"]),
        ("linear", &["linear"]),
        ("airtable", &["airtable"]),
        ("salesforce", &["salesforce"]),
        ("hubspot", &["hubspot"]),
        ("feishu", &["feishu", "lark"]),
    ];
    CONNECTORS
        .iter()
        .find(|(_, aliases)| aliases.iter().any(|alias| text.contains(alias)))
        .map(|(connector, _)| *connector)
}

fn mutating_action_phrase(text: &str) -> Option<&'static str> {
    const ACTIONS: &[(&str, &[&str])] = &[
        ("send message", &["send", "reply", "forward"]),
        (
            "create item",
            &["create", "insert", "add", "invite", "schedule"],
        ),
        (
            "update item",
            &[
                "update", "patch", "edit", "write", "append", "label", "assign",
            ],
        ),
        (
            "delete item",
            &[
                "delete", "remove", "trash", "archive", "unlabel", "unassign",
            ],
        ),
        (
            "share or publish",
            &["share", "publish", "export", "upload", "submit"],
        ),
        (
            "state transition",
            &["cancel", "resolve", "close", "reopen", "merge"],
        ),
    ];
    let tokens = normalized_tokens(text);
    ACTIONS
        .iter()
        .find(|(_, aliases)| {
            aliases
                .iter()
                .any(|alias| tokens.iter().any(|t| t == alias))
        })
        .map(|(action, _)| *action)
}

fn normalized_tokens(text: &str) -> Vec<&str> {
    text.split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect()
}

fn check_external_connector_action(ctx: &ResolveContext<'_>) -> Option<AskReason> {
    classify_external_connector_action(ctx.tool_name, ctx.args)
        .map(|(connector, action)| AskReason::ExternalConnectorAction { connector, action })
}

/// The single entry point. Returns a final [`Decision`] for one tool call.
pub fn resolve(ctx: &ResolveContext<'_>) -> Decision {
    // A typed resource mention grants read authority to one immutable byte
    // snapshot, not to a path or URL. Keep the call inside the single
    // permission-engine entrance for policy auditability, then classify a
    // verified binding as a deterministic read-only allow. Agent denied-tools
    // remain authoritative because execution visibility is checked before the
    // engine; the handler repeats the session/turn/principal check afterwards.
    if ctx.tool_name == crate::tool_defs::TOOL_READ_CONTEXT_RESOURCE
        && ctx.bound_context_resource_read
    {
        app_info!(
            "permission",
            "bound_context_resource_allow",
            "Allowed immutable context-resource read for session={} agent={}",
            ctx.session_id.unwrap_or("<none>"),
            ctx.agent_id.unwrap_or("<none>")
        );
        return Decision::Allow;
    }

    if ctx.plan_mode {
        let allowed = ctx
            .plan_mode_allowed_tools
            .iter()
            .any(|t| t == ctx.tool_name);
        if !allowed {
            return Decision::Deny {
                reason: format!(
                    "Plan Mode active — tool '{}' is not in the allowed list",
                    ctx.tool_name
                ),
            };
        }
        // Plan Mode is a *work mode* (it restricts which tools may run),
        // not an approval bypass. Whitelisted tools still go through the
        // protected-path / dangerous-command / ask_tools / edit-class
        // gates. YOLO is intentionally NOT consulted here — Plan > YOLO
        // per the priority matrix.
        if ctx.is_internal_tool {
            return Decision::Allow;
        }
        if let Some(reason) = check_protected_path(ctx) {
            return Decision::Ask { reason };
        }
        if let Some(reason) = check_dangerous_command(ctx) {
            return Decision::Ask { reason };
        }
        if let Some(reason) = check_mac_control_action(ctx) {
            return Decision::Ask { reason };
        }
        if let Some(reason) = check_external_connector_action(ctx) {
            return Decision::Ask { reason };
        }
        if ctx.plan_mode_ask_tools.iter().any(|t| t == ctx.tool_name) {
            return Decision::Ask {
                reason: AskReason::PlanModeAsk,
            };
        }
        if let Decision::Ask { reason } = resolve_soft_approval_layer(ctx) {
            return Decision::Ask { reason };
        }
        return Decision::Allow;
    }

    // Internal tools are framework helpers that the LLM uses to introspect
    // or coordinate; they never touch external IO and are exempt from
    // approval gates regardless of mode.
    if ctx.is_internal_tool {
        return Decision::Allow;
    }

    // Foreground takeover is a separate, explicit grant. Semantic presses
    // can submit forms or invoke destructive menus without any visible UI.
    if ctx.tool_name == crate::tool_defs::TOOL_MAC_CONTROL
        && crate::tool_defs::mac_explicit_approval(ctx.args)
    {
        if let Some(reason) = check_mac_control_action(ctx) {
            return Decision::Ask { reason };
        }
    }
    let yolo = ctx.global_yolo || ctx.session_mode == SessionMode::Yolo;
    if yolo {
        if let Some(reason) = check_protected_path(ctx) {
            log_yolo_warn(ctx, &reason);
        }
        if let Some(reason) = check_dangerous_command(ctx) {
            log_yolo_warn(ctx, &reason);
        }
        if let Some(reason) = check_mac_control_action(ctx) {
            log_yolo_warn(ctx, &reason);
        }
        if let Some(reason) = check_browser_evaluate(ctx) {
            log_yolo_warn(ctx, &reason);
        }
        if let Some(reason) = check_browser_raw_cdp(ctx) {
            // Raw CDP against the user's real Chrome is strict in every
            // mode (`AskReason::forbids_allow_always`): even YOLO forces a
            // fresh per-call prompt, mirroring the non-YOLO gate below.
            return Decision::Ask { reason };
        }
        if let Some(reason) = check_browser_chrome_access(ctx) {
            log_yolo_warn(ctx, &reason);
        }
        if let Some(reason) = check_browser_download_action(ctx) {
            log_yolo_warn(ctx, &reason);
        }
        if let Some(reason) = check_external_connector_action(ctx) {
            log_yolo_warn(ctx, &reason);
        }
        return Decision::Allow;
    }

    if let Some(reason) = check_protected_path(ctx) {
        return Decision::Ask { reason };
    }
    if let Some(reason) = check_dangerous_command(ctx) {
        return Decision::Ask { reason };
    }
    if let Some(reason) = check_mac_control_action(ctx).filter(AskReason::forbids_allow_always) {
        return Decision::Ask { reason };
    }
    // Raw CDP against the user's real Chrome is strict (see
    // `AskReason::forbids_allow_always`): a single AllowAlways rule or a
    // smart-mode self-confidence tag must never grant standing access to
    // arbitrary DevTools Protocol on the logged-in browser. Gate it here —
    // above the AllowAlways accumulator and the per-mode resolvers — so every
    // non-YOLO mode forces a fresh per-call prompt, mirroring protected paths.
    if let Some(reason) = check_browser_raw_cdp(ctx) {
        return Decision::Ask { reason };
    }
    if let Some(reason) = check_external_connector_action(ctx) {
        return Decision::Ask { reason };
    }
    if super::allowlist::allows_tool_call(
        ctx.tool_name,
        ctx.args,
        ctx.session_id,
        ctx.project_id,
        ctx.agent_id,
        ctx.default_path,
    ) {
        return Decision::Allow;
    }
    if let Some(reason) = check_mac_control_action(ctx) {
        return Decision::Ask { reason };
    }

    if sandbox_relaxed_allow(ctx) {
        return Decision::Allow;
    }

    match ctx.session_mode {
        SessionMode::Default => resolve_default_mode(ctx),
        SessionMode::Smart => resolve_smart_mode(ctx),
        // Defensive: YOLO is short-circuited above, but if a future refactor
        // skips that branch we must not panic in production — fall through
        // to Allow with a warn so the regression is visible in logs.
        SessionMode::Yolo => {
            app_warn!(
                "permission",
                "engine",
                "Reached fallthrough match arm for SessionMode::Yolo (tool '{}'); \
                 expected the YOLO short-circuit above to handle this — please report.",
                ctx.tool_name
            );
            Decision::Allow
        }
    }
}

fn sandbox_relaxed_allow(ctx: &ResolveContext<'_>) -> bool {
    if !ctx.sandbox_mode.relaxes_soft_approvals() {
        return false;
    }
    if ctx.tool_name == "exec" {
        return check_edit_command(ctx).is_some() && sandbox_exec_edit_targets_in_workspace(ctx);
    }
    false
}

fn sandbox_exec_edit_targets_in_workspace(ctx: &ResolveContext<'_>) -> bool {
    let Some(command) = ctx.args.get("command").and_then(|v| v.as_str()) else {
        return false;
    };
    let Some((workspace, cwd)) = sandbox_exec_workspace_scope(ctx) else {
        return false;
    };
    let tokens = shell_like_tokens(command);
    sandbox_exec_target_candidates(&tokens)
        .into_iter()
        .all(|target| sandbox_target_path_in_workspace(&target, &workspace, &cwd))
}

fn sandbox_exec_workspace_scope(ctx: &ResolveContext<'_>) -> Option<(PathBuf, PathBuf)> {
    let default_path = ctx.default_path.map(Path::new)?;
    let workspace = default_path.canonicalize().ok()?;
    let cwd = ctx
        .args
        .get("cwd")
        .and_then(|v| v.as_str())
        .map(|raw| {
            let expanded = super::rules::expand_tilde(raw);
            super::rules::resolve_path_with_default(&expanded, Some(default_path))
        })
        .unwrap_or_else(|| default_path.to_path_buf());
    let cwd = cwd.canonicalize().ok()?;
    if cwd.starts_with(&workspace) {
        Some((workspace, cwd))
    } else {
        None
    }
}

fn sandbox_target_path_in_workspace(
    target: &SandboxExecTarget,
    workspace: &Path,
    cwd: &Path,
) -> bool {
    match target {
        SandboxExecTarget::Dynamic => false,
        SandboxExecTarget::Path(path) => {
            let normalized = super::rules::normalize_lexical(path);
            let resolved = if let Some(rel) = container_workspace_relative(&normalized) {
                super::rules::normalize_lexical(&cwd.join(rel))
            } else {
                super::rules::resolve_path_with_default(&normalized, Some(cwd))
            };
            super::rules::path_starts_with(&resolved, workspace)
        }
    }
}

fn container_workspace_relative(path: &Path) -> Option<PathBuf> {
    let normalized = path.to_string_lossy().replace('\\', "/");
    if normalized == "/workspace" {
        return Some(PathBuf::new());
    }
    normalized.strip_prefix("/workspace/").map(PathBuf::from)
}

#[derive(Debug)]
enum SandboxExecTarget {
    Path(PathBuf),
    Dynamic,
}

fn sandbox_exec_target_candidates(tokens: &[String]) -> Vec<SandboxExecTarget> {
    let mut out = Vec::new();
    for (idx, token) in tokens.iter().enumerate() {
        for raw in path_candidate_strings_from_token(token) {
            push_sandbox_target(&mut out, raw);
        }
        if is_redirection_operator(token) {
            if let Some(next) = tokens.get(idx + 1) {
                push_sandbox_target(&mut out, next);
            }
        }
    }
    collect_bare_edit_operands(tokens, &mut out);
    out
}

fn push_sandbox_target(out: &mut Vec<SandboxExecTarget>, raw: &str) {
    let cleaned = clean_shell_path_token(raw);
    if cleaned.is_empty() || is_shell_operator(cleaned) {
        return;
    }
    if has_dynamic_shell_expansion(cleaned) {
        out.push(SandboxExecTarget::Dynamic);
    } else {
        out.push(SandboxExecTarget::Path(super::rules::normalize_lexical(
            &super::rules::expand_tilde(cleaned),
        )));
    }
}

fn path_candidate_strings_from_token(token: &str) -> Vec<&str> {
    let cleaned = clean_shell_path_token(token);
    if cleaned.is_empty() || is_shell_operator(cleaned) {
        return Vec::new();
    }

    let mut candidates = Vec::new();
    if looks_like_path_token(cleaned) {
        candidates.push(cleaned);
    }
    if let Some((_, value)) = cleaned.split_once('=') {
        let value = clean_shell_path_token(value);
        if looks_like_path_token(value) {
            candidates.push(value);
        }
    }
    if let Some(idx) = cleaned.find(['>', '<']) {
        let value = clean_shell_path_token(&cleaned[idx + 1..]);
        if !value.is_empty() {
            candidates.push(value);
        }
    }
    candidates
}

fn collect_bare_edit_operands(tokens: &[String], out: &mut Vec<SandboxExecTarget>) {
    for (idx, token) in tokens.iter().enumerate() {
        let command = clean_shell_command_token(token);
        if FILE_TARGET_COMMANDS.contains(&command) {
            collect_operands_until_separator(tokens, idx + 1, out);
        } else if command == "git" {
            if let Some(subcommand) = tokens.get(idx + 1).map(|s| clean_shell_command_token(s)) {
                if GIT_TARGET_SUBCOMMANDS.contains(&subcommand) {
                    collect_operands_until_separator(tokens, idx + 2, out);
                }
            }
        }
    }
}

fn collect_operands_until_separator(
    tokens: &[String],
    start: usize,
    out: &mut Vec<SandboxExecTarget>,
) {
    let mut idx = start;
    while let Some(token) = tokens.get(idx) {
        let cleaned = clean_shell_path_token(token);
        if is_command_separator(cleaned) {
            break;
        }
        if is_redirection_operator(cleaned) {
            if let Some(next) = tokens.get(idx + 1) {
                push_sandbox_target(out, next);
            }
            idx += 2;
            continue;
        }
        if !cleaned.is_empty() && !cleaned.starts_with('-') && !is_shell_operator(cleaned) {
            push_sandbox_target(out, cleaned);
        }
        idx += 1;
    }
}

const FILE_TARGET_COMMANDS: &[&str] = &[
    "touch", "mkdir", "rm", "rmdir", "mv", "cp", "ln", "truncate", "chmod", "chown", "chgrp",
    "vim", "vi", "nano", "emacs", "code", "tee",
];

const GIT_TARGET_SUBCOMMANDS: &[&str] = &["add", "rm", "mv"];

fn shell_like_tokens(command: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;

    for ch in command.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else if ch == '\\' && q != '\'' && !cfg!(windows) {
                    escaped = true;
                } else {
                    current.push(ch);
                }
            }
            None => {
                if ch == '\\' && !cfg!(windows) {
                    escaped = true;
                } else if ch == '\'' || ch == '"' {
                    quote = Some(ch);
                } else if ch.is_whitespace() {
                    push_shell_token(&mut tokens, &mut current);
                } else if matches!(ch, ';' | '|' | '&' | '>' | '<') {
                    push_shell_token(&mut tokens, &mut current);
                    tokens.push(ch.to_string());
                } else {
                    current.push(ch);
                }
            }
        }
    }
    push_shell_token(&mut tokens, &mut current);
    tokens
}

fn push_shell_token(tokens: &mut Vec<String>, current: &mut String) {
    if !current.is_empty() {
        tokens.push(std::mem::take(current));
    }
}

fn clean_shell_command_token(token: &str) -> &str {
    clean_shell_path_token(token)
        .rsplit('/')
        .next()
        .unwrap_or("")
}

fn clean_shell_path_token(token: &str) -> &str {
    token.trim_matches(|c: char| matches!(c, '(' | ')' | '{' | '}' | '[' | ']' | ',' | ';'))
}

fn looks_like_path_token(token: &str) -> bool {
    token.contains('/')
        || token.starts_with('~')
        || token.starts_with('.')
        || (cfg!(windows) && token.contains('\\'))
}

fn has_dynamic_shell_expansion(token: &str) -> bool {
    token.contains('$')
        || token.contains('`')
        || token.contains('*')
        || token.contains('?')
        || token.contains('[')
        || token.contains(']')
}

fn is_redirection_operator(token: &str) -> bool {
    matches!(token, ">" | "<")
}

fn is_command_separator(token: &str) -> bool {
    matches!(token, ";" | "|" | "&")
}

fn is_shell_operator(token: &str) -> bool {
    is_command_separator(token) || is_redirection_operator(token)
}

fn resolve_default_mode(ctx: &ResolveContext<'_>) -> Decision {
    // Shared core checks (also consumed by Smart mode).
    if let Decision::Ask { reason } = resolve_soft_approval_layer(ctx) {
        return Decision::Ask { reason };
    }

    // Default-only: agent's `custom_approval_tools` opt-in list. Smart mode
    // ignores this layer per the design — Smart users opted into LLM-driven
    // judgment, so manual per-tool flags would just be noise.
    if ctx.agent_custom_approval_enabled
        && ctx
            .agent_custom_approval_tools
            .iter()
            .any(|t| t == ctx.tool_name)
    {
        return Decision::Ask {
            reason: AskReason::AgentCustomList,
        };
    }

    Decision::Allow
}

fn resolve_edit_layer(ctx: &ResolveContext<'_>) -> Decision {
    if is_edit_tool(ctx.tool_name) {
        return Decision::Ask {
            reason: AskReason::EditTool,
        };
    }
    if ctx.tool_name == "exec" {
        if let Some(reason) = check_edit_command(ctx) {
            return Decision::Ask { reason };
        }
    }
    Decision::Allow
}

fn resolve_browser_control_approval_layer(ctx: &ResolveContext<'_>) -> Decision {
    if let Some(reason) = check_browser_evaluate(ctx) {
        return Decision::Ask { reason };
    }
    if let Some(reason) = check_browser_raw_cdp(ctx) {
        return Decision::Ask { reason };
    }
    if let Some(reason) = check_browser_chrome_access(ctx) {
        return Decision::Ask { reason };
    }
    if let Some(reason) = check_browser_download_action(ctx) {
        return Decision::Ask { reason };
    }
    Decision::Allow
}

fn resolve_soft_approval_layer(ctx: &ResolveContext<'_>) -> Decision {
    if let Some(reason) = check_cron_delete(ctx) {
        return Decision::Ask { reason };
    }
    if let Decision::Ask { reason } = resolve_edit_layer(ctx) {
        return Decision::Ask { reason };
    }
    if let Decision::Ask { reason } = resolve_browser_control_approval_layer(ctx) {
        return Decision::Ask { reason };
    }
    Decision::Allow
}

/// `manage_cron action=delete` gate (non-strict). `manage_cron` is an internal
/// tool and therefore approval-exempt at the outer dispatch gate, but deleting a
/// user's scheduled task is a consequential, irreversible mutation — so the
/// delete branch alone takes one explicit trip through the engine (the caller
/// passes `is_internal=false` for it). Living in the soft-approval layer (shared
/// by Default / Smart / Plan, reached only after the YOLO short-circuit and the
/// AllowAlways accumulator) gives the OQ6 semantics for free: Default prompts,
/// Smart defers to the judge model, YOLO / global-YOLO / AllowAlways bypass, and
/// an unattended surface fail-closes downstream. Every other `manage_cron`
/// action keeps the internal-tool exemption and never reaches here.
fn check_cron_delete(ctx: &ResolveContext<'_>) -> Option<AskReason> {
    if ctx.tool_name != crate::tool_defs::TOOL_MANAGE_CRON {
        return None;
    }
    let is_delete = ctx
        .args
        .get("action")
        .and_then(|v| v.as_str())
        .map(|a| a == "delete")
        .unwrap_or(false);
    is_delete.then_some(AskReason::CronDelete)
}

/// Sync Smart-mode resolver. Performs the cheap (no-LLM) checks:
///
/// 1. If the model self-tagged this call with `_confidence: "high"` AND the
///    active strategy honors the tag (`SelfConfidence` / `Both`), allow.
/// 2. Otherwise, fall through to the soft approval floor (shared with Default,
///    minus `custom_approval_tools` — Smart users opted into LLM judgment,
///    not a manual checklist). The async wrapper [`resolve_async`] then
///    optionally upgrades that `Ask` to `Allow` / `Deny` via the judge.
fn resolve_smart_mode(ctx: &ResolveContext<'_>) -> Decision {
    if let Some(SmartStrategy::SelfConfidence | SmartStrategy::Both) = ctx.active_smart_strategy() {
        if has_self_confidence_high(ctx.args) {
            return Decision::Allow;
        }
    }
    // Deterministic loosening (independent of strategy): a re-edit of a file
    // already touched earlier in this session — the user consented to it once,
    // so don't re-prompt. A file's FIRST edit (even inside the working
    // directory) still goes through model judgment / judge below; the prompt
    // steers the model to self-tag routine in-workspace edits as high-confidence
    // and withhold the tag for risky ones. Protected paths and dangerous
    // commands were already filtered out above.
    if smart_edit_already_session_touched(ctx) {
        return Decision::Allow;
    }
    resolve_soft_approval_layer(ctx)
}

/// Smart mode: `true` when this is a `write` / `edit` / `apply_patch` call whose
/// every target path was already edited earlier in this session (tracked by
/// [`super::session_edits`]). The working directory grants no deterministic
/// bypass on its own — in-workspace first edits are judged like any other.
fn smart_edit_already_session_touched(ctx: &ResolveContext<'_>) -> bool {
    let Some(session_id) = ctx.session_id else {
        return false;
    };
    let targets = super::rules::resolved_edit_target_paths(
        ctx.tool_name,
        ctx.args,
        ctx.default_path.map(std::path::Path::new),
    );
    if targets.is_empty() {
        return false;
    }
    targets
        .iter()
        .all(|p| super::session_edits::contains(session_id, p.as_path()))
}

fn has_self_confidence_high(args: &Value) -> bool {
    args.get("_confidence")
        .and_then(|v| v.as_str())
        .map(|s| s.eq_ignore_ascii_case("high"))
        .unwrap_or(false)
}

/// Async entry point — runs [`resolve`] first, then optionally upgrades a
/// non-strict `Ask` to `Allow` / `Deny` by consulting the Smart-mode judge
/// model. Sync callers (tests, simple consumers) can keep using [`resolve`];
/// the live tool dispatch path goes through this so Smart mode can do its
/// LLM round trip.
///
/// Smart override is only attempted when ALL of the following hold:
///
/// 1. Sync result is `Decision::Ask`
/// 2. `ctx.session_mode == SessionMode::Smart`
/// 3. The active strategy includes the judge model
///    (`SmartStrategy ∈ { JudgeModel, Both }`)
/// 4. `JudgeModelConfig` is configured
/// 5. The ask reason is not strict (protected path / dangerous command stay
///    user-confirmed even under Smart)
///
/// Judge timeout / failure / malformed reply → fall back per
/// [`SmartFallback`]:
/// - `Default` → keep the sync `Ask` decision
/// - `Ask` → keep `Ask` (explicit no-op)
/// - `Allow` → upgrade to `Allow` (most permissive)
pub async fn resolve_async(ctx: &ResolveContext<'_>) -> Decision {
    let sync_decision = resolve(ctx);

    let Decision::Ask { reason } = &sync_decision else {
        return sync_decision;
    };
    if reason.forbids_allow_always() {
        return sync_decision;
    }
    if !matches!(
        ctx.active_smart_strategy(),
        Some(SmartStrategy::JudgeModel | SmartStrategy::Both)
    ) {
        return sync_decision;
    }
    let Some(smart_cfg) = ctx.smart_config else {
        return sync_decision;
    };
    let Some(judge_cfg) = &smart_cfg.judge_model else {
        return sync_decision;
    };

    let judge_ctx = judge::JudgeContext {
        session_id: ctx.session_id,
        unattended: ctx.unattended,
        task_intent: ctx.task_intent,
    };
    match judge::judge(judge_cfg, ctx.tool_name, ctx.args, judge_ctx).await {
        Some(verdict) => match verdict.decision {
            JudgeVerdict::Allow => Decision::Allow,
            JudgeVerdict::Deny => Decision::Deny {
                reason: format!("Smart judge denied: {}", verdict.reason),
            },
            JudgeVerdict::Ask => Decision::Ask {
                reason: AskReason::SmartJudge {
                    rationale: verdict.reason,
                },
            },
        },
        None => match smart_cfg.fallback {
            SmartFallback::Default | SmartFallback::Ask => sync_decision,
            SmartFallback::Allow => Decision::Allow,
        },
    }
}

fn check_protected_path(ctx: &ResolveContext<'_>) -> Option<AskReason> {
    use super::rules::resolve_path_with_default;
    let patterns = super::protected_paths::current_patterns();
    let default_path = ctx.default_path.map(std::path::Path::new);

    // Standard arg-level path (read/write/edit/ls/grep/find — and the cwd of
    // exec/process/apply_patch). Lex-normalize after expand_tilde so a
    // traversal-laden literal like `~/Documents/../.ssh/id_rsa` collapses to
    // `~/.ssh/id_rsa` before the prefix matcher runs — otherwise the prefix
    // mismatch ("…/Documents/../…" vs "…/.ssh") silently slips past.
    if let Some(path) = extract_path_arg(ctx.tool_name, ctx.args) {
        let normalized = resolve_path_with_default(&path, default_path);
        if let Some(matched) = super::protected_paths::matches(&normalized, &patterns) {
            return Some(AskReason::ProtectedPath {
                matched_path: matched,
            });
        }
    }

    // `exec` ships protected paths inside its command text (e.g.
    // `cat ~/.ssh/id_rsa`, `grep secret .env`). Cwd alone misses these,
    // so scan whitespace-separated tokens that look path-ish and feed each
    // through the same matcher.
    if ctx.tool_name == "exec" {
        if let Some(cmd) = ctx.args.get("command").and_then(|v| v.as_str()) {
            for token in path_like_tokens_in_command(cmd) {
                let normalized = resolve_path_with_default(&token, default_path);
                if let Some(matched) = super::protected_paths::matches(&normalized, &patterns) {
                    return Some(AskReason::ProtectedPath {
                        matched_path: matched,
                    });
                }
            }
        }
    }

    // `apply_patch` operates on multiple paths declared inside its patch
    // body. The format is fixed (`*** Add|Delete|Update File: <path>`), so
    // pull each declared path and check it against the protected list.
    if ctx.tool_name == "apply_patch" {
        if let Some(patch) = ctx.args.get("input").and_then(|v| v.as_str()) {
            for path in super::rules::paths_in_patch_directives(patch) {
                let normalized = resolve_path_with_default(&path, default_path);
                if let Some(matched) = super::protected_paths::matches(&normalized, &patterns) {
                    return Some(AskReason::ProtectedPath {
                        matched_path: matched,
                    });
                }
            }
        }
    }

    None
}

/// Pull every shell token from `command` that "looks like a path" so the
/// protected-path matcher can scan command-line targets, not just `cwd`.
///
/// Heuristic — coarse on purpose:
/// - whitespace-split (no shell-grammar parsing — we'd rather over-flag than
///   silently miss a target hidden behind quoting)
/// - trim a single layer of matching `'`/`"` quotes
/// - keep tokens that contain a path separator, lead with `~`/`.`, OR carry
///   a dot anywhere. The dot is the catch-all so bare filenames like
///   `secret.pem`, `private.key`, `credentials.json` reach the leaf-glob
///   patterns (`*.pem`, `*.key`, `*credential*`) in `DEFAULT_PROTECTED_PATHS`
///   instead of getting filtered out before the matcher ever sees them.
fn path_like_tokens_in_command(command: &str) -> Vec<std::path::PathBuf> {
    use crate::permission::rules::{expand_tilde, normalize_lexical};
    command
        .split_whitespace()
        .map(|tok| {
            let bytes = tok.as_bytes();
            if bytes.len() >= 2 {
                let first = bytes[0];
                let last = bytes[bytes.len() - 1];
                if (first == b'\'' || first == b'"') && first == last {
                    return &tok[1..tok.len() - 1];
                }
            }
            tok
        })
        .filter(|tok| {
            tok.contains('/')
                || tok.starts_with('~')
                || tok.starts_with('.')
                || tok.contains('.')
                || (cfg!(windows) && tok.contains('\\'))
        })
        .map(|tok| normalize_lexical(&expand_tilde(tok)))
        .collect()
}

fn check_dangerous_command(ctx: &ResolveContext<'_>) -> Option<AskReason> {
    if ctx.tool_name != "exec" {
        return None;
    }
    let cmd = ctx.args.get("command").and_then(|v| v.as_str())?;
    let patterns = super::dangerous_commands::current_patterns();
    let matched = super::dangerous_commands::matches(cmd, &patterns)?;
    Some(AskReason::DangerousCommand {
        matched_pattern: matched,
    })
}

fn check_edit_command(ctx: &ResolveContext<'_>) -> Option<AskReason> {
    let cmd = ctx.args.get("command").and_then(|v| v.as_str())?;
    let patterns = super::edit_commands::current_patterns();
    let matched = super::edit_commands::matches(cmd, &patterns)?;
    Some(AskReason::EditCommand {
        matched_pattern: matched,
    })
}

fn check_browser_evaluate(ctx: &ResolveContext<'_>) -> Option<AskReason> {
    if ctx.tool_name != crate::tool_defs::TOOL_BROWSER {
        return None;
    }
    let action = json_string_or_text(ctx.args.get("action"))?;
    let op = json_string_or_text(ctx.args.get("op"))?;
    if action != "control" || op != "evaluate" {
        return None;
    }
    let script = ctx
        .args
        .get("expression")
        .or_else(|| ctx.args.get("script"))
        .and_then(|v| json_string_or_text(Some(v)))?;
    let trimmed = script.trim();
    let preview = if trimmed.chars().count() <= 280 {
        trimmed.to_string()
    } else {
        let head: String = trimmed.chars().take(277).collect();
        format!("{head}...")
    };
    Some(AskReason::BrowserEvaluate {
        script_preview: preview,
    })
}

fn check_browser_raw_cdp(ctx: &ResolveContext<'_>) -> Option<AskReason> {
    if ctx.tool_name != crate::tool_defs::TOOL_BROWSER {
        return None;
    }
    let action = json_string_or_text(ctx.args.get("action"))?;
    let op = json_string_or_text(ctx.args.get("op"))?;
    if action != "control" || op != "raw_cdp" {
        return None;
    }
    let method = ctx
        .args
        .get("method")
        .and_then(|v| json_string_or_text(Some(v)))?;
    // Honor the kill switch: when browser.extension.allowRawCdp = false, raw CDP
    // is hard-disabled at the execution layer (`control_raw_cdp` rejects with a
    // clear "disabled by configuration" error). Don't surface a strict approval
    // prompt for a call that can never run — skip this gate and let the
    // execution layer reject it. (Defaults to enabled when unset.)
    let allow_raw_cdp = crate::config::cached_config()
        .browser
        .as_ref()
        .and_then(|b| b.extension.as_ref())
        .map_or(true, |ext| ext.allow_raw_cdp());
    if !allow_raw_cdp {
        return None;
    }
    Some(AskReason::BrowserRawCdp {
        method: method.to_string(),
    })
}

fn check_browser_chrome_access(ctx: &ResolveContext<'_>) -> Option<AskReason> {
    if ctx.tool_name != crate::tool_defs::TOOL_BROWSER {
        return None;
    }
    let action = json_string_or_text(ctx.args.get("action"))?;
    match action {
        "tabs" => {
            let op = json_string_or_text(ctx.args.get("op"))?;
            let label = match op {
                "open_user_tabs" => "list real Chrome tabs".to_string(),
                "claim" => {
                    let target = ctx
                        .args
                        .get("target_id")
                        .or_else(|| ctx.args.get("page_id"))
                        .and_then(|v| json_string_or_text(Some(v)));
                    target
                        .map(|target| format!("claim real Chrome tab {target}"))
                        .unwrap_or_else(|| "claim real Chrome tab".to_string())
                }
                "select" => {
                    // Heuristic: a numeric target_id is an extension/real-Chrome
                    // tab id (parse_tab_id requires i64); CDP target ids are hex
                    // and fail to parse, so they need no real-Chrome approval.
                    // This couples the gate to the id format — if extension tab
                    // ids ever become non-numeric, revisit so select still
                    // prompts for real Chrome access.
                    let target = ctx
                        .args
                        .get("target_id")
                        .or_else(|| ctx.args.get("page_id"))
                        .and_then(|v| json_string_or_text(Some(v)));
                    let target = target?;
                    if target.parse::<i64>().is_err() {
                        return None;
                    }
                    format!("select or control real Chrome tab {target}")
                }
                _ => return None,
            };
            Some(AskReason::BrowserChromeAccess { action: label })
        }
        "observe" => {
            let kind = ctx
                .args
                .get("kind")
                .and_then(|v| json_string_or_text(Some(v)))
                .unwrap_or("console");
            if matches!(kind, "downloads" | "download") {
                Some(AskReason::BrowserChromeAccess {
                    action: "read Chrome download activity".to_string(),
                })
            } else {
                None
            }
        }
        _ => None,
    }
}

fn check_browser_download_action(ctx: &ResolveContext<'_>) -> Option<AskReason> {
    if ctx.tool_name != crate::tool_defs::TOOL_BROWSER {
        return None;
    }
    let action = json_string_or_text(ctx.args.get("action"))?;
    let op = json_string_or_text(ctx.args.get("op"))?;
    if action != "control" || op != "download_cancel" {
        return None;
    }
    let download_id = ctx
        .args
        .get("download_id")
        .or_else(|| ctx.args.get("downloadId"))
        .or_else(|| ctx.args.get("id"))
        .and_then(|v| {
            v.as_i64()
                .or_else(|| json_string_or_text(Some(v)).and_then(|s| s.parse::<i64>().ok()))
        });
    let action = match download_id {
        Some(id) => format!("cancel download {id}"),
        None => "cancel download".to_string(),
    };
    Some(AskReason::BrowserDownloadAction { action })
}

fn json_string_or_text(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(|v| {
            v.as_str()
                .or_else(|| v.get("text").and_then(|text| text.as_str()))
        })
        .filter(|s| !s.is_empty())
}

fn check_mac_control_action(ctx: &ResolveContext<'_>) -> Option<AskReason> {
    if ctx.tool_name != crate::tool_defs::TOOL_MAC_CONTROL {
        return None;
    }
    let action = ctx.args.get("action").and_then(|v| v.as_str())?;
    let op = ctx.args.get("op").and_then(|v| v.as_str());
    if let Some(label) = mac_control_dangerous_label(action, op, ctx.args) {
        return Some(AskReason::MacControlDangerousAction {
            action: label.to_string(),
        });
    }
    if crate::tool_defs::mac_explicit_approval(ctx.args) {
        let prefix = if action == "background" {
            ""
        } else {
            "foreground."
        };
        return Some(AskReason::MacControlDangerousAction {
            action: format!("{prefix}{action}.{}", op.unwrap_or("click")),
        });
    }
    let label = match (action, op) {
        ("apps", Some("activate")) => "apps.activate",
        ("apps", Some("launch")) => "apps.launch",
        ("dock", Some("launch")) => "dock.launch",
        ("dock", Some("hide")) => "dock.hide",
        ("dock", Some("show")) => "dock.show",
        ("dock", Some("menu")) => "dock.menu",
        ("dock", Some("select_menu")) => "dock.select_menu",
        ("spaces", Some("switch")) => "spaces.switch",
        ("spaces", Some("move_window")) => "spaces.move_window",
        ("windows", Some("focus")) => "windows.focus",
        ("windows", Some("move")) => "windows.move",
        ("windows", Some("resize")) => "windows.resize",
        ("windows", Some("minimize")) => "windows.minimize",
        ("background", Some("set_value")) => "background.set_value",
        ("background", Some("scroll")) => "background.scroll",
        ("act", Some("click")) => "act.click",
        ("act", Some("click_point")) => "act.click_point",
        ("act", Some("move_cursor")) => "act.move_cursor",
        ("act", Some("perform_action")) => "act.perform_action",
        ("act", Some("double_click")) => "act.double_click",
        ("act", Some("right_click")) => "act.right_click",
        ("act", Some("type")) => "act.type",
        ("act", Some("paste")) => "act.paste",
        ("act", Some("set_value")) => "act.set_value",
        ("act", Some("hotkey")) => "act.hotkey",
        ("act", Some("press")) => "act.press",
        ("act", Some("scroll")) => "act.scroll",
        ("act", Some("drag")) => "act.drag",
        ("act", Some("swipe")) => "act.swipe",
        ("act", None) => "act.click",
        ("dialog", Some("click")) => "dialog.click",
        ("dialog", Some("input")) => "dialog.input",
        ("dialog", Some("file")) => "dialog.file",
        ("dialog", Some("dismiss")) => "dialog.dismiss",
        ("menu", Some("click")) => "menu.click",
        ("clipboard", Some("get")) => "clipboard.get",
        ("clipboard", Some("set")) => "clipboard.set",
        ("clipboard", Some("clear")) => "clipboard.clear",
        ("clipboard", None) => "clipboard.get",
        _ => return None,
    };
    Some(AskReason::MacControlAction {
        action: label.to_string(),
    })
}

fn mac_control_dangerous_label(
    action: &str,
    op: Option<&str>,
    args: &Value,
) -> Option<&'static str> {
    match (action, op) {
        ("apps", Some("quit")) => Some("apps.quit"),
        ("windows", Some("close")) => Some("windows.close"),
        ("dialog", Some("accept")) => Some("dialog.accept"),
        ("dialog", Some("click")) if mac_control_dialog_button_is_dangerous(args) => {
            Some("dialog.click.dangerous")
        }
        ("dialog", Some("file")) if mac_control_dialog_button_is_dangerous(args) => {
            Some("dialog.file.dangerous")
        }
        ("act", Some("perform_action")) if mac_control_ax_action_is_dangerous(args) => {
            Some("act.perform_action.confirm")
        }
        ("menu", Some("click")) if mac_control_menu_path_is_dangerous(args) => {
            Some("menu.click.dangerous")
        }
        ("dock", Some("select_menu")) if mac_control_dock_menu_selection_is_dangerous(args) => {
            Some("dock.select_menu.dangerous")
        }
        _ => None,
    }
}

fn mac_control_ax_action_is_dangerous(args: &Value) -> bool {
    args.get("axAction")
        .and_then(|value| value.as_str())
        .and_then(crate::tool_defs::normalize_perform_ax_action)
        .is_some_and(|action| action == "AXConfirm")
}

fn mac_control_menu_path_is_dangerous(args: &Value) -> bool {
    let Some(path) = args.get("path").and_then(|value| value.as_array()) else {
        return false;
    };
    path.iter()
        .filter_map(|value| value.as_str())
        .any(mac_control_text_is_dangerous)
}

fn mac_control_dialog_button_is_dangerous(args: &Value) -> bool {
    ["buttonText", "button", "selectButton", "select"]
        .iter()
        .filter_map(|key| args.get(*key).and_then(|value| value.as_str()))
        .any(mac_control_text_is_dangerous)
}

fn mac_control_dock_menu_selection_is_dangerous(args: &Value) -> bool {
    if args
        .get("menuItem")
        .and_then(|value| value.as_str())
        .is_some_and(mac_control_text_is_dangerous)
    {
        return true;
    }

    args.get("menuIndex").is_some() && args.get("menuItem").is_none()
}

fn mac_control_text_is_dangerous(value: &str) -> bool {
    let value = value.to_ascii_lowercase();
    [
        "delete",
        "move to trash",
        "empty trash",
        "erase",
        "reset",
        "quit",
        "force quit",
        "remove",
        "discard",
        "don't save",
        "dont save",
        "删除",
        "移到废纸篓",
        "清倒废纸篓",
        "抹掉",
        "重置",
        "退出",
        "强制退出",
        "移除",
        "不保存",
    ]
    .iter()
    .any(|pattern| value.contains(pattern))
}

fn log_yolo_warn(ctx: &ResolveContext<'_>, reason: &AskReason) {
    use AskReason::*;
    let detail = match reason {
        ProtectedPath { matched_path } => format!("protected path '{matched_path}'"),
        DangerousCommand { matched_pattern } => format!("dangerous command '{matched_pattern}'"),
        EditCommand { matched_pattern } => format!("edit command '{matched_pattern}'"),
        EditTool => "edit-class tool".to_string(),
        AgentCustomList => "agent custom approval".to_string(),
        SmartJudge { rationale } => format!("smart judge: {rationale}"),
        BrowserEvaluate { script_preview } => {
            format!("browser control.evaluate JavaScript '{}'", script_preview)
        }
        BrowserRawCdp { method } => format!("browser raw CDP method '{method}'"),
        BrowserChromeAccess { action } => format!("real Chrome access '{action}'"),
        BrowserDownloadAction { action } => format!("browser download action '{action}'"),
        MacControlAction { action } => format!("macOS control action '{action}'"),
        MacControlDangerousAction { action } => {
            format!("dangerous macOS control action '{action}'")
        }
        ExternalConnectorAction { connector, action } => {
            format!("external connector action '{connector}: {action}'")
        }
        PlanModeAsk => "plan-mode ask_tools".to_string(),
        CronDelete => "cron delete".to_string(),
    };
    app_warn!(
        "permission",
        "yolo_bypass",
        "YOLO mode bypassed approval for tool '{}' ({})",
        ctx.tool_name,
        detail
    );
}

#[cfg(test)]
mod tests {
    use super::super::mode::JudgeModelConfig;
    use super::*;
    use serde_json::json;

    fn ctx<'a>(
        tool: &'a str,
        args: &'a Value,
        mode: SessionMode,
        plan_tools: &'a Vec<String>,
        custom_tools: &'a Vec<String>,
    ) -> ResolveContext<'a> {
        ResolveContext {
            tool_name: tool,
            args,
            session_mode: mode,
            sandbox_mode: SandboxMode::Off,
            global_yolo: false,
            plan_mode: false,
            plan_mode_allowed_tools: plan_tools,
            plan_mode_ask_tools: &[],
            agent_custom_approval_enabled: false,
            agent_custom_approval_tools: custom_tools,
            session_id: None,
            project_id: None,
            agent_id: None,
            default_path: Some("/tmp/project"),
            is_internal_tool: false,
            bound_context_resource_read: false,
            smart_config: None,
            unattended: false,
            task_intent: None,
        }
    }

    #[test]
    fn write_tool_default_asks() {
        let args = json!({"path": "/tmp/foo"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("write", &args, SessionMode::Default, &plan, &custom);
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::EditTool
            }
        ));
    }

    #[test]
    fn bound_context_resource_read_is_deterministically_allowed_in_plan_mode() {
        let args = json!({"resource_ref": "ctxref-1"});
        let plan: Vec<String> = vec![];
        let custom = vec![crate::tool_defs::TOOL_READ_CONTEXT_RESOURCE.to_string()];
        let mut c = ctx(
            crate::tool_defs::TOOL_READ_CONTEXT_RESOURCE,
            &args,
            SessionMode::Default,
            &plan,
            &custom,
        );
        c.plan_mode = true;
        c.agent_custom_approval_enabled = true;
        c.bound_context_resource_read = true;
        c.session_id = Some("session-1");
        c.agent_id = Some("agent-1");

        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn unbound_context_resource_read_does_not_bypass_plan_policy() {
        let args = json!({"resource_ref": "copied-or-stale-ref"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx(
            crate::tool_defs::TOOL_READ_CONTEXT_RESOURCE,
            &args,
            SessionMode::Default,
            &plan,
            &custom,
        );
        c.plan_mode = true;

        assert!(matches!(resolve(&c), Decision::Deny { .. }));
    }

    #[test]
    fn read_tool_default_allows() {
        let args = json!({"path": "/tmp/foo"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("read", &args, SessionMode::Default, &plan, &custom);
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn yolo_overrides_edit_tool() {
        let args = json!({"path": "/tmp/foo"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("write", &args, SessionMode::Yolo, &plan, &custom);
        c.global_yolo = false;
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn cron_delete_default_asks() {
        // OQ6: `manage_cron action=delete` re-enters the engine with
        // is_internal=false and must prompt in Default mode via the non-strict
        // CronDelete reason.
        let args = json!({"action": "delete", "id": "job-1"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx(
            crate::tool_defs::TOOL_MANAGE_CRON,
            &args,
            SessionMode::Default,
            &plan,
            &custom,
        );
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::CronDelete
            }
        ));
    }

    #[test]
    fn cron_non_delete_action_allows() {
        // Only `action=delete` gates; every other manage_cron action keeps the
        // internal-tool exemption and runs approval-free.
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        for action in ["create", "update", "list", "pause", "resume", "run_now"] {
            let args = json!({ "action": action, "id": "job-1" });
            let c = ctx(
                crate::tool_defs::TOOL_MANAGE_CRON,
                &args,
                SessionMode::Default,
                &plan,
                &custom,
            );
            assert_eq!(resolve(&c), Decision::Allow, "action {action} should allow");
        }
    }

    #[test]
    fn cron_delete_yolo_allows() {
        // YOLO bypasses the (non-strict) CronDelete prompt.
        let args = json!({"action": "delete", "id": "job-1"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx(
            crate::tool_defs::TOOL_MANAGE_CRON,
            &args,
            SessionMode::Yolo,
            &plan,
            &custom,
        );
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn cron_delete_is_not_strict() {
        // Non-strict by design: AllowAlways / YOLO may bypass and Smart may
        // self-decide — the opposite of the exfil-class strict reasons.
        assert!(!AskReason::CronDelete.forbids_allow_always());
    }

    #[test]
    fn delete_action_on_other_tool_unaffected() {
        // The gate keys on tool name, not a generic `action=delete` arg.
        let args = json!({"action": "delete", "path": "/tmp/foo"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("read", &args, SessionMode::Default, &plan, &custom);
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn plan_mode_denies_unlisted_tool() {
        let args = json!({});
        let plan: Vec<String> = vec!["read".into(), "submit_plan".into()];
        let custom: Vec<String> = vec![];
        let mut c = ctx("write", &args, SessionMode::Default, &plan, &custom);
        c.plan_mode = true;
        assert!(matches!(resolve(&c), Decision::Deny { .. }));
    }

    #[test]
    fn plan_mode_allows_listed_tool() {
        let args = json!({});
        let plan: Vec<String> = vec!["read".into()];
        let custom: Vec<String> = vec![];
        let mut c = ctx("read", &args, SessionMode::Default, &plan, &custom);
        c.plan_mode = true;
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn plan_overrides_yolo() {
        let args = json!({});
        let plan: Vec<String> = vec!["read".into()];
        let custom: Vec<String> = vec![];
        let mut c = ctx("write", &args, SessionMode::Yolo, &plan, &custom);
        c.plan_mode = true;
        c.global_yolo = true;
        assert!(matches!(resolve(&c), Decision::Deny { .. }));
    }

    #[test]
    fn plan_whitelisted_dangerous_command_still_asks() {
        // Regression for the codex-review P1: plan_mode used to early-Allow
        // any whitelisted tool, so a plan agent could `exec git push --force`
        // without the dangerous-command check firing.
        let args = json!({"command": "git push --force"});
        let plan: Vec<String> = vec!["exec".into()];
        let custom: Vec<String> = vec![];
        let mut c = ctx("exec", &args, SessionMode::Default, &plan, &custom);
        c.plan_mode = true;
        match resolve(&c) {
            Decision::Ask {
                reason: AskReason::DangerousCommand { .. },
            } => {}
            other => panic!("expected DangerousCommand under plan, got {:?}", other),
        }
    }

    #[test]
    fn plan_whitelisted_protected_path_still_asks() {
        let args = json!({"path": "~/.ssh/id_rsa"});
        let plan: Vec<String> = vec!["read".into()];
        let custom: Vec<String> = vec![];
        let mut c = ctx("read", &args, SessionMode::Default, &plan, &custom);
        c.plan_mode = true;
        match resolve(&c) {
            Decision::Ask {
                reason: AskReason::ProtectedPath { .. },
            } => {}
            other => panic!("expected ProtectedPath under plan, got {:?}", other),
        }
    }

    #[test]
    fn plan_whitelisted_browser_download_cancel_still_asks() {
        let args = json!({
            "action": "control",
            "op": "download_cancel",
            "download_id": 7,
        });
        let plan: Vec<String> = vec!["browser".into()];
        let custom: Vec<String> = vec![];
        let mut c = ctx("browser", &args, SessionMode::Default, &plan, &custom);
        c.plan_mode = true;
        match resolve(&c) {
            Decision::Ask {
                reason: AskReason::BrowserDownloadAction { .. },
            } => {}
            other => panic!("expected BrowserDownloadAction under plan, got {:?}", other),
        }
    }

    #[test]
    fn plan_whitelisted_browser_real_chrome_access_still_asks() {
        let args = json!({
            "action": "tabs",
            "op": "open_user_tabs",
        });
        let plan: Vec<String> = vec!["browser".into()];
        let custom: Vec<String> = vec![];
        let mut c = ctx("browser", &args, SessionMode::Default, &plan, &custom);
        c.plan_mode = true;
        match resolve(&c) {
            Decision::Ask {
                reason: AskReason::BrowserChromeAccess { .. },
            } => {}
            other => panic!("expected BrowserChromeAccess under plan, got {:?}", other),
        }
    }

    #[test]
    fn plan_ask_tools_list_pops_dialog() {
        // Default plan agent puts `exec` in ask_tools so each command is
        // explicitly confirmed during planning.
        let args = json!({"command": "ls -la"});
        let plan: Vec<String> = vec!["exec".into()];
        let ask: Vec<String> = vec!["exec".into()];
        let custom: Vec<String> = vec![];
        let mut c = ctx("exec", &args, SessionMode::Default, &plan, &custom);
        c.plan_mode = true;
        c.plan_mode_ask_tools = &ask;
        match resolve(&c) {
            Decision::Ask {
                reason: AskReason::PlanModeAsk,
            } => {}
            other => panic!("expected PlanModeAsk, got {:?}", other),
        }
    }

    #[test]
    fn plan_whitelisted_edit_tool_still_asks() {
        // Whitelisting `write` in the plan agent shouldn't bypass the
        // edit-class approval — the user still wants to confirm each write.
        let args = json!({"path": "/tmp/foo"});
        let plan: Vec<String> = vec!["write".into()];
        let custom: Vec<String> = vec![];
        let mut c = ctx("write", &args, SessionMode::Default, &plan, &custom);
        c.plan_mode = true;
        match resolve(&c) {
            Decision::Ask {
                reason: AskReason::EditTool,
            } => {}
            other => panic!("expected EditTool under plan, got {:?}", other),
        }
    }

    #[test]
    fn dangerous_command_strict_ask() {
        let args = json!({"command": "rm -rf /"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("exec", &args, SessionMode::Default, &plan, &custom);
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::DangerousCommand { .. }
            }
        ));
    }

    #[test]
    fn edit_command_asks_in_default() {
        let args = json!({"command": "rm foo.txt"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("exec", &args, SessionMode::Default, &plan, &custom);
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::EditCommand { .. }
            }
        ));
    }

    #[test]
    fn safe_command_default_allows() {
        let args = json!({"command": "ls -la"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("exec", &args, SessionMode::Default, &plan, &custom);
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn browser_evaluate_default_asks() {
        let args = json!({
            "action": "control",
            "op": "evaluate",
            "expression": "document.title",
        });
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("browser", &args, SessionMode::Default, &plan, &custom);
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::BrowserEvaluate { .. }
            }
        ));
    }

    #[test]
    fn browser_evaluate_text_wrapped_args_default_asks() {
        let args = json!({
            "action": "control",
            "op": { "text": "evaluate" },
            "expression": { "text": "document.title" },
        });
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("browser", &args, SessionMode::Default, &plan, &custom);
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::BrowserEvaluate { .. }
            }
        ));
    }

    #[test]
    fn browser_raw_cdp_default_asks_normally() {
        let args = json!({
            "action": "control",
            "op": "raw_cdp",
            "method": "Accessibility.getFullAXTree",
            "params": {},
        });
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("browser", &args, SessionMode::Default, &plan, &custom);
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::BrowserRawCdp { .. }
            }
        ));
    }

    #[test]
    fn browser_download_cancel_default_asks_normally() {
        let args = json!({
            "action": "control",
            "op": "download_cancel",
            "download_id": 7,
        });
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("browser", &args, SessionMode::Default, &plan, &custom);
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::BrowserDownloadAction { .. }
            }
        ));
    }

    #[test]
    fn browser_real_chrome_tab_access_default_asks_normally() {
        for args in [
            json!({"action": "tabs", "op": "open_user_tabs"}),
            json!({"action": "tabs", "op": "claim", "target_id": "123"}),
            json!({"action": "tabs", "op": "select", "target_id": "123"}),
            json!({"action": "observe", "kind": "downloads"}),
        ] {
            let plan: Vec<String> = vec![];
            let custom: Vec<String> = vec![];
            let c = ctx("browser", &args, SessionMode::Default, &plan, &custom);
            assert!(matches!(
                resolve(&c),
                Decision::Ask {
                    reason: AskReason::BrowserChromeAccess { .. }
                }
            ));
        }
    }

    #[test]
    fn browser_cdp_style_tab_select_default_allows() {
        let args = json!({
            "action": "tabs",
            "op": "select",
            "target_id": "A7F9B4369E6A447C9CE2B7C3DA4B4E24",
        });
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("browser", &args, SessionMode::Default, &plan, &custom);
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn browser_non_evaluate_control_default_allows() {
        let args = json!({
            "action": "control",
            "op": "wait_for",
            "text": "Ready",
        });
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("browser", &args, SessionMode::Default, &plan, &custom);
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn browser_evaluate_yolo_allows() {
        let args = json!({
            "action": "control",
            "op": "evaluate",
            "expression": "document.title",
        });
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("browser", &args, SessionMode::Yolo, &plan, &custom);
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn browser_raw_cdp_yolo_still_asks_strict() {
        let args = json!({
            "action": "control",
            "op": "raw_cdp",
            "method": "Accessibility.getFullAXTree",
        });
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("browser", &args, SessionMode::Yolo, &plan, &custom);
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::BrowserRawCdp { .. }
            }
        ));
    }

    #[test]
    fn browser_download_cancel_yolo_allows_with_audit_layer() {
        let args = json!({
            "action": "control",
            "op": "download_cancel",
            "download_id": 7,
        });
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("browser", &args, SessionMode::Yolo, &plan, &custom);
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn agent_custom_approval_adds_tool() {
        let args = json!({});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec!["browser".into()];
        let mut c = ctx("browser", &args, SessionMode::Default, &plan, &custom);
        c.agent_custom_approval_enabled = true;
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::AgentCustomList
            }
        ));
    }

    #[test]
    fn mac_control_activate_asks_in_default() {
        let args = json!({"action": "apps", "op": "activate", "appName": "Finder"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("mac_control", &args, SessionMode::Default, &plan, &custom);
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::MacControlAction { .. }
            }
        ));
    }

    #[test]
    fn mac_control_takeover_and_semantic_presses_require_per_call_consent() {
        let empty = Vec::new();
        for args in [
            json!({"action":"act","op":"hotkey","foreground":true}),
            json!({"action":"apps","op":"activate","foreground":true}),
            json!({"action":"background","op":"click","controlLabel":"Save"}),
            json!({"action":"background","op":"menu","path":["File","Save"]}),
            json!({"action":"background","op":"type","text":"draft"}),
            json!({"action":"background","op":"press","key":"delete"}),
            json!({"action":"background","op":"hotkey","keys":["cmd","s"]}),
            json!({"action":"background","op":"visual_click","visualMethod":"window_event"}),
            json!({"action":"background","op":"visual_click","visualMethod":"ax_press"}),
        ] {
            for mode in [SessionMode::Default, SessionMode::Smart, SessionMode::Yolo] {
                let c = ctx("mac_control", &args, mode, &empty, &empty);
                assert!(matches!(
                    resolve(&c),
                    Decision::Ask {
                        reason: AskReason::MacControlDangerousAction { .. }
                    }
                ));
            }
        }
        let query = json!({"action":"background","op":"menu_list"});
        assert_eq!(
            resolve(&ctx(
                "mac_control",
                &query,
                SessionMode::Default,
                &empty,
                &empty
            )),
            Decision::Allow
        );
        let lookup = json!({"action":"background","op":"visual_find","controlLabel":"Save"});
        assert_eq!(
            resolve(&ctx(
                "mac_control",
                &lookup,
                SessionMode::Default,
                &empty,
                &empty
            )),
            Decision::Allow
        );
        let scroll = json!({"action":"background","op":"scroll"});
        assert!(matches!(
            resolve(&ctx(
                "mac_control",
                &scroll,
                SessionMode::Default,
                &empty,
                &empty
            )),
            Decision::Ask {
                reason: AskReason::MacControlAction { .. }
            }
        ));
    }

    #[test]
    fn mac_control_background_write_requires_approval_but_inspection_is_read_only() {
        let empty = Vec::new();
        let mut args = json!({"action":"background", "op":"inspect",
            "bundleId":"com.example.Editor", "windowTitle":"Draft"});
        assert_eq!(
            resolve(&ctx(
                "mac_control",
                &args,
                SessionMode::Default,
                &empty,
                &empty
            )),
            Decision::Allow
        );
        args["op"] = json!("set_value");
        args["fieldId"] = json!("bg_10c13e83d8684950afa10c202dfdf9ef");
        args["value"] = json!("draft");
        assert!(matches!(
            resolve(&ctx("mac_control", &args, SessionMode::Default, &empty, &empty)),
            Decision::Ask { reason: AskReason::MacControlAction { action } }
                if action == "background.set_value"
        ));
    }

    #[test]
    fn mac_control_readonly_apps_list_allows() {
        let args = json!({"action": "apps", "op": "list"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("mac_control", &args, SessionMode::Default, &plan, &custom);
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn mac_control_phase3_mutations_ask_and_readonly_allows() {
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        for args in [
            json!({"action": "apps", "op": "launch", "bundleId": "com.apple.TextEdit"}),
            json!({"action": "windows", "op": "focus", "target": {"windowTitle": "Notes"}}),
            json!({"action": "act", "op": "click", "target": {"text": "OK"}}),
            json!({"action": "act", "op": "click_point", "x": 0, "y": 0}),
            json!({"action": "act", "op": "move_cursor", "x": 0, "y": 0}),
            json!({"action": "act", "op": "perform_action", "target": {"text": "More"}, "axAction": "AXShowMenu"}),
            json!({"action": "act", "op": "double_click", "target": {"text": "Open"}}),
            json!({"action": "act", "op": "right_click", "target": {"text": "Open"}}),
            json!({"action": "act", "op": "paste", "text": "hello"}),
            json!({"action": "act", "op": "press", "key": "Enter"}),
            json!({"action": "act", "op": "drag", "target": {"text": "Open"}, "x": 200, "y": 200}),
            json!({"action": "act", "op": "swipe", "x": 0, "y": 0, "deltaX": 100}),
            json!({"action": "dialog", "op": "click", "buttonText": "OK"}),
            json!({"action": "dialog", "op": "input", "text": "hello"}),
            json!({"action": "dialog", "op": "file", "filePath": "/tmp", "selectButton": "Open"}),
            json!({"action": "dialog", "op": "dismiss"}),
            json!({"action": "menu", "op": "click", "path": ["File", "New"]}),
            json!({"action": "clipboard", "op": "get"}),
            json!({"action": "clipboard", "op": "set", "text": "hello"}),
            json!({"action": "clipboard", "op": "clear"}),
            json!({"action": "dock", "op": "launch", "bundleId": "com.apple.TextEdit"}),
            json!({"action": "dock", "op": "hide"}),
            json!({"action": "dock", "op": "show"}),
            json!({"action": "dock", "op": "menu", "bundleId": "com.apple.TextEdit"}),
            json!({"action": "dock", "op": "select_menu", "bundleId": "com.apple.TextEdit", "menuItem": "Show in Finder"}),
            json!({"action": "spaces", "op": "switch", "direction": "right"}),
            json!({"action": "spaces", "op": "move_window", "windowId": "win_1", "spaceIndex": 2}),
        ] {
            let c = ctx("mac_control", &args, SessionMode::Default, &plan, &custom);
            assert!(matches!(
                resolve(&c),
                Decision::Ask {
                    reason: AskReason::MacControlAction { .. }
                }
            ));
        }

        for args in [
            json!({"action": "elements", "op": "find", "target": {"text": "Open"}}),
            json!({"action": "act", "op": "dry_run", "target": {"text": "Open"}}),
            json!({"action": "windows", "op": "list"}),
            json!({"action": "menu", "op": "list"}),
            json!({"action": "menu", "op": "popover", "appHint": "Control Center"}),
            json!({"action": "dialog", "op": "inspect"}),
            json!({"action": "dialog", "op": "list"}),
            json!({"action": "diagnostics", "op": "summary"}),
            json!({"action": "diagnostics", "op": "export"}),
            json!({"action": "visual", "op": "observe"}),
            json!({"action": "visual", "op": "point", "snapshotId": "macsnap_1", "x": 0, "y": 0}),
            json!({"action": "visual", "op": "ocr", "snapshotId": "macsnap_1"}),
            json!({"action": "visual", "op": "find_text", "snapshotId": "macsnap_1", "text": "Save"}),
            json!({"action": "dock", "op": "list"}),
            json!({"action": "spaces", "op": "list"}),
        ] {
            let c = ctx("mac_control", &args, SessionMode::Default, &plan, &custom);
            assert_eq!(resolve(&c), Decision::Allow);
        }
    }

    #[test]
    fn mac_control_dangerous_actions_are_strict() {
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        for args in [
            json!({"action": "apps", "op": "quit", "bundleId": "com.apple.TextEdit"}),
            json!({"action": "windows", "op": "close", "target": {"windowTitle": "Untitled"}}),
            json!({"action": "dialog", "op": "accept"}),
            json!({"action": "dialog", "op": "click", "buttonText": "Don't Save"}),
            json!({"action": "dialog", "op": "click", "button": "Delete"}),
            json!({"action": "dialog", "op": "file", "selectButton": "Don't Save"}),
            json!({"action": "act", "op": "perform_action", "target": {"text": "OK"}, "axAction": "AXConfirm"}),
            json!({"action": "act", "op": "perform_action", "target": {"text": "OK"}, "axAction": "confirm"}),
            json!({"action": "menu", "op": "click", "path": ["File", "Move to Trash"]}),
            json!({"action": "dock", "op": "select_menu", "bundleId": "com.apple.TextEdit", "menuItem": "Remove from Dock"}),
            json!({"action": "dock", "op": "select_menu", "bundleId": "com.apple.TextEdit", "menuIndex": 0}),
        ] {
            let c = ctx("mac_control", &args, SessionMode::Default, &plan, &custom);
            assert!(matches!(
                resolve(&c),
                Decision::Ask {
                    reason: AskReason::MacControlDangerousAction { .. }
                }
            ));
            if let Decision::Ask { reason } = resolve(&c) {
                assert!(reason.forbids_allow_always());
            }
        }
    }

    #[test]
    fn agent_custom_approval_inactive_when_flag_off() {
        let args = json!({});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec!["browser".into()];
        let c = ctx("browser", &args, SessionMode::Default, &plan, &custom);
        // enable flag is false → list is ignored
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn smart_mode_ignores_custom_list() {
        // Smart mode skips the agent's custom_approval_tools layer per design;
        // a tool that's only on the custom list goes through.
        let args = json!({});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec!["browser".into()];
        let mut c = ctx("browser", &args, SessionMode::Smart, &plan, &custom);
        c.agent_custom_approval_enabled = true;
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn smart_mode_keeps_edit_layer() {
        // Edit-class tools still ask in Smart — that's the floor.
        let args = json!({"path": "/tmp/foo"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("write", &args, SessionMode::Smart, &plan, &custom);
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::EditTool
            }
        ));
    }

    #[test]
    fn smart_self_confidence_high_allows() {
        let args = json!({"path": "/tmp/foo", "_confidence": "high"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let smart_cfg = SmartModeConfig {
            strategy: SmartStrategy::SelfConfidence,
            judge_model: None,
            fallback: SmartFallback::Default,
        };
        let mut c = ctx("write", &args, SessionMode::Smart, &plan, &custom);
        c.smart_config = Some(&smart_cfg);
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn browser_evaluate_smart_self_confidence_high_allows() {
        let args = json!({
            "action": "control",
            "op": "evaluate",
            "expression": "document.title",
            "_confidence": "high",
        });
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let smart_cfg = SmartModeConfig {
            strategy: SmartStrategy::SelfConfidence,
            judge_model: None,
            fallback: SmartFallback::Default,
        };
        let mut c = ctx("browser", &args, SessionMode::Smart, &plan, &custom);
        c.smart_config = Some(&smart_cfg);
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn browser_evaluate_smart_without_high_confidence_asks() {
        let args = json!({
            "action": "control",
            "op": "evaluate",
            "expression": "document.title",
        });
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let smart_cfg = SmartModeConfig {
            strategy: SmartStrategy::SelfConfidence,
            judge_model: None,
            fallback: SmartFallback::Default,
        };
        let mut c = ctx("browser", &args, SessionMode::Smart, &plan, &custom);
        c.smart_config = Some(&smart_cfg);
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::BrowserEvaluate { .. }
            }
        ));
    }

    #[test]
    fn browser_raw_cdp_smart_high_confidence_still_asks_strict() {
        // raw_cdp is strict: even a smart-mode high-confidence self-tag must not
        // bypass the per-call prompt (unlike download_cancel / evaluate, which
        // stay non-strict and honor self-confidence).
        let args = json!({
            "action": "control",
            "op": "raw_cdp",
            "method": "Accessibility.getFullAXTree",
            "_confidence": "high",
        });
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let smart_cfg = SmartModeConfig {
            strategy: SmartStrategy::SelfConfidence,
            judge_model: None,
            fallback: SmartFallback::Default,
        };
        let mut c = ctx("browser", &args, SessionMode::Smart, &plan, &custom);
        c.smart_config = Some(&smart_cfg);
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::BrowserRawCdp { .. }
            }
        ));
    }

    #[test]
    fn browser_download_cancel_smart_high_confidence_allows() {
        let args = json!({
            "action": "control",
            "op": "download_cancel",
            "download_id": 7,
            "_confidence": "high",
        });
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let smart_cfg = SmartModeConfig {
            strategy: SmartStrategy::SelfConfidence,
            judge_model: None,
            fallback: SmartFallback::Default,
        };
        let mut c = ctx("browser", &args, SessionMode::Smart, &plan, &custom);
        c.smart_config = Some(&smart_cfg);
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn smart_self_confidence_ignored_under_judge_only_strategy() {
        // SelfConfidence flag is honored only when strategy includes self_confidence.
        let args = json!({"path": "/tmp/foo", "_confidence": "high"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let smart_cfg = SmartModeConfig {
            strategy: SmartStrategy::JudgeModel,
            judge_model: None,
            fallback: SmartFallback::Default,
        };
        let mut c = ctx("write", &args, SessionMode::Smart, &plan, &custom);
        c.smart_config = Some(&smart_cfg);
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::EditTool
            }
        ));
    }

    #[test]
    fn smart_self_confidence_low_does_not_allow() {
        let args = json!({"path": "/tmp/foo", "_confidence": "low"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let smart_cfg = SmartModeConfig {
            strategy: SmartStrategy::Both,
            judge_model: None,
            fallback: SmartFallback::Default,
        };
        let mut c = ctx("write", &args, SessionMode::Smart, &plan, &custom);
        c.smart_config = Some(&smart_cfg);
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::EditTool
            }
        ));
    }

    #[test]
    fn smart_edit_in_workspace_without_confidence_asks() {
        // In-workspace edits get NO deterministic bypass: a first edit with no
        // `_confidence` tag and no prior edit still asks (the model is expected
        // to self-tag routine in-workspace edits; the engine doesn't auto-allow
        // by directory).
        let args = json!({"path": "src/lib.rs"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("write", &args, SessionMode::Smart, &plan, &custom);
        c.default_path = Some("/tmp/project");
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::EditTool
            }
        ));
    }

    #[test]
    fn smart_edit_already_edited_file_allows() {
        // The one deterministic loosening: re-editing a file already touched
        // this session skips the prompt, regardless of where it lives.
        let args = json!({"path": "src/lib.rs"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("write", &args, SessionMode::Smart, &plan, &custom);
        c.default_path = Some("/tmp/project");
        // Unique session id so the process-global tracker doesn't race other tests.
        c.session_id = Some("engine-smart-edit-already-edited");

        // Not yet edited this session → asks.
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::EditTool
            }
        ));
        // After it's been edited once, re-edits are trusted. Record the same
        // canonical path the engine resolves (`default_path` + relative arg).
        super::super::session_edits::record(
            "engine-smart-edit-already-edited",
            std::path::Path::new("/tmp/project/src/lib.rs"),
        );
        assert_eq!(resolve(&c), Decision::Allow);
        super::super::session_edits::clear("engine-smart-edit-already-edited");
    }

    #[test]
    fn smart_protected_path_in_workspace_still_asks() {
        // A protected file inside the workspace still asks — the protected-path
        // gate runs before mode dispatch, ahead of any Smart loosening.
        let args = json!({"path": "/tmp/project/.env"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("write", &args, SessionMode::Smart, &plan, &custom);
        c.default_path = Some("/tmp/project");
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::ProtectedPath { .. }
            }
        ));
    }

    #[test]
    fn smart_apply_patch_without_confidence_asks() {
        // apply_patch (in or out of workspace) gets no directory bypass either.
        let patch = "*** Begin Patch\n*** Update File: src/x.rs\n@@\n*** End Patch\n";
        let args = json!({ "input": patch });
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("apply_patch", &args, SessionMode::Smart, &plan, &custom);
        c.default_path = Some("/tmp/project");
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::EditTool
            }
        ));
    }

    #[test]
    fn default_mode_still_asks_for_edit() {
        // The session-edit loosening is Smart-only; Default always asks.
        let args = json!({"path": "src/lib.rs"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("write", &args, SessionMode::Default, &plan, &custom);
        c.default_path = Some("/tmp/project");
        c.session_id = Some("engine-default-still-asks");
        super::super::session_edits::record(
            "engine-default-still-asks",
            std::path::Path::new("/tmp/project/src/lib.rs"),
        );
        // Even with the file recorded, Default ignores the tracker and asks.
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::EditTool
            }
        ));
        super::super::session_edits::clear("engine-default-still-asks");
    }

    #[tokio::test]
    async fn resolve_async_passes_through_non_ask() {
        let args = json!({});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("read", &args, SessionMode::Default, &plan, &custom);
        assert_eq!(resolve_async(&c).await, Decision::Allow);
    }

    #[tokio::test]
    async fn resolve_async_keeps_strict_ask() {
        // Protected-path Ask must NOT be smart-overridden — strict reasons stay strict.
        let args = json!({"path": "~/.ssh/id_rsa"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let smart_cfg = SmartModeConfig {
            strategy: SmartStrategy::JudgeModel,
            judge_model: Some(JudgeModelConfig {
                provider_id: "nonexistent".to_string(),
                model: "x".to_string(),
                extra_prompt: None,
            }),
            fallback: SmartFallback::Allow,
        };
        let mut c = ctx("read", &args, SessionMode::Smart, &plan, &custom);
        c.smart_config = Some(&smart_cfg);
        let d = resolve_async(&c).await;
        assert!(matches!(
            d,
            Decision::Ask {
                reason: AskReason::ProtectedPath { .. }
            }
        ));
    }

    #[tokio::test]
    async fn resolve_async_no_judge_config_keeps_sync_decision() {
        // Smart mode + JudgeModel strategy but no judge_model config → pass through.
        let args = json!({"path": "/tmp/foo"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let smart_cfg = SmartModeConfig {
            strategy: SmartStrategy::JudgeModel,
            judge_model: None,
            fallback: SmartFallback::Default,
        };
        let mut c = ctx("write", &args, SessionMode::Smart, &plan, &custom);
        c.smart_config = Some(&smart_cfg);
        assert!(matches!(
            resolve_async(&c).await,
            Decision::Ask {
                reason: AskReason::EditTool
            }
        ));
    }

    #[test]
    fn protected_path_strict_ask() {
        let args = json!({"path": "~/.ssh/id_rsa"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("read", &args, SessionMode::Default, &plan, &custom);
        match resolve(&c) {
            Decision::Ask {
                reason: AskReason::ProtectedPath { .. },
            } => {}
            other => panic!("expected ProtectedPath ask, got {:?}", other),
        }
    }

    #[test]
    fn loop_file_watch_on_protected_path_requires_strict_approval() {
        let args = json!({
            "kind": "file",
            "spec": { "path": "~/.ssh/config" }
        });
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx(
            crate::tool_defs::TOOL_LOOP_WATCH,
            &args,
            SessionMode::Default,
            &plan,
            &custom,
        );
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::ProtectedPath { .. }
            }
        ));
    }

    #[test]
    fn relative_path_resolves_before_protected_path_check() {
        let args = json!({"path": "id_rsa"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("write", &args, SessionMode::Default, &plan, &custom);
        c.default_path = Some("~/.ssh");
        match resolve(&c) {
            Decision::Ask {
                reason: AskReason::ProtectedPath { .. },
            } => {}
            other => panic!("expected ProtectedPath ask, got {:?}", other),
        }
    }

    #[test]
    fn apply_patch_relative_directive_resolves_before_protected_path_check() {
        let patch = "*** Begin Patch\n*** Update File: id_rsa\n@@ ...\n*** End Patch\n";
        let args = json!({"input": patch});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("apply_patch", &args, SessionMode::Default, &plan, &custom);
        c.default_path = Some("~/.ssh");
        match resolve(&c) {
            Decision::Ask {
                reason: AskReason::ProtectedPath { .. },
            } => {}
            other => panic!("expected ProtectedPath ask, got {:?}", other),
        }
    }

    #[test]
    fn internal_tools_skip_all_gates() {
        let args = json!({"path": "/tmp/foo"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("write", &args, SessionMode::Default, &plan, &custom);
        c.is_internal_tool = true;
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn sandbox_standard_does_not_relax_edit_prompt() {
        let args = json!({"path": "/tmp/foo"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("write", &args, SessionMode::Default, &plan, &custom);
        c.sandbox_mode = SandboxMode::Standard;
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::EditTool
            }
        ));
    }

    #[test]
    fn sandbox_workspace_does_not_relax_host_file_tool_prompt() {
        let tmp = tempfile::tempdir().expect("temp workspace");
        let args = json!({"path": "note.txt"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("write", &args, SessionMode::Default, &plan, &custom);
        c.default_path = Some(tmp.path().to_str().unwrap());
        c.sandbox_mode = SandboxMode::Workspace;
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::EditTool
            }
        ));
    }

    #[test]
    fn sandbox_isolated_does_not_relax_host_file_tool_prompt() {
        let args = json!({"path": "/tmp/foo"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("write", &args, SessionMode::Default, &plan, &custom);
        c.sandbox_mode = SandboxMode::Isolated;
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::EditTool
            }
        ));
    }

    #[test]
    fn sandbox_isolated_does_not_relax_exec_edit_command_prompt() {
        let args = json!({"command": "touch note.txt"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("exec", &args, SessionMode::Default, &plan, &custom);
        c.sandbox_mode = SandboxMode::Isolated;
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::EditCommand { .. }
            }
        ));
    }

    #[test]
    fn sandbox_workspace_relaxes_workspace_exec_edit_command_prompt() {
        let tmp = tempfile::tempdir().expect("temp workspace");
        let args = json!({"command": "touch note.txt"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("exec", &args, SessionMode::Default, &plan, &custom);
        c.default_path = Some(tmp.path().to_str().unwrap());
        c.sandbox_mode = SandboxMode::Workspace;
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn sandbox_workspace_relaxes_container_workspace_exec_edit_target() {
        let tmp = tempfile::tempdir().expect("temp workspace");
        let args = json!({"command": "touch /workspace/note.txt"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("exec", &args, SessionMode::Default, &plan, &custom);
        c.default_path = Some(tmp.path().to_str().unwrap());
        c.sandbox_mode = SandboxMode::Workspace;
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn sandbox_workspace_does_not_relax_absolute_exec_edit_target_outside_workspace() {
        let workspace = tempfile::tempdir().expect("temp workspace");
        let outside = tempfile::tempdir().expect("outside dir");
        let target = outside.path().join("note.txt");
        let args = json!({"command": format!("touch {}", target.display())});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("exec", &args, SessionMode::Default, &plan, &custom);
        c.default_path = Some(workspace.path().to_str().unwrap());
        c.sandbox_mode = SandboxMode::Workspace;
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::EditCommand { .. }
            }
        ));
    }

    #[test]
    fn sandbox_workspace_does_not_relax_parent_traversal_exec_edit_target() {
        let workspace = tempfile::tempdir().expect("temp workspace");
        let args = json!({"command": "mkdir ../outside"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("exec", &args, SessionMode::Default, &plan, &custom);
        c.default_path = Some(workspace.path().to_str().unwrap());
        c.sandbox_mode = SandboxMode::Workspace;
        // Exercise the relaxation layer directly: `resolve` intentionally
        // consults persisted AllowAlways rules first, so a developer's local
        // `mkdir` grant must not make this path-safety test non-hermetic.
        assert!(check_edit_command(&c).is_some());
        assert!(!sandbox_relaxed_allow(&c));
    }

    #[test]
    fn sandbox_workspace_does_not_relax_dynamic_exec_edit_target() {
        let workspace = tempfile::tempdir().expect("temp workspace");
        let args = json!({"command": "touch $TMPDIR/note.txt"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("exec", &args, SessionMode::Default, &plan, &custom);
        c.default_path = Some(workspace.path().to_str().unwrap());
        c.sandbox_mode = SandboxMode::Workspace;
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::EditCommand { .. }
            }
        ));
    }

    #[test]
    fn sandbox_trusted_does_not_relax_absolute_exec_edit_target_outside_workspace() {
        let workspace = tempfile::tempdir().expect("temp workspace");
        let outside = tempfile::tempdir().expect("outside dir");
        let target = outside.path().join("note.txt");
        let args = json!({"command": format!("touch {}", target.display())});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("exec", &args, SessionMode::Default, &plan, &custom);
        c.default_path = Some(workspace.path().to_str().unwrap());
        c.sandbox_mode = SandboxMode::Trusted;
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::EditCommand { .. }
            }
        ));
    }

    #[test]
    fn sandbox_workspace_does_not_relax_exec_edit_command_outside_workspace() {
        let workspace = tempfile::tempdir().expect("temp workspace");
        let outside = tempfile::tempdir().expect("outside dir");
        let args = json!({
            "command": "touch note.txt",
            "cwd": outside.path().to_str().unwrap(),
        });
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("exec", &args, SessionMode::Default, &plan, &custom);
        c.default_path = Some(workspace.path().to_str().unwrap());
        c.sandbox_mode = SandboxMode::Workspace;
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::EditCommand { .. }
            }
        ));
    }

    #[test]
    fn sandbox_trusted_does_not_bypass_protected_path() {
        let args = json!({"path": "~/.ssh/id_rsa"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("write", &args, SessionMode::Default, &plan, &custom);
        c.sandbox_mode = SandboxMode::Trusted;
        match resolve(&c) {
            Decision::Ask {
                reason: AskReason::ProtectedPath { .. },
            } => {}
            other => panic!("expected ProtectedPath ask, got {:?}", other),
        }
    }

    // ── Priority matrix: Plan > YOLO > strict > AllowAlways > preset ─────

    #[test]
    fn global_yolo_overrides_protected_path() {
        // Global YOLO bypasses everything except Plan Mode (audit log only).
        let args = json!({"path": "~/.ssh/id_rsa"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("read", &args, SessionMode::Default, &plan, &custom);
        c.global_yolo = true;
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn global_yolo_overrides_dangerous_command() {
        let args = json!({"command": "rm -rf /"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("exec", &args, SessionMode::Default, &plan, &custom);
        c.global_yolo = true;
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn session_yolo_equivalent_to_global_yolo() {
        let args = json!({"path": "~/.ssh/x"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("read", &args, SessionMode::Yolo, &plan, &custom);
        assert_eq!(resolve(&c), Decision::Allow);
    }

    #[test]
    fn allowalways_preempts_default_edit_layer() {
        let args = json!({"path": "src/lib.rs"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx("write", &args, SessionMode::Default, &plan, &custom);
        c.project_id = Some("project-allow");
        c.default_path = Some("/tmp/project-allow");

        let tmp = tempfile::tempdir().expect("tempdir");
        crate::test_support::with_env_vars(&[("HA_DATA_DIR", tmp.path())], || {
            super::super::allowlist::clear_caches_for_tests();
            super::super::allowlist::add_allow_always_for_call(
                "write",
                &args,
                super::super::allowlist::GrantContext {
                    session_id: c.session_id,
                    project_id: c.project_id,
                    agent_id: c.agent_id,
                    default_path: c.default_path,
                    home_dir: None,
                    incognito: false,
                },
            )
            .expect("persist allow grant");

            assert_eq!(resolve(&c), Decision::Allow);
            super::super::allowlist::clear_caches_for_tests();
        });
    }

    #[test]
    fn allowalways_preempts_non_dangerous_mac_control_action() {
        let args = json!({"action": "act", "op": "click", "x": 1, "y": 2});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let mut c = ctx(
            crate::tool_defs::TOOL_MAC_CONTROL,
            &args,
            SessionMode::Default,
            &plan,
            &custom,
        );
        c.agent_id = Some("agent-allow");

        let tmp = tempfile::tempdir().expect("tempdir");
        crate::test_support::with_env_vars(&[("HA_DATA_DIR", tmp.path())], || {
            super::super::allowlist::clear_caches_for_tests();
            super::super::allowlist::add_allow_always_for_call(
                crate::tool_defs::TOOL_MAC_CONTROL,
                &args,
                super::super::allowlist::GrantContext {
                    session_id: c.session_id,
                    project_id: c.project_id,
                    agent_id: c.agent_id,
                    default_path: c.default_path,
                    home_dir: None,
                    incognito: false,
                },
            )
            .expect("persist allow grant");

            assert_eq!(resolve(&c), Decision::Allow);
            super::super::allowlist::clear_caches_for_tests();
        });
    }

    #[test]
    fn plan_mode_blocks_yolo_and_protected_path() {
        // Plan must beat both YOLO and protected-path strict ask.
        let args = json!({"path": "~/.ssh/x"});
        let plan: Vec<String> = vec!["read".into()];
        let custom: Vec<String> = vec![];
        let mut c = ctx("write", &args, SessionMode::Yolo, &plan, &custom);
        c.plan_mode = true;
        c.global_yolo = true;
        assert!(matches!(resolve(&c), Decision::Deny { .. }));
    }

    #[test]
    fn exec_command_with_protected_path_token_asks() {
        // Regression for codex-review P1: protected-path matcher used to
        // only inspect `cwd`, so `exec cat ~/.ssh/id_rsa` slipped through.
        let args = json!({"command": "cat ~/.ssh/id_rsa"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("exec", &args, SessionMode::Default, &plan, &custom);
        match resolve(&c) {
            Decision::Ask {
                reason: AskReason::ProtectedPath { .. },
            } => {}
            other => panic!("expected ProtectedPath, got {:?}", other),
        }
    }

    #[test]
    fn exec_command_with_quoted_protected_path_asks() {
        let args = json!({"command": "cat \"~/.ssh/id_rsa\""});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("exec", &args, SessionMode::Default, &plan, &custom);
        assert!(matches!(
            resolve(&c),
            Decision::Ask {
                reason: AskReason::ProtectedPath { .. }
            }
        ));
    }

    #[test]
    fn apply_patch_targeting_dotenv_asks() {
        let patch = "*** Begin Patch\n*** Update File: .env\n@@ ...\n*** End Patch\n";
        let args = json!({"input": patch});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("apply_patch", &args, SessionMode::Default, &plan, &custom);
        // Even though apply_patch is itself in EDIT_TOOLS (would normally
        // trigger AskReason::EditTool), the protected-path layer must fire
        // first so AllowAlways stays disabled.
        match resolve(&c) {
            Decision::Ask {
                reason: AskReason::ProtectedPath { .. },
            } => {}
            other => panic!("expected ProtectedPath, got {:?}", other),
        }
    }

    #[test]
    fn apply_patch_move_to_directive_scanned_for_protected_path() {
        // Regression: the directive list used to read `*** Move File: ` while
        // the actual `apply_patch` parser emits `*** Move to: ` — so a rename
        // landing inside `~/.ssh/` slipped past the protected-path scanner.
        let patch = "*** Begin Patch\n\
                     *** Update File: README.md\n\
                     *** Move to: ~/.ssh/leaked.md\n\
                     @@ ...\n\
                     *** End Patch\n";
        let args = json!({"input": patch});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("apply_patch", &args, SessionMode::Default, &plan, &custom);
        match resolve(&c) {
            Decision::Ask {
                reason: AskReason::ProtectedPath { .. },
            } => {}
            other => panic!(
                "expected ProtectedPath for Move to: directive, got {:?}",
                other
            ),
        }
    }

    #[test]
    fn exec_command_with_bare_pem_filename_asks() {
        // Regression: the token filter required `/`, leading `~`, or leading
        // `.` to keep a token, so bare leaf names like `secret.pem` /
        // `private.key` / `credentials.json` were dropped before the
        // *.pem / *.key / *credential* glob patterns could match.
        for cmd in [
            "cat secret.pem",
            "cp private.key /tmp/",
            "rm credentials.json",
        ] {
            let args = json!({ "command": cmd });
            let plan: Vec<String> = vec![];
            let custom: Vec<String> = vec![];
            let c = ctx("exec", &args, SessionMode::Default, &plan, &custom);
            match resolve(&c) {
                Decision::Ask {
                    reason: AskReason::ProtectedPath { .. },
                } => {}
                other => panic!(
                    "expected ProtectedPath for bare-leaf command `{}`, got {:?}",
                    cmd, other
                ),
            }
        }
    }

    #[test]
    fn exec_command_with_dotdot_traversal_to_ssh_asks() {
        // Regression: `~/Documents/../.ssh/id_rsa` expanded to a literal
        // containing `Documents/..`, which doesn't have `~/.ssh/` as a
        // string prefix, so the protected-path matcher never fired. After
        // lex-normalization the path collapses to `~/.ssh/id_rsa` and the
        // prefix matcher pops the dialog as expected.
        let args = json!({"command": "cat ~/Documents/../.ssh/id_rsa"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("exec", &args, SessionMode::Default, &plan, &custom);
        match resolve(&c) {
            Decision::Ask {
                reason: AskReason::ProtectedPath { .. },
            } => {}
            other => panic!(
                "expected ProtectedPath after .. normalization, got {:?}",
                other
            ),
        }
    }

    #[test]
    fn read_with_dotdot_traversal_to_ssh_asks() {
        // Same as above but exercising the arg-level path (extract_path_arg)
        // branch, since `read` doesn't go through the command-token path.
        let args = json!({"path": "~/Documents/../.ssh/id_rsa"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("read", &args, SessionMode::Default, &plan, &custom);
        match resolve(&c) {
            Decision::Ask {
                reason: AskReason::ProtectedPath { .. },
            } => {}
            other => panic!(
                "expected ProtectedPath after .. normalization (arg path), got {:?}",
                other
            ),
        }
    }

    #[test]
    fn protected_path_overrides_default_edit_layer() {
        // Protected path is checked BEFORE the edit-layer ask, so reason
        // should be ProtectedPath (strict) — guarantees AllowAlways stays
        // disabled in the dialog.
        let args = json!({"path": "~/.ssh/foo"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("write", &args, SessionMode::Default, &plan, &custom);
        match resolve(&c) {
            Decision::Ask {
                reason: AskReason::ProtectedPath { .. },
            } => {}
            other => panic!("expected ProtectedPath, got {:?}", other),
        }
    }

    #[test]
    fn dangerous_command_overrides_edit_command() {
        // Dangerous-command ask must shadow edit-command ask (both would
        // fire on `rm -rf /` otherwise — first match wins, dangerous comes first).
        let args = json!({"command": "rm -rf /"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let c = ctx("exec", &args, SessionMode::Default, &plan, &custom);
        match resolve(&c) {
            Decision::Ask {
                reason: AskReason::DangerousCommand { .. },
            } => {}
            other => panic!("expected DangerousCommand, got {:?}", other),
        }
    }

    #[test]
    fn smart_self_confidence_overrides_edit_layer_but_not_protected_path() {
        // _confidence:high cannot reach into the strict layer.
        let args = json!({"path": "~/.ssh/foo", "_confidence": "high"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let smart_cfg = SmartModeConfig {
            strategy: SmartStrategy::SelfConfidence,
            judge_model: None,
            fallback: SmartFallback::Default,
        };
        let mut c = ctx("write", &args, SessionMode::Smart, &plan, &custom);
        c.smart_config = Some(&smart_cfg);
        match resolve(&c) {
            Decision::Ask {
                reason: AskReason::ProtectedPath { .. },
            } => {}
            other => panic!("expected ProtectedPath strict, got {:?}", other),
        }
    }

    #[test]
    fn forbids_allow_always_for_strict_reasons() {
        let path_args = json!({"path": "~/.ssh/foo"});
        let cmd_args = json!({"command": "rm -rf /"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let path_ctx = ctx("read", &path_args, SessionMode::Default, &plan, &custom);
        let cmd_ctx = ctx("exec", &cmd_args, SessionMode::Default, &plan, &custom);

        match resolve(&path_ctx) {
            Decision::Ask { reason } => assert!(reason.forbids_allow_always()),
            other => panic!("expected Ask, got {:?}", other),
        }
        match resolve(&cmd_ctx) {
            Decision::Ask { reason } => assert!(reason.forbids_allow_always()),
            other => panic!("expected Ask, got {:?}", other),
        }

        // raw_cdp drives arbitrary DevTools Protocol against the user's real
        // Chrome — strict, no AllowAlways (mirrors protected paths / dangerous
        // commands). The method itself is also rejected downstream; here we only
        // assert the approval reason is strict.
        let raw_cdp_args = json!({
            "action": "control",
            "op": "raw_cdp",
            "method": "Network.getCookies",
        });
        let raw_cdp_ctx = ctx(
            "browser",
            &raw_cdp_args,
            SessionMode::Default,
            &plan,
            &custom,
        );
        match resolve(&raw_cdp_ctx) {
            Decision::Ask { reason } => assert!(reason.forbids_allow_always()),
            other => panic!("expected Ask, got {:?}", other),
        }

        // Non-strict reasons must NOT forbid AllowAlways.
        let edit_args = json!({"path": "/tmp/x"});
        let edit_ctx = ctx("write", &edit_args, SessionMode::Default, &plan, &custom);
        match resolve(&edit_ctx) {
            Decision::Ask { reason } => assert!(!reason.forbids_allow_always()),
            other => panic!("expected Ask, got {:?}", other),
        }
        let download_args = json!({
            "action": "control",
            "op": "download_cancel",
            "download_id": 7,
        });
        let download_ctx = ctx(
            "browser",
            &download_args,
            SessionMode::Default,
            &plan,
            &custom,
        );
        match resolve(&download_ctx) {
            Decision::Ask { reason } => assert!(!reason.forbids_allow_always()),
            other => panic!("expected Ask, got {:?}", other),
        }
    }

    #[test]
    fn external_connector_actions_are_strict_and_classified_conservatively() {
        let args = json!({
            "summary": "Customer call",
            "startTime": "2026-07-04T10:00:00Z",
        });
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let calendar_ctx = ctx(
            crate::tool_defs::feishu_names::TOOL_CALENDAR_CREATE_EVENT,
            &args,
            SessionMode::Default,
            &plan,
            &custom,
        );
        match resolve(&calendar_ctx) {
            Decision::Ask {
                reason: AskReason::ExternalConnectorAction { connector, action },
            } => {
                assert_eq!(connector, "feishu_calendar");
                assert_eq!(action, "create calendar event");
            }
            other => panic!("expected external connector ask, got {:?}", other),
        }

        let mcp_send = json!({"to": "user@example.com", "body": "hello"});
        let classified = classify_external_connector_action("mcp__gmail__send_email", &mcp_send)
            .expect("gmail send should classify");
        assert_eq!(classified.0, "gmail");
        assert_eq!(classified.1, "send message");

        assert!(classify_external_connector_action(
            "mcp__gmail__search_email",
            &json!({"query": "from:alice"})
        )
        .is_none());

        match resolve(&calendar_ctx) {
            Decision::Ask { reason } => assert!(reason.forbids_allow_always()),
            other => panic!("expected Ask, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn resolve_async_smart_fallback_default_keeps_ask() {
        // Judge unreachable (no provider configured) + fallback=Default → Ask.
        let args = json!({"path": "/tmp/foo"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let smart_cfg = SmartModeConfig {
            strategy: SmartStrategy::JudgeModel,
            judge_model: Some(JudgeModelConfig {
                provider_id: "definitely-not-configured".to_string(),
                model: "x".to_string(),
                extra_prompt: None,
            }),
            fallback: SmartFallback::Default,
        };
        let mut c = ctx("write", &args, SessionMode::Smart, &plan, &custom);
        c.smart_config = Some(&smart_cfg);
        match resolve_async(&c).await {
            Decision::Ask {
                reason: AskReason::EditTool,
            } => {}
            other => panic!("expected EditTool ask after fallback, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn resolve_async_smart_fallback_allow_upgrades_to_allow() {
        // Judge unreachable + fallback=Allow → upgrade to Allow.
        let args = json!({"path": "/tmp/foo"});
        let plan: Vec<String> = vec![];
        let custom: Vec<String> = vec![];
        let smart_cfg = SmartModeConfig {
            strategy: SmartStrategy::JudgeModel,
            judge_model: Some(JudgeModelConfig {
                provider_id: "definitely-not-configured".to_string(),
                model: "x".to_string(),
                extra_prompt: None,
            }),
            fallback: SmartFallback::Allow,
        };
        let mut c = ctx("write", &args, SessionMode::Smart, &plan, &custom);
        c.smart_config = Some(&smart_cfg);
        assert_eq!(resolve_async(&c).await, Decision::Allow);
    }
}
