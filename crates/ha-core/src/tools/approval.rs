use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, OnceLock, RwLock};
use tokio::sync::Mutex as TokioMutex;

use crate::process_registry::create_session_id;

// Shared tool state lives in process-global `OnceLock<TokioMutex<…>>` cells
// in this module on purpose: see the concurrency contract on
// [`super::execution::ToolExecContext`]. The tool loop clones the per-call
// context for every concurrent branch, so any mutable state that must be
// observed across concurrent tools or across rounds has to sit outside the
// context struct. Add new shared state here (or in a sibling module) rather
// than reaching for `Mutex<…>` inside `ToolExecContext`.
//
// Per-session permission mode (Default / Smart / Yolo) lives in the SQLite
// `sessions.permission_mode` column and is read into [`ToolExecContext.session_mode`]
// by the agent setup path. The legacy process-global `TOOL_PERMISSION_MODE`
// static was removed in the permission system v2 redesign.

// ── Command Approval System ───────────────────────────────────────

/// Approval request sent to frontend and IM channel approval listeners.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub request_id: String,
    pub command: String,
    pub cwd: String,
    /// Session ID for correlating with IM channel conversations.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Optional reason emitted by the permission engine. The frontend
    /// renders a colored banner and disables AllowAlways for strict reasons
    /// (`protected_path` / `dangerous_command`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<ApprovalReasonPayload>,
    /// When true, the owning session is incognito — the frontend hides the
    /// AllowAlways button and shows a notice, because a persistent grant would
    /// outlive the burn-on-close and break the no-trace guarantee. The backend
    /// independently forces any AllowAlways to in-memory session scope
    /// ([`crate::permission::allowlist`] `choose_scope`); this is the UX half.
    /// Epic E (INCOG-6). Skipped on the wire when false to keep normal payloads
    /// unchanged.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incognito: bool,
    /// Wall-clock creation time used by owner surfaces to preserve queue order
    /// and render a deadline after reload/reconnect.
    #[serde(default)]
    pub created_at_ms: i64,
    /// Server wall clock at serialization time. Snapshot reads refresh this
    /// value so remote browsers can translate the deadline without assuming
    /// their device clock is synchronized with the server.
    #[serde(default)]
    pub server_now_ms: i64,
    /// Absolute wall-clock deadline. `None` means the request does not expire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_at_ms: Option<i64>,
    /// Captured duration for display/audit. Unlike reading global config in the
    /// UI, this stays tied to the request that is actually waiting.
    #[serde(default)]
    pub timeout_secs: u64,
    /// Effective timeout action captured at registration time. Strict reasons
    /// are stored as `Deny` even when the global preference is `Proceed`.
    #[serde(default)]
    pub timeout_action: crate::config::ApprovalTimeoutAction,
    #[serde(default)]
    pub assistant_attention: crate::personal_assistant::attention::NotificationOwnership,
}

/// Reason payload — flat shape so the frontend can switch on `kind` without
/// running a full enum matcher. Mirrors [`crate::permission::AskReason`] but
/// strips internal struct fields the UI doesn't need.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ApprovalReasonPayload {
    pub kind: ApprovalReasonKind,
    /// Human-readable detail (matched pattern, path, rationale…). Optional —
    /// `edit_tool` carries no extra detail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// KEEP IN SYNC with the TS string union in
/// [`src/components/chat/ApprovalDialog.tsx`] (`ApprovalRequest.reason.kind`).
/// Adding a variant here without updating that union leaves the frontend
/// without a banner — TS won't catch the drift.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalReasonKind {
    EditTool,
    EditCommand,
    DangerousCommand,
    ProtectedPath,
    AgentCustomList,
    SmartJudge,
    BrowserEvaluate,
    BrowserRawCdp,
    BrowserChromeAccess,
    BrowserDownloadAction,
    MacControlAction,
    MacControlDangerousAction,
    ExternalConnectorAction,
    PlanModeAsk,
    CronDelete,
}

impl ApprovalReasonKind {
    /// Whether this is a **strict** reason: it always demands a per-call human
    /// decision, bars AllowAlways, and must never auto-proceed unattended (Epic
    /// F / TIMEOUT-1 — a strict approval that times out is force-denied even when
    /// `approval_timeout_action=proceed`).
    ///
    /// KEEP IN SYNC with [`crate::permission::AskReason::forbids_allow_always`],
    /// the canonical source — `reason_kind_is_strict_matches_ask_reason` asserts
    /// the two agree across every variant.
    pub fn is_strict(self) -> bool {
        matches!(
            self,
            Self::ProtectedPath
                | Self::DangerousCommand
                | Self::MacControlDangerousAction
                | Self::BrowserRawCdp
                | Self::ExternalConnectorAction
                | Self::PlanModeAsk
        )
    }
}

impl From<&crate::permission::AskReason> for ApprovalReasonPayload {
    fn from(value: &crate::permission::AskReason) -> Self {
        use crate::permission::AskReason::*;
        match value {
            EditTool => Self {
                kind: ApprovalReasonKind::EditTool,
                detail: None,
            },
            EditCommand { matched_pattern } => Self {
                kind: ApprovalReasonKind::EditCommand,
                detail: Some(matched_pattern.clone()),
            },
            DangerousCommand { matched_pattern } => Self {
                kind: ApprovalReasonKind::DangerousCommand,
                detail: Some(matched_pattern.clone()),
            },
            ProtectedPath { matched_path } => Self {
                kind: ApprovalReasonKind::ProtectedPath,
                detail: Some(matched_path.clone()),
            },
            AgentCustomList => Self {
                kind: ApprovalReasonKind::AgentCustomList,
                detail: None,
            },
            SmartJudge { rationale } => Self {
                kind: ApprovalReasonKind::SmartJudge,
                detail: Some(rationale.clone()),
            },
            BrowserEvaluate { script_preview } => Self {
                kind: ApprovalReasonKind::BrowserEvaluate,
                detail: Some(script_preview.clone()),
            },
            BrowserRawCdp { method } => Self {
                kind: ApprovalReasonKind::BrowserRawCdp,
                detail: Some(method.clone()),
            },
            BrowserChromeAccess { action } => Self {
                kind: ApprovalReasonKind::BrowserChromeAccess,
                detail: Some(action.clone()),
            },
            BrowserDownloadAction { action } => Self {
                kind: ApprovalReasonKind::BrowserDownloadAction,
                detail: Some(action.clone()),
            },
            MacControlAction { action } => Self {
                kind: ApprovalReasonKind::MacControlAction,
                detail: Some(action.clone()),
            },
            MacControlDangerousAction { action } => Self {
                kind: ApprovalReasonKind::MacControlDangerousAction,
                detail: Some(action.clone()),
            },
            ExternalConnectorAction { connector, action } => Self {
                kind: ApprovalReasonKind::ExternalConnectorAction,
                detail: Some(format!("{connector}: {action}")),
            },
            PlanModeAsk => Self {
                kind: ApprovalReasonKind::PlanModeAsk,
                detail: None,
            },
            CronDelete => Self {
                kind: ApprovalReasonKind::CronDelete,
                detail: None,
            },
        }
    }
}

/// Approval response from frontend
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum ApprovalResponse {
    AllowOnce,
    AllowAlways, // adds command pattern to allowlist
    Deny,
}

/// Where an approval decision came from. Carried in the
/// [`EVENT_APPROVAL_RESOLVED`] broadcast so every surface (GUI / IM / HTTP) can
/// dismiss its dialog and tell "decided elsewhere" apart from "I decided this".
/// Variants grow as each resolution path lands (timeout → F, session delete →
/// A-9, eviction → G).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalResolutionSource {
    /// Desktop GUI (Tauri command).
    Gui,
    /// HTTP / WS client.
    Http,
    /// IM channel (button or text reply).
    Im,
    /// ACP v1 client over `session/request_permission`.
    Acp,
    /// Auto-denied because the owning session was deleted / purged (A-9).
    SessionDeleted,
    /// Approval dialog timed out and was resolved to **deny** — either
    /// `approval_timeout_action=deny` or a strict reason force-denied (F2/F3).
    TimeoutDeny,
    /// Approval dialog timed out and was resolved to **proceed**
    /// (`approval_timeout_action=proceed`, non-strict reason).
    TimeoutProceed,
    /// Auto-denied because the IM chat that owned the prompt was taken over /
    /// evicted while the session stayed active (G5 / SURFACE-4).
    Eviction,
    /// Dismissed because the backgrounded job parked on this approval was
    /// cancelled (R8) — the job settles `Cancelled` via its own runner; this
    /// only clears the now-orphaned dialog on every surface.
    JobCancelled,
    /// Auto-denied because the user stopped the foreground chat turn.
    UserStop,
}

