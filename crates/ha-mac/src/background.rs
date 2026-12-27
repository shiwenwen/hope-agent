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
const CANCELLED: &str = "Background operation stopped before writing.";
const UNVERIFIED: &str = "Background action attempted but not verified. Do not repeat it automatically. No foreground fallback was used.";

mod controls;
mod preview;
mod request;

use crate::MacControlFramePayload;
pub use controls::{Control, Item, Kind, MenuCommand, MenuEntries};
use preview::Preview;
pub use preview::{preview_window, PreviewKey, PreviewState, WindowImage};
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
    scope: Scope,
    preview_key: PreviewKey,
    cancelled: Cancelled,
}

impl Call {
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
            super::record_error("background", &error);
            Response {
                supported,
                result: None,
                error: Some(error),
                preview: supported.then(|| key.frame(PreviewState::Paused)),
            }
        }
    })
}

/// No activation, pointer, keyboard or clipboard primitive is available to this adapter.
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
    fn check_menu_window(&self, _window: &Self::Node) -> Result<(), String> {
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
#[derive(Hash)]
pub struct TextField {
    pub role: String,
    pub label: Option<String>,
    pub identifier: Option<String>,
    pub value: String,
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
        self.expire();
        let Call {
            scope,
            request,
            cancelled,
            preview_key,
        } = call;
        let stopped = || disconnected() || cancelled();
        if stopped() {
            return Err(CANCELLED.into());
        }
        self.previews.retain(|p| p.key.session != scope.session_id);
        let Request {
            bundle_id,
            window_title: title,
            operation,
        } = request;
        let index = self
            .inspections
            .iter()
            .position(|s| s.scope == scope && s.bundle_id == bundle_id && s.title == title);
        // Never rebind a token to a replacement window, even under the same title.
        let (result, window) = match operation {
            Operation::Apply { id, change } => {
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
                let outcome = self.apply(&snapshot, &id, change, &|| {
                    stopped() || (snapshot.cancelled)()
                })?;
                (outcome, snapshot.window)
            }
            Operation::Inspect | Operation::MenuList(_) => {
                if let Some(index) = index {
                    self.inspections.remove(index);
                }
                let window = self.desktop.window(&bundle_id, &title)?;
                self.desktop.foreground_excluding(&window)?;
                let mut snapshot = Inspection {
                    scope,
                    bundle_id: bundle_id.clone(),
                    title: title.clone(),
                    window: window.clone(),
                    fields: Vec::new(),
                    cancelled: Arc::clone(&cancelled),
                    created: Instant::now(),
                };
                let menu = match &operation {
                    Operation::MenuList(prefix) => Some(prefix.as_slice()),
                    _ => None,
                };
                let result = self.inspect(&mut snapshot, menu, &stopped)?;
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
                    let timeout = controller
                        .inspections
                        .front()
                        .map(|s| s.created)
                        .into_iter()
                        .chain(controller.previews.front().map(|p| p.created))
                        .min()
                        .map(|start| LIFETIME.saturating_sub(start.elapsed()))
                        .unwrap_or(LIFETIME);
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
                        Err(RecvTimeoutError::Timeout) => controller.expire(),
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

    pub async fn execute(&self, call: Call) -> Result<Outcome, String> {
        let (reply, response) = tokio::sync::oneshot::channel();
        self.0
            .try_send(Job::Execute(call, reply))
            .map_err(|_| "Background control is busy or unavailable.")?;
        response
            .await
            .map_err(|_| "Background control worker stopped. Check the result before retrying.")?
    }
}

#[cfg(test)]
mod tests;
