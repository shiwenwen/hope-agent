//! Background operations bind one action to a live AX object observed in this
//! conversation. This path must not reuse the frontmost snapshot or input fallbacks.
use std::collections::{hash_map::RandomState, VecDeque};
use std::hash::BuildHasher;
use std::sync::{atomic::Ordering, Arc};
use std::time::{Duration, Instant};

use ha_core::tools::ToolExecContext;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

const MAX_WINDOWS: usize = 16;
pub const MAX_FIELDS: usize = 32;
const LIFETIME: Duration = Duration::from_secs(120);
const STALE: &str =
    "Background target changed or expired. Inspect the window again before editing.";
const HANDOFF: &str = concat!(
    "User took over this window. No action sent. Preview resumes when the window is inactive. ",
    "Inspect again and get fresh approval before writing."
);
const CANCELLED: &str = "Background operation stopped before writing.";
const UNVERIFIED: &str = "Background action attempted but not verified. Do not repeat it automatically. No foreground fallback was used.";

mod controls;
mod editing;
mod preview;
mod request;
mod verification;

use crate::MacControlFramePayload;
pub use controls::{Control, Item, Kind, MenuCommand, MenuEntries};
pub use editing::Selection;
pub use preview::{preview_window, PreviewKey, PreviewState, WindowImage};
use preview::{Handoff, Preview};
use request::Operation;
pub(crate) use request::{route, Request};

#[derive(Clone, PartialEq, Eq)]
struct Scope {
    session_id: String,
    turn_id: Option<String>,
    incognito: bool,
}

type Cancelled = Arc<dyn Fn() -> bool + Send + Sync>;

/// Only the tool handler supplies session identity and cancellation, never model arguments.
pub struct Call {
    request: Request,
    waiting: bool,
    scope: Scope,
    preview_key: PreviewKey,
    cancelled: Cancelled,
}

impl Call {
    fn pending_read(&self) -> Option<Self> {
        let operation = match &self.request.operation {
            Operation::Apply { .. } => return None,
            Operation::Inspect => Operation::Inspect,
            Operation::VisualFind(s) => Operation::VisualFind(s.clone()),
            Operation::MenuList(path) => Operation::MenuList(path.clone()),
        };
        Some(Self {
            request: Request {
                bundle_id: self.request.bundle_id.clone(),
                window_title: self.request.window_title.clone(),
                operation,
            },
            waiting: true,
            scope: self.scope.clone(),
            preview_key: self.preview_key.clone(),
            cancelled: Arc::clone(&self.cancelled),
        })
    }