impl ApprovalResolutionSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Gui => "gui",
            Self::Http => "http",
            Self::Im => "im",
            Self::Acp => "acp",
            Self::SessionDeleted => "session_deleted",
            Self::TimeoutDeny => "timeout_deny",
            Self::TimeoutProceed => "timeout_proceed",
            Self::Eviction => "eviction",
            Self::JobCancelled => "job_cancelled",
            Self::UserStop => "user_stop",
        }
    }
}

// `ApprovalOrigin` 已归位 `crate::tool_defs::context`（ToolExecContext
// 字段类型，随契约层走）；原路径再导出，本模块及 crate 外引用不变。
pub use crate::tool_defs::ApprovalOrigin;

/// Why a [`submit_approval_response`] call failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalSubmitError {
    /// A strict request only accepts an explicit single decision. Leave it
    /// pending so the user can still choose Allow Once or Deny.
    AllowAlwaysForbidden,
    /// No pending approval matched the request id — already resolved, timed
    /// out, evicted, or never existed. HTTP maps this to 410 Gone (MISC-18).
    NotPending,
    /// The pending entry existed but its receiver was already dropped (the
    /// awaiting tool future is gone). The decision had no effect — surfaces
    /// should report "approval no longer active" instead of a false success
    /// (PENDING-1).
    NoLongerActive,
}

impl std::fmt::Display for ApprovalSubmitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AllowAlwaysForbidden => write!(f, "This approval requires Allow Once or Deny."),
            Self::NotPending => write!(f, "No pending approval request"),
            Self::NoLongerActive => write!(f, "Approval is no longer active"),
        }
    }
}

impl std::error::Error for ApprovalSubmitError {}

/// Broadcast when an approval is resolved by any surface, so all surfaces can
/// dismiss their dialog and (for non-originating ones) indicate it was handled
/// elsewhere. Payload: `{ requestId, sessionId?, decision, source }`.
/// A null decision dismisses a stale dialog only. It never authorizes a tool
/// or acknowledges a response that failed to reach its waiter.
pub const EVENT_APPROVAL_RESOLVED: &str = "approval:resolved";

/// Broadcast when an attended approval is REQUESTED (surfaces the dialog).
/// Payload is a serialized [`ApprovalRequest`] (`session_id` is snake_case here,
/// unlike [`EVENT_APPROVAL_RESOLVED`]'s camelCase `sessionId`). The R8-follow-up
/// subagent approval-projection watcher subscribes to both to flip a background
/// subagent's projection label running ⇄ awaiting_approval.
pub const EVENT_APPROVAL_REQUIRED: &str = "approval_required";

fn approval_decision_str(response: ApprovalResponse) -> &'static str {
    match response {
        ApprovalResponse::AllowOnce => "allow_once",
        ApprovalResponse::AllowAlways => "allow_always",
        ApprovalResponse::Deny => "deny",
    }
}

/// Emit the [`EVENT_APPROVAL_RESOLVED`] broadcast. No-op without an event bus.
pub fn emit_approval_resolved(
    request_id: &str,
    session_id: Option<&str>,
    decision: &str,
    source: ApprovalResolutionSource,
) {
    emit_approval_terminal(request_id, session_id, Some(decision), source);
}

fn emit_approval_terminal(
    request_id: &str,
    session_id: Option<&str>,
    decision: Option<&str>,
    source: ApprovalResolutionSource,
) {
    if let Some(bus) = crate::globals::get_event_bus() {
        bus.emit(
            EVENT_APPROVAL_RESOLVED,
            serde_json::json!({
                "requestId": request_id,
                "sessionId": session_id,
                "decision": decision,
                "source": source.as_str(),
            }),
        );
    }
}

/// In-memory entry for a pending approval. The complete request is retained so
/// owner surfaces can reconstruct a missed dialog after reload / transport
/// resync instead of relying on a lossy event stream.
struct PendingApprovalEntry {
    sender: tokio::sync::oneshot::Sender<ApprovalResponse>,
    request: ApprovalRequest,
}

impl PendingApprovalEntry {
    fn is_strict(&self) -> bool {
        self.request
            .reason
            .as_ref()
            .is_some_and(|reason| reason.kind.is_strict())
    }
}

/// Global approval request registry
static PENDING_APPROVALS: OnceLock<TokioMutex<HashMap<String, PendingApprovalEntry>>> =
    OnceLock::new();

type ApprovalRequestForwarder = Arc<dyn Fn(&ApprovalRequest) -> bool + Send + Sync>;

static APPROVAL_REQUEST_FORWARDER: OnceLock<RwLock<Option<ApprovalRequestForwarder>>> =
    OnceLock::new();

fn approval_request_forwarder() -> &'static RwLock<Option<ApprovalRequestForwarder>> {
    APPROVAL_REQUEST_FORWARDER.get_or_init(|| RwLock::new(None))
}

/// Register an out-of-process attended approval surface such as ACP stdio.
/// The forwarder only receives requests that already passed Hope policy and
/// hooks; returning `false` resolves the request as a fail-closed denial.
pub fn set_approval_request_forwarder(forwarder: Option<ApprovalRequestForwarder>) {
    *approval_request_forwarder()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = forwarder;
}

fn forward_approval_request(request: &ApprovalRequest) -> Option<bool> {
    approval_request_forwarder()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .map(|forwarder| forwarder(request))
}

fn get_pending_approvals() -> &'static TokioMutex<HashMap<String, PendingApprovalEntry>> {
    PENDING_APPROVALS.get_or_init(|| TokioMutex::new(HashMap::new()))
}

// ── R8: background-job approval bridge ────────────────────────────────────
// A backgrounded tool job runs its dispatch on a dedicated OS thread with a
// current-thread runtime (`async_jobs::spawn::start_runner`). When that
// dispatch reaches an *attended* approval gate it blocks on the oneshot below —
// the job is genuinely parked waiting for a human, not "running". This
// thread-local lets the job runner observe that park/resume around the wait so
// it can flip the job row Running ⇄ AwaitingApproval (R8) WITHOUT `tools` taking
// a dependency on `async_jobs`: the runner installs closures that call back into
// the job DB. Only set on a job-runner thread (`BackgroundApprovalScope`); a
// no-op everywhere else (foreground turns, subagent runtimes), so foreground and
// subagent approvals are unaffected.

/// Park/resume hooks a background-job runner installs for the duration of its
/// dispatch. See module-level R8 note.
pub struct BackgroundApprovalBridge {
    /// Called right before blocking on an attended approval, with the pending
    /// `request_id` (so a later cancel of the parked job can dismiss the
    /// orphaned dialog). Flips the owning job Running → AwaitingApproval.
    pub on_park: Box<dyn Fn(&str)>,
    /// Called once the wait ends (resolved, timed out, or the future was dropped
    /// by a cancel — the [`BgResumeGuard`] Drop is the single revert point so a
    /// cancel that drops the future mid-await still un-parks the row). `origin`
    /// is `Some` only on a proceed outcome so the runner can correct the job's
    /// `approval_origin` audit column; `None` on deny / timeout-deny / drop (the
    /// job settles terminal anyway). Reverts AwaitingApproval → Running.
    pub on_resume: Box<dyn Fn(Option<ApprovalOrigin>)>,
}

thread_local! {
    static BG_APPROVAL_BRIDGE: std::cell::RefCell<Option<BackgroundApprovalBridge>> =
        const { std::cell::RefCell::new(None) };
}

/// RAII installer for the background-approval bridge on the current job-runner
/// thread. Cleared on drop so a thread can never leak a stale bridge. Held for
/// the whole `run_job_to_completion` body by the job runner.
pub struct BackgroundApprovalScope;

impl BackgroundApprovalScope {
    pub fn new(bridge: BackgroundApprovalBridge) -> Self {
        BG_APPROVAL_BRIDGE.with(|c| *c.borrow_mut() = Some(bridge));
        Self
    }
}

impl Drop for BackgroundApprovalScope {
    fn drop(&mut self) {
        BG_APPROVAL_BRIDGE.with(|c| *c.borrow_mut() = None);
    }
}

fn notify_bg_park(request_id: &str) {
    BG_APPROVAL_BRIDGE.with(|c| {
        if let Some(b) = c.borrow().as_ref() {
            (b.on_park)(request_id);
        }
    });
}

fn notify_bg_resume(origin: Option<ApprovalOrigin>) {
    BG_APPROVAL_BRIDGE.with(|c| {
        if let Some(b) = c.borrow().as_ref() {
            (b.on_resume)(origin);
        }
    });
}

/// RAII guard that calls [`notify_bg_resume`] exactly once on drop — covering
/// the resolved / timeout paths (which set `origin` first) AND the cancel path
/// (the awaiting future is dropped mid-poll, so no match arm runs; the guard's
/// Drop still un-parks the job). A no-op when no bridge is installed.
struct BgResumeGuard {
    origin: Option<ApprovalOrigin>,
}

impl BgResumeGuard {
    fn new() -> Self {
        Self { origin: None }
    }
}

impl Drop for BgResumeGuard {
    fn drop(&mut self) {
        notify_bg_resume(self.origin);
    }
}

/// R8: dismiss the now-orphaned approval dialog for a backgrounded job that was
/// cancelled while parked. Called from the job runner's `on_resume` (which fires
/// when the parked dispatch future is dropped by the cancel) — i.e. AFTER the
/// `select!` has already chosen the cancel branch, so removing the registry
/// entry here can never race the dispatch into a spurious "denied" completion.
///
/// Removes the pending entry **only if still present**: on an approve / deny /
/// timeout the entry was already cleared by `submit_approval_response` / the
/// timeout path, so this is a no-op and emits nothing. It is present only on the
/// cancel path — there we remove it (clearing the "needs your response" badge),
/// then broadcast `approval:resolved` so every surface dismisses its dialog and
/// the IM listener clears its `TEXT_PENDING` entry. Returns whether it dismissed.
///
/// Best-effort under `try_lock` (the caller is a sync Drop on the job thread); a
/// contended lock leaves the inert entry to be GC'd on the next submit/cleanup.
pub fn dismiss_parked_job_approval(request_id: &str, session_id: Option<&str>) -> bool {
    let removed = match PENDING_APPROVALS.get() {
        Some(approvals) => match approvals.try_lock() {
            Ok(mut pending) => pending.remove(request_id).is_some(),
            Err(_) => false,
        },
        None => false,
    };
    if removed {
        emit_approval_resolved(
            request_id,
            session_id,
            "deny",
            ApprovalResolutionSource::JobCancelled,
        );
        emit_pending_interactions_changed(session_id);
    }
    removed
}

/// True iff an approval is currently registered and awaiting a human decision
/// for `session_id`. Used by `subagent` spawn_and_wait to tell the parent the
/// child is **paused on an approval** rather than merely "backgrounded" (D6 /
/// DEADLOCK-5). A pending child approval only persists where it can actually be
/// answered — unattended surfaces fail-close instead of registering one.
pub(crate) async fn session_has_pending_approval(session_id: &str) -> bool {
    let pending = get_pending_approvals().lock().await;
    pending
        .values()
        .any(|e| e.request.session_id.as_deref() == Some(session_id))
}

/// Return the request ids of every pending approval owned by `session_id`.
/// Used by the IM eviction watcher (G5 / SURFACE-4) to deny each pending
/// approval when the owning chat is taken over — there is no reverse index, so
/// this scans the registry (the pending set is tiny in practice).
pub async fn pending_request_ids_for_session(session_id: &str) -> Vec<String> {
    let pending = get_pending_approvals().lock().await;
    pending
        .iter()
        .filter(|(_, e)| e.request.session_id.as_deref() == Some(session_id))
        .map(|(rid, _)| rid.clone())
        .collect()
}

/// Per-session aggregate over the pending-approval registry: count plus the
/// earliest not-yet-expired deadline (and that request's full timeout span)
/// for the sidebar countdown badge.
#[derive(Debug, Clone, Copy, Default)]
pub struct SessionApprovalAgg {
    pub count: i64,
    /// Earliest `timeout_at_ms` among pending approvals that carry a timeout
    /// and have not already passed it. `None` when every pending approval
    /// waits indefinitely.
    pub min_deadline_ms: Option<i64>,
    /// `timeout_at_ms - created_at_ms` of the request behind
    /// `min_deadline_ms`; `None` iff `min_deadline_ms` is.
    pub min_deadline_total_ms: Option<i64>,
}

/// Aggregate pending approvals grouped by session id. Approvals registered
/// without a session id (e.g. global commands triggered outside any chat) are
/// skipped. Already-expired deadlines (timeout task racing cleanup) are
/// treated as having no deadline so the countdown never renders negative.
pub async fn pending_approvals_per_session() -> HashMap<String, SessionApprovalAgg> {
    let pending = get_pending_approvals().lock().await;
    let now_ms = chrono::Utc::now().timestamp_millis();
    let mut out: HashMap<String, SessionApprovalAgg> = HashMap::new();
    for entry in pending.values() {
        let Some(sid) = entry.request.session_id.as_ref() else {
            continue;
        };
        let agg = out.entry(sid.clone()).or_default();
        agg.count += 1;
        if let Some(deadline) = entry.request.timeout_at_ms {
            if deadline > now_ms && agg.min_deadline_ms.is_none_or(|cur| deadline < cur) {
                agg.min_deadline_ms = Some(deadline);
                agg.min_deadline_total_ms = Some((deadline - entry.request.created_at_ms).max(1));
            }
        }
    }
    out
}

/// Return an authoritative snapshot of every pending approval visible to an
/// owner surface. Events remain the low-latency path; this snapshot is the
/// recovery path for renderer reloads, WebSocket gaps, and ambiguous submits.
pub async fn list_pending_approval_requests() -> Vec<ApprovalRequest> {
    let pending = get_pending_approvals().lock().await;
    let server_now_ms = chrono::Utc::now().timestamp_millis();
    let mut requests: Vec<_> = pending
        .values()
        .map(|entry| {
            let mut request = entry.request.clone();
            request.server_now_ms = server_now_ms;
            request
        })
        .collect();
    requests.sort_by(|a, b| {
        a.created_at_ms
            .cmp(&b.created_at_ms)
            .then_with(|| a.request_id.cmp(&b.request_id))
    });
    requests
}

/// Return the originating session id for a pending approval request.
///
/// Used by IM button callbacks to verify that the click came from the same
/// channel conversation that received the approval prompt before submitting
/// the tool response.
pub async fn pending_approval_session_id(request_id: &str) -> Result<Option<String>> {
    let pending = get_pending_approvals().lock().await;
    pending
        .get(request_id)
        .map(|entry| entry.request.session_id.clone())
        .ok_or_else(|| anyhow::anyhow!("No pending approval request: {}", request_id))
}

/// Whether the pending request may create a persistent allowlist grant. ACP
/// and other external surfaces must call this rather than trusting a returned
/// option id from an untrusted client.
pub async fn pending_approval_allows_always(request_id: &str) -> bool {
    let pending = get_pending_approvals().lock().await;
    pending
        .get(request_id)
        .is_some_and(|entry| !entry.request.incognito && !entry.is_strict())
}

/// Submit an approval response from a given surface (GUI / HTTP / IM).
///
/// On success broadcasts [`EVENT_APPROVAL_RESOLVED`] so other surfaces dismiss
/// their dialog. Returns:
/// - `Err(AllowAlwaysForbidden)` for an invalid persistent grant on a strict
///   request. No decision is delivered and the original deadline still applies.
/// - `Err(NotPending)` when no pending approval matches (already resolved /
///   timed out / evicted) — HTTP maps to 410.
/// - `Err(NoLongerActive)` when the entry existed but its receiver was already
///   dropped (the awaiting tool future is gone): the decision had no effect, so
///   surface a clear error instead of a false success (PENDING-1).
pub async fn submit_approval_response(
    request_id: &str,
    response: ApprovalResponse,
    source: ApprovalResolutionSource,
) -> std::result::Result<(), ApprovalSubmitError> {
    let mut pending = get_pending_approvals().lock().await;
    // Check under the same lock as removal. An outdated client must not turn
    // an unavailable option into one successful click or menu command.
    if response == ApprovalResponse::AllowAlways
        && pending
            .get(request_id)
            .is_some_and(|entry| entry.is_strict() && !entry.sender.is_closed())
    {
        return Err(ApprovalSubmitError::AllowAlwaysForbidden);
    }
    let Some(entry) = pending.remove(request_id) else {
        return Err(ApprovalSubmitError::NotPending);
    };
    let session_id = entry.request.session_id.clone();
    crate::personal_assistant::attention::signals::close_handoff_later(request_id);
    let delivered = entry.sender.send(response).is_ok();
    drop(pending);
    emit_pending_interactions_changed(session_id.as_deref());
    // The entry was removed above, so every surface showing this request must
    // dismiss — broadcast resolved even when the receiver was already gone
    // (NoLongerActive). Otherwise a dialog mirrored on another surface (IM / a
    // second GUI) lingers until an unrelated event. The submitter still gets the
    // NoLongerActive error below so it knows its click had no effect (PENDING-1).
    // A timeout may have dropped the receiver before removing the entry.
    // Preserve dismissal, but never broadcast the attempted grant as effective.
    emit_approval_terminal(
        request_id,
        session_id.as_deref(),
        delivered.then(|| approval_decision_str(response)),
        source,
    );
    if !delivered {
        return Err(ApprovalSubmitError::NoLongerActive);
    }
    Ok(())
}