    fn new(request: Request, ctx: &ToolExecContext) -> Result<Self, String> {
        let session_id = ctx
            .session_id
            .as_ref()
            .filter(|s| !s.is_empty())
            .ok_or("Background controls require an active session.")?;
        let token = ctx.cancellation_token.clone();
        // The per-tool token no longer receives Stop between calls. Keep
        // the exact owning turn's flag, never a later turn in this session.
        let turn_cancel = ha_core::chat_engine::active_turn::current(session_id)
            .filter(|turn| Some(&turn.turn_id) == ctx.turn_id.as_ref())
            .map(|turn| turn.cancel);
        let scope = Scope {
            session_id: session_id.clone(),
            turn_id: ctx.turn_id.clone(),
            incognito: ctx.incognito,
        };
        Ok(Self {
            request,
            waiting: false,
            preview_key: PreviewKey::new(&scope),
            scope,
            cancelled: Arc::new(move || {
                token.as_ref().is_some_and(|t| t.is_cancelled())
                    || turn_cancel
                        .as_ref()
                        .is_some_and(|t| t.load(Ordering::SeqCst))
            }),
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Field {
    field_id: String,
    role: String,
    label: Option<String>,
    characters: usize,
    supports_selection: bool,
    requires_plain_text_rewrite: bool,
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum Outcome {
    Inspect {
        fields: Vec<Field>,
        controls: Vec<Item>,
        truncated: bool,
        expires_in_seconds: u64,
    },
    MenuList {
        items: Vec<Item>,
        truncated: bool,
        expires_in_seconds: u64,
    },
    VisualFind {
        control_id: String,
        visual_method: VisualMethod,
        expires_in_seconds: u64,
    },
    VisualClick {
        accepted: bool,
        verified: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        warning: Option<&'static str>,
    },
    Type {
        changed: bool,
        verified: bool,
    },
    Press {
        changed: bool,
        verified: bool,
    },
    Hotkey {
        accepted: bool,
        verified: bool,
    },
    Click {
        accepted: bool,
        verified: bool,
    },
    Menu {
        accepted: bool,
        verified: bool,
    },
    Scroll {
        changed: bool,
        verified: bool,
        position: f64,
    },
    SetValue {
        changed: bool,
        verified: bool,
    },
}

#[derive(Serialize)]
pub(crate) struct Response {
    #[serde(skip)]
    pub(crate) preview: Option<MacControlFramePayload>,
    supported: bool,
    result: Option<Outcome>,
    error: Option<String>,
}

pub(crate) async fn execute(args: &Value, ctx: &ToolExecContext) -> Result<Response, String> {
    let call = Call::new(Request::parse(args)?, ctx)?;
    let key = call.preview_key.clone();
    let bridge = super::available_bridge();
    let supported = bridge.is_some();
    let result = match &bridge {
        Some(bridge) => bridge.background(call).await,
        None => Err(super::unsupported_reason().into()),
    };
    Ok(match result {
        Ok(result) => {
            let preview = if let Some(bridge) = bridge {
                // The edit has completed. A missing or slow preview must
                // never cause the model to repeat the action.
                preview::fetch(bridge.as_ref(), key.clone()).await
            } else {
                None
            };
            Response {
                supported,
                result: Some(result),
                error: None,
                preview: Some(preview.unwrap_or_else(|| key.frame(PreviewState::Unavailable))),
            }
        }
        Err(error) => {
            let state = if error == HANDOFF {
                PreviewState::TakenOver
            } else {
                PreviewState::Paused
            };
            super::record_error("background", &error);
            Response {
                supported,
                result: None,
                error: Some(error),
                preview: supported.then(|| key.frame(state)),
            }
        }
    })
}

/// No activation, global input or clipboard primitive is available to this adapter.
pub trait Desktop {
    type Node: PartialEq + Clone;
    type Focus: PartialEq;

    /// Resolve exactly one external application and one window with this exact title.
    fn window(&self, bundle_id: &str, title: &str) -> Result<Self::Node, String>;
    /// Fail if the target is now the user's active window or focus is unknown.
    fn foreground_excluding(&self, window: &Self::Node) -> Result<Self::Focus, String>;
    fn fields(
        &self,
        window: &Self::Node,
        stopped: &dyn Fn() -> bool,
    ) -> Result<(Vec<Self::Node>, bool), String>;
    /// Return only live, writable, non-secure text inputs belonging to this window.
    fn read(&self, window: &Self::Node, field: &Self::Node) -> Option<TextField>;
    fn set_value(&self, field: &Self::Node, text: &str) -> Result<(), String>;
    fn set_selection(&self, _field: &Self::Node, _selection: Selection) -> Result<(), String> {
        Err(STALE.into())
    }
    /// WebKit may route AXValue to its internal editor. Require the intended
    /// inactive application's window and the selected field before writing.
    fn web_editor_ready(&self, _window: &Self::Node, _field: &Self::Node) -> bool {
        false
    }
    fn replace_selection(&self, _field: &Self::Node, _text: &str) -> Result<(), String> {
        Err(STALE.into())
    }
    /// True only when the user has taken this specific window. Other errors
    /// (including an unknown focus owner) must never enable automatic resume.
    fn taken_over(&self, _window: &Self::Node) -> bool {
        false
    }
    /// Compare a caller-supplied status to visible, non-editable labels. No
    /// other text leaves the adapter. Unknown differs from definitely absent.
    fn has_label(
        &self,
        _window: &Self::Node,
        _label: &str,
        _stopped: &dyn Fn() -> bool,
    ) -> Option<bool> {
        None
    }
    /// A visual locator must still resolve to a specific safe, pressable
    /// target. The opaque comparison data never goes to the model.
    fn visual_target(
        &self,
        _window: &Self::Node,
        _title: &str,
        _label: &str,
        _expected: Option<&str>,
        _stopped: &dyn Fn() -> bool,
    ) -> Result<(Self::Node, VisualTarget), String> {
        Err("Window-specific visual matching is unavailable.".into())
    }
    fn visual_label(
        &self,
        _window: &Self::Node,
        _title: &str,
        _control_label: &str,
        _expected: &str,
        _stopped: &dyn Fn() -> bool,
    ) -> Option<bool> {
        None
    }
    fn press_visual(
        &self,
        node: &Self::Node,
        target: &VisualTarget,
        stopped: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        if stopped() || target.method != VisualMethod::AxPress {
            return Err(STALE.into());
        }
        self.press(node)
    }
    fn control(&self, _window: &Self::Node, _element: &Self::Node) -> Option<Control> {
        None
    }
    fn press(&self, _node: &Self::Node) -> Result<(), String> {
        Err(STALE.into())
    }
    fn press_verified(&self, window: &Self::Node, node: &Self::Node, before: &Control) -> bool {
        let Kind::Button { state: Some(old) } = &before.kind else {
            return false;
        };
        self.control(window, node).is_some_and(|next| {
            next.role == before.role
                && next.label == before.label
                && next.identifier == before.identifier
                && matches!(next.kind, Kind::Button { state: Some(ref new) } if new != old)
        })
    }
    fn scroll(&self, _node: &Self::Node, _position: f64) -> Result<(), String> {
        Err(STALE.into())
    }
    fn check_application_window(&self, _window: &Self::Node) -> Result<(), String> {
        Err(STALE.into())
    }
    fn menu_items(
        &self,
        _window: &Self::Node,
        _prefix: &[String],
        _stopped: &dyn Fn() -> bool,
    ) -> Result<MenuEntries<Self::Node>, String> {
        Err(STALE.into())
    }
    fn capture_window(&self, _window: &Self::Node, _title: &str) -> Option<WindowImage> {
        None
    }
}

/// Short-lived comparison data. Never serialized or held across requests.
#[derive(Hash, PartialEq, Eq)]
pub struct TextField {
    pub role: String,
    pub label: Option<String>,
    pub identifier: Option<String>,
    pub value: String,
    pub selection: Option<Selection>,
    pub web_field: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Hash, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VisualMethod {
    AxPress,
    WindowEvent,
}

/// Only its keyed fingerprint is kept between visual_find and visual_click.
/// Positions are measured by the adapter, never supplied by a caller.
#[derive(Hash)]
pub struct VisualTarget {
    pub method: VisualMethod,
    pub window_id: u32,
    pub frame: [i64; 4],
    pub position: [i64; 2],
    pub role: String,
    pub identifier: Option<String>,
    pub geometry: [i64; 4],
    pub region: Vec<u8>,
}

struct Binding<N> {
    id: String,
    element: N,
    fingerprint: u64,
}

struct Inspection<N> {
    scope: Scope,
    bundle_id: String,
    title: String,
    window: N,
    fields: Vec<Binding<N>>,
    cancelled: Cancelled,
    created: Instant,
}

struct Controller<D: Desktop> {
    desktop: D,
    inspections: VecDeque<Inspection<D::Node>>,
    previews: VecDeque<Preview<D::Node>>,
    hashes: RandomState,
}

impl<D: Desktop> Controller<D> {
    fn new(desktop: D) -> Self {
        Self {
            desktop,
            inspections: VecDeque::new(),
            previews: VecDeque::new(),
            hashes: RandomState::new(),
        }
    }

    fn expire(&mut self) {
        self.previews
            .retain(|p| p.created.elapsed() < LIFETIME && !(p.cancelled)());
        self.inspections
            .retain(|s| s.created.elapsed() < LIFETIME && !(s.cancelled)());
    }

    fn run(&mut self, call: Call, disconnected: &dyn Fn() -> bool) -> Result<Outcome, String> {
        self.watch_focus();
        let Call {
            scope,
            waiting,
            request,
            cancelled,
            preview_key,
        } = call;
        let stopped = || disconnected() || cancelled();
        if stopped() {
            return Err(CANCELLED.into());
        }
        let Request {
            bundle_id,
            window_title: title,
            operation,
        } = request;
        let existing = self
            .previews
            .iter_mut()
            .find(|p| p.scope == scope && p.bundle == bundle_id && p.title == title);
        if waiting && existing.as_ref().is_none_or(|p| p.key.id != preview_key.id) {
            return Err(STALE.into());
        }
        // A brand new inspection may replace a dead binding. A waiting
        // read or a write must never follow a replacement with the same title.
        let mut retained = None;
        if let Some(p) = existing {
            match p.handoff {
                Handoff::Live if waiting => retained = Some(p.window.clone()),
                Handoff::Live => {}
                Handoff::Closed if waiting || matches!(operation, Operation::Apply { .. }) => {
                    return Err(STALE.into());
                }
                Handoff::Closed => {}
                Handoff::User | Handoff::Settling(_) => {
                    if self.desktop.window(&bundle_id, &title)? != p.window
                        || (p.cancelled)()
                        || stopped()
                    {
                        return Err(STALE.into());
                    }
                    p.key = preview_key;
                    return Err(HANDOFF.into());
                }
            }
        }
        self.previews.retain(|p| p.key.session != scope.session_id);
        let index = self
            .inspections
            .iter()
            .position(|s| s.scope == scope && s.bundle_id == bundle_id && s.title == title);
        // Never rebind a token to a replacement window, even under the same title.
        let (result, window) = match operation {
            Operation::Apply { id, change, expect } => {
                let index = index.ok_or(STALE)?;
                if !self.inspections[index]
                    .fields
                    .iter()
                    .any(|item| item.id == id)
                {
                    return Err(STALE.into());
                }
                let snapshot = self.inspections.remove(index).ok_or(STALE)?;
                if self.desktop.window(&bundle_id, &title)? != snapshot.window {
                    return Err(STALE.into());
                }
                self.desktop.foreground_excluding(&snapshot.window)?;
                let outcome = self.apply(&snapshot, &id, change, expect.as_deref(), &|| {
                    stopped() || (snapshot.cancelled)()
                })?;
                (outcome, snapshot.window)
            }
            Operation::Inspect | Operation::MenuList(_) | Operation::VisualFind(_) => {
                if let Some(index) = index {
                    self.inspections.remove(index);
                }
                let window = self.desktop.window(&bundle_id, &title)?;
                if retained.is_some_and(|previous| previous != window) {
                    return Err(STALE.into());
                }
                self.desktop.foreground_excluding(&window)?;
                let mut snapshot = Inspection {
                    scope: scope.clone(),
                    bundle_id: bundle_id.clone(),
                    title: title.clone(),
                    window: window.clone(),
                    fields: Vec::new(),
                    cancelled: Arc::clone(&cancelled),
                    created: Instant::now(),
                };
                let result = match &operation {
                    Operation::MenuList(prefix) => {
                        self.inspect(&mut snapshot, Some(prefix), &stopped)?
                    }
                    Operation::VisualFind(label) => {
                        self.find_visual(&mut snapshot, label, &stopped)?
                    }
                    _ => self.inspect(&mut snapshot, None, &stopped)?,
                };
                self.desktop.foreground_excluding(&window)?;
                if stopped() {
                    return Err(CANCELLED.into());
                }
                if !snapshot.fields.is_empty() {
                    if self.inspections.len() >= MAX_WINDOWS {
                        self.inspections.pop_front();
                    }
                    self.inspections.push_back(snapshot);
                }
                (result, window)
            }
        };
        if !stopped() {
            if self.previews.len() >= MAX_WINDOWS {
                self.previews.pop_front();
            }
            self.previews.push_back(Preview {
                scope,
                handoff: Handoff::Live,
                key: preview_key,
                bundle: bundle_id,
                title,
                window,
                created: Instant::now(),
                cancelled,
            });
        }
        Ok(result)
    }
}

enum Job {
    Execute(Call, tokio::sync::oneshot::Sender<Result<Outcome, String>>),
    Preview(
        PreviewKey,
        tokio::sync::oneshot::Sender<MacControlFramePayload>,
    ),
}

/// Keep retained AX references on one blocking thread, including their release.
/// Only plain data crosses the queue. A dropped reply cancels a queued edit.
pub struct Worker(std::sync::mpsc::SyncSender<Job>);

impl Worker {
    pub fn start<D: Desktop + 'static>(make: fn() -> D) -> Result<Self, String> {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Job>(4);
        std::thread::Builder::new()
            .name("mac-background-ax".into())
            .spawn(move || {
                use std::sync::mpsc::RecvTimeoutError;
                let mut controller = Controller::new(make());
                loop {
                    let timeout =
                        if controller.inspections.is_empty() && controller.previews.is_empty() {
                            LIFETIME
                        } else {
                            Duration::from_millis(200)
                        };
                    match rx.recv_timeout(timeout) {
                        Ok(Job::Execute(call, reply)) => {
                            let result = controller.run(call, &|| reply.is_closed());
                            let _ = reply.send(result);
                        }
                        Ok(Job::Preview(key, reply)) => {
                            if !reply.is_closed() {
                                let _ = reply.send(controller.capture(&key));
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => controller.watch_focus(),
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .map_err(|_| "Failed to start the macOS background control worker.")?;
        Ok(Self(tx))
    }

    pub async fn preview(&self, key: PreviewKey) -> Result<MacControlFramePayload, String> {
        let (reply, response) = tokio::sync::oneshot::channel();
        self.0
            .try_send(Job::Preview(key, reply))
            .map_err(|_| "Preview unavailable.")?;
        response.await.map_err(|_| "Preview worker stopped.".into())
    }

    pub async fn execute(&self, mut call: Call) -> Result<Outcome, String> {
        // A read may wait briefly for the same window without occupying the
        // AX worker. Never queue a write (or an approval) for replay.
        let start = Instant::now();
        loop {
            let initial = !call.waiting;
            let next = call.pending_read();
            let (reply, response) = tokio::sync::oneshot::channel();
            self.0
                .try_send(Job::Execute(call, reply))
                .map_err(|_| "Background control is busy or unavailable.")?;
            let result = response.await.map_err(|_| {
                "Background control worker stopped. Check the result before retrying."
            })?;
            let Some(read) = next else {
                return result;
            };
            if !matches!(&result, Err(e) if e == HANDOFF)
                || start.elapsed() >= Duration::from_secs(12)
            {
                return result;
            }
            if (read.cancelled)() {
                return Err(CANCELLED.into());
            }
            if initial {
                crate::emit_frame(&read.preview_key.frame(PreviewState::TakenOver));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            call = read;
        }
    }
}

#[cfg(test)]
mod tests;