/// Deny and resolve every pending approval owned by `session_id`. Called by the
/// session cleanup watcher when a session is deleted / purged so the blocked
/// tool turn unblocks instead of hanging forever, and every surface dismisses
/// its dialog (DELETE-1 / INCOG-4). Returns the number of approvals denied.
pub async fn deny_pending_for_session(session_id: &str, source: ApprovalResolutionSource) -> usize {
    // Drain matching entries under the lock, then send/emit after releasing it
    // (the receiver side and bus subscribers must not run while we hold it).
    let drained: Vec<(String, PendingApprovalEntry)> = {
        let mut pending = get_pending_approvals().lock().await;
        let ids: Vec<String> = pending
            .iter()
            .filter(|(_, e)| e.request.session_id.as_deref() == Some(session_id))
            .map(|(k, _)| k.clone())
            .collect();
        ids.into_iter()
            .filter_map(|id| pending.remove(&id).map(|e| (id, e)))
            .collect()
    };
    if drained.is_empty() {
        return 0;
    }
    let count = drained.len();
    let mut cleanup_request_ids = Vec::with_capacity(count);
    for (request_id, entry) in drained {
        crate::personal_assistant::attention::signals::close_handoff_later(&request_id);
        let delivered = entry.sender.send(ApprovalResponse::Deny).is_ok();
        emit_approval_terminal(
            &request_id,
            Some(session_id),
            delivered.then_some("deny"),
            source,
        );
        cleanup_request_ids.push(request_id);
    }
    emit_pending_interactions_changed(Some(session_id));

    // Publish every terminal event before the first blocking IM cleanup. Stop
    // bounds this whole routine with a timeout; if cleanup stalls, cancelling
    // here is safe because the approval is already denied and every surface
    // has already been told to dismiss it. EventBus delivery is best-effort
    // and the IM listener can lag, so clear its text-reply state directly as
    // a best-effort guard against a stale prompt capturing a later chat msg.
    for request_id in cleanup_request_ids {
        crate::channel_hooks::drop_approval_by_request_id(&request_id).await;
    }
    count
}

/// Deny every pending approval, including requests without a session id. Used
/// by the legacy/global Stop action so no orphan prompt can later authorize a
/// tool after the user has stopped all active work.
pub async fn deny_all_pending(source: ApprovalResolutionSource) -> usize {
    let drained: Vec<(String, PendingApprovalEntry)> = {
        let mut pending = get_pending_approvals().lock().await;
        pending.drain().collect()
    };
    if drained.is_empty() {
        return 0;
    }
    let count = drained.len();
    let mut cleanup_request_ids = Vec::with_capacity(count);
    for (request_id, entry) in drained {
        crate::personal_assistant::attention::signals::close_handoff_later(&request_id);
        let session_id = entry.request.session_id;
        let delivered = entry.sender.send(ApprovalResponse::Deny).is_ok();
        emit_approval_terminal(
            &request_id,
            session_id.as_deref(),
            delivered.then_some("deny"),
            source,
        );
        emit_pending_interactions_changed(session_id.as_deref());
        cleanup_request_ids.push(request_id);
    }
    // Keep global Stop cancellation-safe for the same reason as the
    // per-session path above: terminal events are non-negotiable; IM's
    // secondary text-reply cleanup is bounded best effort.
    for request_id in cleanup_request_ids {
        crate::channel_hooks::drop_approval_by_request_id(&request_id).await;
    }
    count
}

/// Broadcast to the frontend that some session's pending-interaction count
/// likely changed so the sidebar should reload its list. Payload carries an
/// optional `session_id` for clients that want to optimise; a missing id means
/// "any session, please refresh".
pub fn emit_pending_interactions_changed(session_id: Option<&str>) {
    if let Some(bus) = crate::globals::get_event_bus() {
        let payload = match session_id {
            Some(sid) => serde_json::json!({ "sessionId": sid }),
            None => serde_json::json!({}),
        };
        bus.emit("session_pending_interactions_changed", payload);
    }
    crate::pet::emit_activity_changed();
}

/// Allowlist: command prefixes that are auto-approved
static COMMAND_ALLOWLIST: OnceLock<TokioMutex<Vec<String>>> = OnceLock::new();

fn get_allowlist() -> &'static TokioMutex<Vec<String>> {
    COMMAND_ALLOWLIST.get_or_init(|| {
        let list = load_allowlist().unwrap_or_default();
        TokioMutex::new(list)
    })
}

fn allowlist_path() -> std::path::PathBuf {
    crate::paths::root_dir()
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
        .join("exec-approvals.json")
}

fn load_allowlist() -> Result<Vec<String>> {
    let path = allowlist_path();
    if path.exists() {
        let data = std::fs::read_to_string(&path)?;
        Ok(serde_json::from_str(&data)?)
    } else {
        Ok(Vec::new())
    }
}

/// Check if command is in the allowlist
pub(crate) async fn is_command_allowed(command: &str) -> bool {
    let list = get_allowlist().lock().await;
    let cmd_trimmed = command.trim();
    list.iter()
        .any(|pattern| cmd_trimmed.starts_with(pattern) || cmd_trimmed == *pattern)
}

pub fn approval_timeout_secs() -> u64 {
    let cfg = crate::config::cached_config();
    if cfg.permission.approval_timeout_enabled {
        cfg.permission.approval_timeout_secs
    } else {
        0
    }
}

pub(crate) fn approval_timeout_action() -> crate::config::ApprovalTimeoutAction {
    crate::config::cached_config()
        .permission
        .approval_timeout_action
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApprovalCheckError {
    RequestSerialization,
    EventBusUnavailable,
    Cancelled,
    TimedOut {
        timeout_secs: u64,
        /// The approval reason was strict (forbids AllowAlways). F2/F3 force a
        /// deny on timeout regardless of `approval_timeout_action` — a strict
        /// reason must never auto-proceed unattended. Epic F (TIMEOUT-1).
        strict: bool,
        /// Effective action captured when the prompt was registered. This avoids
        /// a settings change mid-wait making execution disagree with the event/UI.
        action: crate::config::ApprovalTimeoutAction,
    },
    /// No human could answer this prompt (cron / headless-no-client / ACP-no-
    /// capability / subagent-no-parent-surface) and `unattendedApprovalAction`
    /// is `deny`. Fail-closed without blocking (Epic D). Callers render it via
    /// [`crate::tools::ToolRejection::denied_unattended`].
    Unattended {
        reason: crate::permission::UnattendedReason,
    },
    /// No human could answer, `unattendedApprovalAction=proceed`, and the reason
    /// was NOT strict — auto-proceed with a weaker-than-click origin. A strict
    /// reason on an unattended surface returns [`Self::Unattended`] (fail-closed
    /// deny) instead, never this. Epic D / F (TIMEOUT-1).
    UnattendedProceed {
        reason: crate::permission::UnattendedReason,
    },
}

impl fmt::Display for ApprovalCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RequestSerialization => write!(f, "Failed to serialize approval request"),
            Self::EventBusUnavailable => write!(f, "EventBus not available for approval events"),
            Self::Cancelled => write!(f, "Approval request cancelled"),
            Self::TimedOut {
                timeout_secs,
                strict,
                ..
            } => {
                if *strict {
                    write!(
                        f,
                        "Approval request timed out ({}s); strict reason — denied",
                        timeout_secs
                    )
                } else {
                    write!(f, "Approval request timed out ({}s)", timeout_secs)
                }
            }
            Self::Unattended { reason } => {
                write!(f, "No one available to approve ({})", reason.explain())
            }
            Self::UnattendedProceed { reason } => {
                write!(
                    f,
                    "No one available to approve; auto-proceeding ({})",
                    reason.explain()
                )
            }
        }
    }
}

/// Whether an unattended approval surface should auto-proceed: only when the
/// user configured `proceed` AND the reason is not strict. A strict reason
/// (forbids AllowAlways — protected path / dangerous command / mac-dangerous /
/// plan-ask) must NEVER auto-proceed when no human can answer; it is force-denied
/// regardless of the configured action, mirroring the strict-timeout rule so the
/// "auto-allow always needs a human" invariant holds on every path (TIMEOUT-1).
/// Pure helper so the security-critical decision is unit-testable without global
/// config / runtime-role state.
fn unattended_effective_proceed(
    action: crate::permission::UnattendedApprovalAction,
    strict: bool,
) -> bool {
    matches!(action, crate::permission::UnattendedApprovalAction::Proceed) && !strict
}

/// Request approval from the user for a command.
/// Emits an EventBus event and waits for the response via oneshot channel.
/// `session_id` is used by the IM channel approval listener to route the
/// request to the correct chat.
pub(crate) async fn check_and_request_approval(
    command: &str,
    cwd: &str,
    session_id: Option<&str>,
    reason: Option<ApprovalReasonPayload>,
    // Internal tool name being gated (`exec`, `write`, …), for the
    // PermissionRequest/PermissionDenied hooks' tool-name matcher. `None` falls
    // back to matching on `command`.
    tool_name: Option<&str>,
    // Structured tool args (official `tool_input`) and the tool_use id that
    // correlates this approval with its PreToolUse/PostToolUse. Both are pure
    // payload fills for the Permission* hooks — borrowed so an unconfigured
    // install never clones them (the clone is past `any_handlers_for`).
    tool_input: Option<&serde_json::Value>,
    tool_use_id: Option<&str>,
    ctx: &crate::tool_defs::ToolExecContext,
) -> std::result::Result<ApprovalResponse, ApprovalCheckError> {
    // Epic D (DEADLOCK-1..5): an `Ask` was decided, but on some entries no human
    // can ever answer it. Resolve the surface BEFORE registering a pending entry
    // or blocking on the oneshot — otherwise the turn / HTTP request / cron run
    // hangs forever and a generic timeout later masks the real cause. This is the
    // single chokepoint for both the exec command gate and the engine Ask path.
    // F1 (TIMEOUT-1) / Epic D: capture strictness up front. A strict reason
    // (protected path / dangerous command / mac-dangerous / plan-ask) must NEVER
    // auto-proceed when no human can answer — whether the surface is unattended
    // up front (here) or the prompt later times out (F2/F3 below). `reason` is
    // moved into the outbound `ApprovalRequest`, so read it before that.
    let strict = reason.as_ref().map(|r| r.kind.is_strict()).unwrap_or(false);

    if let crate::permission::ApprovalSurface::Unattended(unattended) =
        crate::permission::evaluate_approval_surface(session_id)
    {
        let action = crate::config::cached_config()
            .permission
            .unattended_approval_action;
        // A strict reason overrides `proceed` to a fail-closed deny, mirroring the
        // strict-timeout rule (F2/F3) so "auto-allow always needs a human" holds
        // on every path, not just the timeout one (TIMEOUT-1).
        let effective_proceed = unattended_effective_proceed(action, strict);
        // Structured signal for any in-app consumer (cron run telemetry / dashboard
        // / future UI), parallel to `approval_required`. The whole-job timeout no
        // longer masks the cause (D2/D3 fail-close instead of hanging); this makes
        // "a tool needed an approval no one could give" observable, not just prose
        // in the model's reply. `effective` reflects the strict override.
        if let Some(bus) = crate::globals::get_event_bus() {
            bus.emit(
                "approval:unattended",
                serde_json::json!({
                    "session_id": session_id,
                    "reason": unattended.as_str(),
                    "action": match action {
                        crate::permission::UnattendedApprovalAction::Proceed => "proceed",
                        crate::permission::UnattendedApprovalAction::Deny => "deny",
                    },
                    "strict": strict,
                    "effective": if effective_proceed { "proceed" } else { "deny" },
                    "command": command,
                }),
            );
        }
        if effective_proceed {
            app_warn!(
                "tool",
                "approval",
                "Unattended approval surface ({}) for '{}' (session={:?}) — auto-proceeding per unattendedApprovalAction=proceed",
                unattended.as_str(),
                command,
                session_id
            );
            // Weaker-than-click authorization: the caller records it distinctly
            // from a real User grant (audit) and still runs the tool.
            return Err(ApprovalCheckError::UnattendedProceed { reason: unattended });
        }
        if strict && matches!(action, crate::permission::UnattendedApprovalAction::Proceed) {
            app_warn!(
                "permission",
                "strict_unattended_deny",
                "Unattended approval surface ({}) for '{}' (session={:?}) — reason is strict; forcing deny despite unattendedApprovalAction=proceed",
                unattended.as_str(),
                command,
                session_id
            );
        } else {
            app_warn!(
                "tool",
                "approval",
                "Unattended approval surface ({}) for '{}' (session={:?}) — fail-closed deny (no one could approve)",
                unattended.as_str(),
                command,
                session_id
            );
        }
        // Observation hook parity with the user-decline path.
        crate::hooks::fire_permission_denied(
            session_id,
            tool_name,
            tool_input,
            command,
            unattended.as_str(),
            tool_use_id,
        );
        return Err(ApprovalCheckError::Unattended { reason: unattended });
    }

    // PermissionRequest hook (blocking): a hook may `exit 2` / `decision:block`
    // / `decision.behavior:"deny"` to auto-DENY before any prompt is shown.
    // Deny-only — a hook `allow` does NOT auto-approve (that would bypass the
    // user / strict mode); it falls through to the normal prompt. Noop fast path
    // when no PermissionRequest hook is configured.
    {
        let pr_outcome = crate::hooks::dispatch_permission_request(
            session_id,
            tool_name,
            tool_input,
            command,
            tool_use_id,
        )
        .await;
        if let Some(reason) = pr_outcome.block_reason() {
            app_info!(
                "tool",
                "approval",
                "PermissionRequest hook denied approval for '{}'{}",
                command,
                if reason.trim().is_empty() {
                    String::new()
                } else {
                    format!(": {}", reason.trim())
                }
            );
            crate::hooks::fire_permission_denied(
                session_id,
                tool_name,
                tool_input,
                command,
                "policy",
                tool_use_id,
            );
            return Ok(ApprovalResponse::Deny);
        }
    }

    let request_id = create_session_id();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let timeout_secs = approval_timeout_secs();
    let configured_timeout_action = approval_timeout_action();
    let effective_timeout_action = if strict {
        crate::config::ApprovalTimeoutAction::Deny
    } else {
        configured_timeout_action
    };
    let created_at_ms = chrono::Utc::now().timestamp_millis();
    let timeout_at_ms = if timeout_secs == 0 {
        None
    } else {
        let timeout_ms = timeout_secs.saturating_mul(1_000).min(i64::MAX as u64) as i64;
        Some(created_at_ms.saturating_add(timeout_ms))
    };
    // `strict` was captured above (before the unattended check) and is reused
    // here for the timeout force-deny (F2/F3).

    let request = ApprovalRequest {
        request_id: request_id.clone(),
        command: command.to_string(),
        cwd: cwd.to_string(),
        session_id: session_id.map(|s| s.to_string()),
        reason,
        // E5 (INCOG-6): tell the surface to hide AllowAlways for incognito turns.
        incognito: crate::session::is_session_incognito(session_id),
        created_at_ms,
        server_now_ms: created_at_ms,
        timeout_at_ms,
        timeout_secs,
        timeout_action: effective_timeout_action,
        assistant_attention: crate::personal_assistant::attention::signals::classify_context(ctx)
            .await,
    };
    if !request.assistant_attention.is_ordinary() {
        crate::personal_assistant::attention::signals::register_handoff(
            ctx,
            &request_id,
            timeout_at_ms.map(|value| value / 1000),
        )
        .await
        .map_err(|_| ApprovalCheckError::RequestSerialization)?;
    }

    struct AttentionGuard(String);
    impl Drop for AttentionGuard {
        fn drop(&mut self) {
            crate::personal_assistant::attention::signals::close_handoff_later(&self.0);
        }
    }
    let _attention_guard =
        (!request.assistant_attention.is_ordinary()).then(|| AttentionGuard(request_id.clone()));

    // Register the complete request before emitting. A surface that receives a
    // resync immediately after the event can now recover the same payload.
    {
        let mut pending = get_pending_approvals().lock().await;
        pending.insert(
            request_id.clone(),
            PendingApprovalEntry {
                sender: tx,
                request: request.clone(),
            },
        );
    }

    // Emit event to frontend

    if let Some(bus) = crate::globals::get_event_bus() {
        let event_data = match serde_json::to_value(&request) {
            Ok(value) => value,
            Err(_) => {
                let mut pending = get_pending_approvals().lock().await;
                pending.remove(&request_id);
                return Err(ApprovalCheckError::RequestSerialization);
            }
        };
        bus.emit(EVENT_APPROVAL_REQUIRED, event_data);
        // Notification hook (observation): bridge the permission prompt to user
        // scripts / desktop notifications. Fire-and-forget.
        if request.assistant_attention.is_ordinary() {
            crate::hooks::fire_notification(
                session_id.unwrap_or_default(),
                "permission_prompt",
                command,
            );
        }
        // NOTE: the PermissionRequest hook is dispatched (blocking, deny-capable)
        // earlier — before this prompt is built — so it is NOT re-fired here.
        app_info!(
            "tool",
            "approval",
            "Approval requested for command: {} (id: {})",
            command,
            request_id
        );

        if forward_approval_request(&request) == Some(false) {
            let removed = get_pending_approvals().lock().await.remove(&request_id);
            if let Some(entry) = removed {
                crate::personal_assistant::attention::signals::close_handoff_later(&request_id);
                let _ = entry.sender.send(ApprovalResponse::Deny);
            }
            emit_pending_interactions_changed(session_id);
            crate::hooks::fire_permission_denied(
                session_id,
                tool_name,
                tool_input,
                command,
                "approval_forwarding_failed",
                tool_use_id,
            );
            return Ok(ApprovalResponse::Deny);
        }
    } else {
        // No EventBus available, clean up and return error
        let mut pending = get_pending_approvals().lock().await;
        pending.remove(&request_id);
        return Err(ApprovalCheckError::EventBusUnavailable);
    }

    // R8: if this approval is being awaited inside a background-job runner, the
    // job is genuinely parked on a human decision — flip its row to
    // AwaitingApproval for the duration of the wait. `resume_guard`'s Drop is the
    // single revert point (Running on a proceed outcome carried by `origin`,
    // else still reverted to Running and the runner settles it terminal): it
    // fires on resolve, timeout, AND a cancel that drops this future mid-await.
    // Both are no-ops on a foreground / subagent thread (no bridge installed).
    notify_bg_park(&request_id);
    let mut resume_guard = BgResumeGuard::new();

    let wait_result = if timeout_secs == 0 {
        rx.await.map_err(|_| "cancelled")
    } else {
        match tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), rx).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(_)) => Err("cancelled"),
            Err(_) => Err("timeout"),
        }
    };

    crate::personal_assistant::attention::signals::close_handoff_later(&request_id);
    match wait_result {
        Ok(response) => {
            // R8: a user grant (allow once/always) is the real audit origin —
            // hand it to the runner so the job's placeholder `approval_origin`
            // (set at spawn before the gate ran) is corrected. A Deny leaves
            // `origin = None`: the job settles terminal, origin is moot.
            if !matches!(response, ApprovalResponse::Deny) {
                resume_guard.origin = Some(ApprovalOrigin::User);
            }
            if let Some(logger) = crate::get_logger() {
                let response_str = match &response {
                    ApprovalResponse::AllowOnce => "allow_once",
                    ApprovalResponse::AllowAlways => "allow_always",
                    ApprovalResponse::Deny => "deny",
                };
                logger.log("info", "tool", "approval::response",
                    &format!("Approval response: {} for '{}'", response_str, command),
                    Some(serde_json::json!({"command": command, "response": response_str, "request_id": request_id}).to_string()),
                    None, None);
            }
            // PermissionDenied hook (observation): the user declined the prompt.
            // Single chokepoint for every user-facing decline.
            if matches!(response, ApprovalResponse::Deny) {
                crate::hooks::fire_permission_denied(
                    session_id,
                    tool_name,
                    tool_input,
                    command,
                    "user_declined",
                    tool_use_id,
                );
            }
            Ok(response)
        }
        Err("cancelled") => {
            // Drop any IM-side pending entry — if this approval was being
            // surfaced on a channel without buttons, the user would
            // otherwise see the prompt linger forever.
            crate::channel_hooks::drop_approval_by_request_id(&request_id).await;
            if let Some(logger) = crate::get_logger() {
                logger.log(
                    "warn",
                    "tool",
                    "approval::cancelled",
                    &format!("Approval cancelled for '{}'", command),
                    None,
                    None,
                    None,
                );
            }
            Err(ApprovalCheckError::Cancelled)
        }
        Err("timeout") => {
            // Timeout — clean up
            {
                let mut pending = get_pending_approvals().lock().await;
                pending.remove(&request_id);
            }
            emit_pending_interactions_changed(session_id);
            // Drop the IM-side `TEXT_PENDING` entry. The companion
            // `approval_timed_out` event below only carries the user-facing
            // "timed out" notification; cleanup is unconditional so cancel-
            // path and timeout-path stay symmetric.
            crate::channel_hooks::drop_approval_by_request_id(&request_id).await;
            // Notify subscribers so IM and desktop clients can clear stale
            // UI and tell the user the approval expired.
            // Compute the EFFECTIVE timeout decision FIRST. A strict reason
            // (dangerous command / protected path) forces deny even when the
            // configured action is `proceed` (F2/F3 enforce the actual block).
            // BOTH the IM "timed out" notification and the unified
            // `approval:resolved` must reflect this effective decision — emitting
            // the raw config value told the IM user a strict-denied command
            // "continued anyway, side effects already happened", the exact
            // opposite of what occurred.
            let resolved_deny = matches!(
                effective_timeout_action,
                crate::config::ApprovalTimeoutAction::Deny
            );
            if let Some(bus) = crate::globals::get_event_bus() {
                bus.emit(
                    "approval_timed_out",
                    serde_json::json!({
                        "request_id": request_id,
                        "session_id": session_id,
                        "timeout_secs": timeout_secs,
                        "timeout_action": effective_timeout_action,
                        "assistant_attention": request.assistant_attention,
                    }),
                );
            }
            // F4 (TIMEOUT-3 / SURFACE-1): also emit the unified `approval:resolved`
            // so every surface dismisses its dialog symmetrically with the submit
            // path (G6).
            let (decision, resolution_source) = if resolved_deny {
                ("deny", ApprovalResolutionSource::TimeoutDeny)
            } else {
                // R8: a non-strict timeout-proceed authorizes a parked job to run
                // — record the weaker-than-click origin for audit (F6 / TIMEOUT-2).
                resume_guard.origin = Some(ApprovalOrigin::TimeoutProceed);
                ("allow_once", ApprovalResolutionSource::TimeoutProceed)
            };
            emit_approval_resolved(&request_id, session_id, decision, resolution_source);
            if let Some(logger) = crate::get_logger() {
                logger.log(
                    "warn",
                    "tool",
                    "approval::timeout",
                    &format!(
                        "Approval timed out for '{}' after {}s",
                        command, timeout_secs
                    ),
                    None,
                    None,
                    None,
                );
            }
            Err(ApprovalCheckError::TimedOut {
                timeout_secs,
                strict,
                action: effective_timeout_action,
            })
        }
        Err(_) => unreachable!(),
    }
}

/// Test-only drivers for the R8 background-approval bridge. The real driver is
/// `check_and_request_approval`'s attended wait; these let `async_jobs` tests
/// exercise the installed bridge (park → resume) without standing up the full
/// approval flow (event bus + a responder + a pending registry entry).
#[cfg(test)]
pub(crate) fn test_drive_bridge_park(request_id: &str) {
    notify_bg_park(request_id);
}

#[cfg(test)]
pub(crate) fn test_drive_bridge_resume(origin: Option<ApprovalOrigin>) {
    // Mirror the production path: the resume always fires through a guard drop.
    let mut guard = BgResumeGuard::new();
    guard.origin = origin;
    drop(guard);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permission::AskReason;

    /// R8: the background-approval bridge is a thread-local that only fires while
    /// a `BackgroundApprovalScope` is installed (a job-runner thread) and is
    /// cleared on scope drop, so foreground / subagent threads never park a job.
    #[test]
    fn background_approval_bridge_thread_local_park_resume_and_clear() {
        use std::cell::RefCell;
        use std::rc::Rc;

        // No bridge installed → notify is a silent no-op (foreground turns).
        test_drive_bridge_park("none");
        test_drive_bridge_resume(None);

        let parked: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let resumed: Rc<RefCell<Vec<Option<&'static str>>>> = Rc::new(RefCell::new(Vec::new()));
        {
            let p = parked.clone();
            let r = resumed.clone();
            let _scope = BackgroundApprovalScope::new(BackgroundApprovalBridge {
                on_park: Box::new(move |rid: &str| p.borrow_mut().push(rid.to_string())),
                on_resume: Box::new(move |o: Option<ApprovalOrigin>| {
                    r.borrow_mut().push(o.map(|o| o.as_str()))
                }),
            });
            test_drive_bridge_park("req-1");
            test_drive_bridge_resume(Some(ApprovalOrigin::User));
            assert_eq!(parked.borrow().as_slice(), &["req-1".to_string()]);
            assert_eq!(resumed.borrow().as_slice(), &[Some("user")]);
        }
        // Scope dropped → thread-local cleared → further notifies are no-ops.
        test_drive_bridge_park("after");
        test_drive_bridge_resume(Some(ApprovalOrigin::User));
        assert_eq!(parked.borrow().len(), 1, "no park after scope drop");
        assert_eq!(resumed.borrow().len(), 1, "no resume after scope drop");
    }

    /// F1 (TIMEOUT-1): `ApprovalReasonKind::is_strict()` is a serializable mirror
    /// of the canonical `AskReason::forbids_allow_always()`. Assert they agree for
    /// EVERY reason variant so the strict set can never silently drift between the
    /// two representations.
    #[test]
    fn reason_kind_is_strict_matches_ask_reason() {
        let all = [
            AskReason::EditTool,
            AskReason::EditCommand {
                matched_pattern: "rm".into(),
            },
            AskReason::DangerousCommand {
                matched_pattern: "rm -rf".into(),
            },
            AskReason::ProtectedPath {
                matched_path: "/etc".into(),
            },
            AskReason::AgentCustomList,
            AskReason::SmartJudge {
                rationale: "x".into(),
            },
            AskReason::BrowserEvaluate {
                script_preview: "x".into(),
            },
            AskReason::BrowserRawCdp {
                method: "Accessibility.getFullAXTree".into(),
            },
            AskReason::BrowserChromeAccess {
                action: "claim real Chrome tab".into(),
            },
            AskReason::BrowserDownloadAction {
                action: "cancel download 7".into(),
            },
            AskReason::MacControlAction {
                action: "click".into(),
            },
            AskReason::MacControlDangerousAction {
                action: "quit".into(),
            },
            AskReason::ExternalConnectorAction {
                connector: "gmail".into(),
                action: "send message".into(),
            },
            AskReason::PlanModeAsk,
            AskReason::CronDelete,
        ];
        for reason in &all {
            let kind = ApprovalReasonPayload::from(reason).kind;
            assert_eq!(
                kind.is_strict(),
                reason.forbids_allow_always(),
                "strict mismatch for {:?}",
                reason
            );
        }
    }

    /// Red line (TIMEOUT-1): a strict reason must NEVER auto-proceed on an
    /// unattended surface, even when the user configured
    /// `unattendedApprovalAction=proceed` — it is force-denied, exactly like the
    /// strict-timeout path. Non-strict reasons still honor the configured action.
    #[test]
    fn strict_reason_never_auto_proceeds_unattended() {
        use crate::permission::UnattendedApprovalAction::{Deny, Proceed};
        // Non-strict: honor whatever the user configured.
        assert!(unattended_effective_proceed(Proceed, false));
        assert!(!unattended_effective_proceed(Deny, false));
        // Strict: force-denied regardless of the configured action.
        assert!(!unattended_effective_proceed(Proceed, true));
        assert!(!unattended_effective_proceed(Deny, true));
    }

    #[tokio::test]
    async fn mac_control_strict_approval_rejects_always_without_consuming_the_prompt() {
        for (kind, decision) in [
            (
                ApprovalReasonKind::MacControlDangerousAction,
                ApprovalResponse::AllowOnce,
            ),
            (
                ApprovalReasonKind::MacControlDangerousAction,
                ApprovalResponse::Deny,
            ),
            (ApprovalReasonKind::BrowserRawCdp, ApprovalResponse::Deny),
            (
                ApprovalReasonKind::MacControlAction,
                ApprovalResponse::AllowAlways,
            ),
        ] {
            let request_id = format!("mac-approval-{}", create_session_id());
            let session_id = format!("mac-session-{}", create_session_id());
            let (sender, mut receiver) = tokio::sync::oneshot::channel();
            let request = ApprovalRequest {
                request_id: request_id.clone(),
                command: "tool: mac_control".into(),
                cwd: "/tmp".into(),
                session_id: Some(session_id.clone()),
                reason: Some(ApprovalReasonPayload { kind, detail: None }),
                incognito: false,
                created_at_ms: 1_000,
                server_now_ms: 1_000,
                timeout_at_ms: None,
                timeout_secs: 0,
                timeout_action: crate::config::ApprovalTimeoutAction::Deny,
                assistant_attention: Default::default(),
            };
            get_pending_approvals()
                .lock()
                .await
                .insert(request_id.clone(), PendingApprovalEntry { request, sender });
            if kind.is_strict() {
                for source in [
                    ApprovalResolutionSource::Gui,
                    ApprovalResolutionSource::Http,
                ] {
                    let invalid = submit_approval_response(
                        &request_id,
                        ApprovalResponse::AllowAlways,
                        source,
                    )
                    .await;
                    assert_eq!(invalid, Err(ApprovalSubmitError::AllowAlwaysForbidden));
                    assert_eq!(
                        receiver.try_recv(),
                        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                    );
                    assert_eq!(
                        pending_approval_session_id(&request_id)
                            .await
                            .unwrap()
                            .as_deref(),
                        Some(session_id.as_str())
                    );
                }
            }
            submit_approval_response(&request_id, decision, ApprovalResolutionSource::Gui)
                .await
                .unwrap();
            assert_eq!(receiver.await, Ok(decision));
            assert!(pending_approval_session_id(&request_id).await.is_err());
        }
    }

    #[tokio::test]
    async fn pending_snapshot_preserves_deadline_and_user_stop_unblocks_waiter() {
        let request_id = format!("approval-test-{}", create_session_id());
        let session_id = format!("session-test-{}", create_session_id());
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let request = ApprovalRequest {
            request_id: request_id.clone(),
            command: "dangerous test command".into(),
            cwd: "/tmp".into(),
            session_id: Some(session_id.clone()),
            reason: None,
            incognito: false,
            created_at_ms: 1_000,
            server_now_ms: 1_000,
            timeout_at_ms: Some(6_000),
            timeout_secs: 5,
            timeout_action: crate::config::ApprovalTimeoutAction::Deny,
            assistant_attention: Default::default(),
        };
        get_pending_approvals().lock().await.insert(
            request_id.clone(),
            PendingApprovalEntry {
                sender,
                request: request.clone(),
            },
        );

        let snapshot = list_pending_approval_requests().await;
        assert_eq!(
            snapshot
                .iter()
                .find(|candidate| candidate.request_id == request_id)
                .and_then(|candidate| candidate.timeout_at_ms),
            request.timeout_at_ms
        );

        assert_eq!(
            deny_pending_for_session(&session_id, ApprovalResolutionSource::UserStop).await,
            1
        );
        assert_eq!(receiver.await, Ok(ApprovalResponse::Deny));
        assert!(list_pending_approval_requests()
            .await
            .iter()
            .all(|candidate| candidate.request_id != request_id));
    }

    #[tokio::test]
    async fn inactive_approval_dismisses_mirrors_without_publishing_the_attempted_decision() {
        let _serial = crate::channel_hooks::test_seam::serial_guard().lock().await;
        let bus = crate::globals::EVENT_BUS
            .get_or_init(|| std::sync::Arc::new(crate::event_bus::BroadcastEventBus::new(256)));
        let mut events = bus.subscribe();
        for (response, delivered) in [
            (ApprovalResponse::AllowOnce, false),
            (ApprovalResponse::AllowAlways, false),
            (ApprovalResponse::Deny, false),
            (ApprovalResponse::AllowOnce, true),
            (ApprovalResponse::Deny, true),
        ] {
            let request_id = create_session_id();
            let session_id = create_session_id();
            let (sender, mut receiver) = tokio::sync::oneshot::channel();
            let request = serde_json::from_value(serde_json::json!({
                "request_id": request_id,
                "session_id": session_id,
                "command": "test",
                "cwd": "."
            }))
            .unwrap();
            get_pending_approvals()
                .lock()
                .await
                .insert(request_id.clone(), PendingApprovalEntry { sender, request });
            if !delivered {
                // The timeout has dropped the waiter but not removed the entry yet.
                receiver.close();
            }
            let result =
                submit_approval_response(&request_id, response, ApprovalResolutionSource::Gui)
                    .await;
            if delivered {
                assert_eq!(result, Ok(()));
                assert_eq!(receiver.await, Ok(response));
            } else {
                assert_eq!(result, Err(ApprovalSubmitError::NoLongerActive));
                assert!(receiver.await.is_err());
            }
            assert!(!get_pending_approvals()
                .lock()
                .await
                .contains_key(&request_id));
            let payload = std::iter::from_fn(|| events.try_recv().ok())
                .find(|event| {
                    event.name == EVENT_APPROVAL_RESOLVED
                        && event.payload["requestId"] == request_id
                })
                .expect("dismissal must be broadcast even when the tool waiter is gone")
                .payload;
            assert_eq!(payload["sessionId"], session_id);
            assert_eq!(payload["source"], "gui");
            assert_eq!(
                payload.get("decision"),
                Some(&serde_json::json!(
                    delivered.then(|| approval_decision_str(response))
                ))
            );
        }
    }

    #[tokio::test]
    async fn stop_dismisses_an_expired_approval_without_claiming_a_deny() {
        let _serial = crate::channel_hooks::test_seam::serial_guard().lock().await;
        let bus = crate::globals::EVENT_BUS
            .get_or_init(|| std::sync::Arc::new(crate::event_bus::BroadcastEventBus::new(256)));
        let mut events = bus.subscribe();
        let request_id = create_session_id();
        let session_id = create_session_id();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let request = serde_json::from_value(serde_json::json!({
            "request_id": request_id, "session_id": session_id,
            "command": "test", "cwd": "."
        }))
        .unwrap();
        get_pending_approvals()
            .lock()
            .await
            .insert(request_id.clone(), PendingApprovalEntry { sender, request });
        drop(receiver);
        assert_eq!(
            deny_pending_for_session(&session_id, ApprovalResolutionSource::UserStop).await,
            1
        );
        let payload = std::iter::from_fn(|| events.try_recv().ok())
            .find(|event| {
                event.name == EVENT_APPROVAL_RESOLVED && event.payload["requestId"] == request_id
            })
            .unwrap()
            .payload;
        assert_eq!(payload["source"], "user_stop");
        assert_eq!(payload.get("decision"), Some(&serde_json::Value::Null));
    }

    /// AGENTS.md IM-channel 「审批一致性 + fail-closed」红线的 kernel 守卫：
    /// 用户 Stop 时 `deny_pending_for_session` 必须先把每条待决审批的终态事件
    /// （`emit_approval_resolved` + `emit_pending_interactions_changed`）
    /// 全部发布，才能开始调 `channel_hooks::drop_approval_by_request_id`
    /// 那个可能阻塞在 IM 侧锁上的 hook。
    ///
    /// 历史脉络：main `88a31095b` 加了同名 `user_stop_resolves_...` 测试，用
    /// ha-channel `pub(crate) hold_text_pending_lock_for_test` 阻塞真实的
    /// IM `TEXT_PENDING` mutex；拆分第五刀后 kernel 无法跨 crate 引用，测试
    /// 被删。合并 main 时 `ab3b52d16` 抓到了该不变量的一次真实回归（HEAD 侧
    /// 保循环内 hook 调用 + main 侧新加的循环外尾清理并存 = 双调用 + 顺序退
    /// 化）。这里改经 `channel_hooks::test_seam` 直接注入一个阻塞回调，语义
    /// 与旧测试等价，不需要放开 kernel `pub(crate)` 面。
    ///
    /// **同一模式的 `deny_all_pending`**（legacy / 全局 Stop）结构上与
    /// `deny_pending_for_session` 逐字一致（相同的 emit 循环 + 相同的
    /// `cleanup_request_ids` 尾清理），本测试守 fn 里代码模式，两处一起保
    /// ——改一处必改另一处。`deny_all_pending` 会 drain 全局 `PENDING_APPROVALS`
    /// 与并发运行的其它测试相互污染，故不单独立测试。
    #[tokio::test]
    async fn user_stop_emits_all_terminal_events_before_first_im_hook_call() {
        let _serial = crate::channel_hooks::test_seam::serial_guard().lock().await;

        // Ensure the event bus is initialized (idempotent across tests).
        let bus = crate::globals::EVENT_BUS
            .get_or_init(|| {
                let bus: std::sync::Arc<dyn crate::event_bus::EventBus> =
                    std::sync::Arc::new(crate::event_bus::BroadcastEventBus::new(256));
                bus
            })
            .clone();
        let mut events = bus.subscribe();

        // Blocking test hook: first invocation notifies + blocks until we
        // release. Later invocations no-op (channel drained). Whichever
        // request_id the loop cleans first will trip this; we only care that
        // *any* hook call happens after all N emits.
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let started = std::sync::Arc::new(TokioMutex::new(Some(started_tx)));
        let release = std::sync::Arc::new(TokioMutex::new(Some(release_rx)));
        let _hook_guard =
            crate::channel_hooks::test_seam::install(std::sync::Arc::new(move |_req_id| {
                let started = started.clone();
                let release = release.clone();
                Box::pin(async move {
                    if let Some(tx) = started.lock().await.take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = release.lock().await.take() {
                        let _ = rx.await;
                    }
                })
            }));

        // Insert 3 pending approvals for one session (unique request_ids so we
        // don't collide with parallel tests).
        let session_id = format!("session-stop-order-{}", create_session_id());
        let request_ids: Vec<String> = (0..3)
            .map(|_| format!("approval-stop-order-{}", create_session_id()))
            .collect();
        let mut receivers = Vec::with_capacity(3);
        {
            let mut pending = get_pending_approvals().lock().await;
            for req_id in &request_ids {
                let (tx, rx) = tokio::sync::oneshot::channel();
                receivers.push(rx);
                pending.insert(
                    req_id.clone(),
                    PendingApprovalEntry {
                        sender: tx,
                        request: ApprovalRequest {
                            request_id: req_id.clone(),
                            command: "blocked cleanup test".into(),
                            cwd: "/tmp".into(),
                            session_id: Some(session_id.clone()),
                            reason: None,
                            incognito: false,
                            created_at_ms: 1_000,
                            server_now_ms: 1_000,
                            timeout_at_ms: None,
                            timeout_secs: 0,
                            timeout_action: crate::config::ApprovalTimeoutAction::Deny,
                            assistant_attention: Default::default(),
                        },
                    },
                );
            }
        }

        // Fire the deny in background; it will block on the hook after all
        // emits complete.
        let sid = session_id.clone();
        let mut deny_task = tokio::spawn(async move {
            deny_pending_for_session(&sid, ApprovalResolutionSource::UserStop).await
        });

        // Wait for the hook to be entered (i.e., emit loop is fully done and
        // the cleanup loop's first call has arrived and is blocked).
        tokio::time::timeout(std::time::Duration::from_secs(1), started_rx)
            .await
            .expect("hook must be called within 1s")
            .expect("hook started channel intact");

        // All N Deny signals must have arrived on their senders already (sent
        // synchronously in the emit loop before hook is called).
        for rx in receivers {
            let resp = tokio::time::timeout(std::time::Duration::from_millis(50), rx)
                .await
                .expect("sender not dropped");
            assert_eq!(resp.expect("sender resolved"), ApprovalResponse::Deny);
        }

        // All N EVENT_APPROVAL_RESOLVED events must already be queued in the
        // bus subscription (emitted synchronously in the emit loop before hook
        // was called). Drain until we've seen all our request_ids.
        let mut resolved_ids = Vec::new();
        while resolved_ids.len() < 3 {
            let ev = tokio::time::timeout(std::time::Duration::from_millis(200), events.recv())
                .await
                .expect("emit within 200ms")
                .expect("event bus intact");
            if ev.name == EVENT_APPROVAL_RESOLVED {
                if let Some(id) = ev.payload.get("requestId").and_then(|v| v.as_str()) {
                    if request_ids.iter().any(|rid| rid == id) {
                        resolved_ids.push(id.to_string());
                    }
                }
            }
        }
        for rid in &request_ids {
            assert!(
                resolved_ids.contains(rid),
                "expected emit for {rid}, saw {resolved_ids:?}"
            );
        }

        // The deny task must still be blocked on the held hook — that's the
        // whole point (proves the hook runs AFTER emit, not before).
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), &mut deny_task)
                .await
                .is_err(),
            "cleanup should still be waiting on the deliberately held IM hook"
        );

        // Release and verify graceful completion.
        release_tx.send(()).expect("release hook");
        let count = deny_task.await.expect("deny task joined");
        assert_eq!(count, 3);
    }

    /// Sidebar countdown: the per-session aggregate counts every pending
    /// approval but only surfaces the earliest *future* deadline (and that
    /// request's own total span). Timeout-free and already-expired entries
    /// contribute to the count, never to the deadline.
    #[tokio::test]
    async fn per_session_aggregate_picks_earliest_future_deadline() {
        let session_id = format!("session-agg-{}", create_session_id());
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut receivers = Vec::new();
        // (suffix, created_at_ms, timeout_at_ms)
        let entries = [
            ("later", now_ms - 10_000, Some(now_ms + 600_000)),
            ("earliest", now_ms - 5_000, Some(now_ms + 120_000)),
            ("no-timeout", now_ms - 1_000, None),
            ("expired", now_ms - 60_000, Some(now_ms - 1_000)),
        ];
        {
            let mut pending = get_pending_approvals().lock().await;
            for (suffix, created_at_ms, timeout_at_ms) in entries {
                let request_id = format!("approval-agg-{}-{}", suffix, session_id);
                let (sender, receiver) = tokio::sync::oneshot::channel();
                receivers.push(receiver);
                pending.insert(
                    request_id.clone(),
                    PendingApprovalEntry {
                        sender,
                        request: ApprovalRequest {
                            request_id,
                            command: "test".into(),
                            cwd: "/tmp".into(),
                            session_id: Some(session_id.clone()),
                            reason: None,
                            incognito: false,
                            created_at_ms,
                            server_now_ms: created_at_ms,
                            timeout_at_ms,
                            timeout_secs: 0,
                            timeout_action: crate::config::ApprovalTimeoutAction::Deny,
                            assistant_attention: Default::default(),
                        },
                    },
                );
            }
        }

        let agg = pending_approvals_per_session()
            .await
            .remove(&session_id)
            .expect("session aggregated");
        assert_eq!(agg.count, 4);
        assert_eq!(agg.min_deadline_ms, Some(now_ms + 120_000));
        // Total span belongs to the same request that supplied the deadline.
        assert_eq!(agg.min_deadline_total_ms, Some(125_000));

        // Cleanup the global registry so other tests see no leakage.
        assert_eq!(
            deny_pending_for_session(&session_id, ApprovalResolutionSource::UserStop).await,
            4
        );
    }
}
