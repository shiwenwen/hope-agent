//! Background edits bind a single write to a live AX object observed in this
//! conversation. This path must not reuse the frontmost snapshot or input fallbacks.
use std::collections::{hash_map::RandomState, VecDeque};
use std::hash::BuildHasher;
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
const UNVERIFIED: &str = "Background write attempted but not verified. Inspect before retrying. No foreground fallback was used.";

enum Operation {
    Inspect,
    SetValue { field_id: String, value: String },
}

pub(crate) struct Request {
    bundle_id: String,
    window_title: String,
    operation: Operation,
}

impl Request {
    pub(crate) fn parse(args: &Value) -> Result<Self, String> {
        let text = |key: &str| {
            args.get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
                .ok_or_else(|| format!("mac_control background requires a non-empty {key}."))
        };
        let bundle_id = text("bundleId")?;
        let window_title = text("windowTitle")?;
        if bundle_id.len() > 255
            || !bundle_id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c))
        {
            return Err("Use the exact bundleId of a running application.".into());
        }
        if window_title.len() > 4096 {
            return Err("Background window title is too long.".into());
        }
        if args.as_object().is_some_and(|obj| {
            obj.iter().any(|(key, val)| {
                !val.is_null()
                    && !matches!(
                        key.as_str(),
                        "action" | "op" | "bundleId" | "windowTitle" | "fieldId" | "value"
                    )
            })
        }) {
            return Err(
                "Background edits only accept bundleId, windowTitle, op, fieldId and value.".into(),
            );
        }
        let operation = match args.get("op").and_then(Value::as_str) {
            Some("inspect") if args["fieldId"].is_null() && args["value"].is_null() => {
                Operation::Inspect
            }
            Some("inspect") => {
                return Err("Use fieldId and value only with background.set_value.".into())
            }
            Some("set_value") => {
                let field_id = text("fieldId")?;
                if !field_id
                    .strip_prefix("bg_")
                    .is_some_and(|s| Uuid::parse_str(s).is_ok())
                {
                    return Err("Use the fieldId returned by background.inspect.".into());
                }
                let value = text("value")?;
                if value.len() > 200_000 {
                    return Err("Background text is limited to 200000 UTF-8 bytes.".into());
                }
                Operation::SetValue {
                    field_id: field_id.into(),
                    value: value.into(),
                }
            }
            _ => return Err("mac_control background supports only inspect and set_value.".into()),
        };
        Ok(Self {
            bundle_id: bundle_id.into(),
            window_title: window_title.into(),
            operation,
        })
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Scope {
    session_id: String,
    incognito: bool,
}

/// Only the tool handler supplies session identity and cancellation, never model arguments.
pub struct Call {
    request: Request,
    scope: Scope,
    cancelled: Box<dyn Fn() -> bool + Send + Sync>,
}

impl Call {
    fn new(request: Request, ctx: &ToolExecContext) -> Result<Self, String> {
        let session_id = ctx
            .session_id
            .as_ref()
            .filter(|s| !s.is_empty())
            .ok_or("Background controls require an active session.")?;
        let token = ctx.cancellation_token.clone();
        Ok(Self {
            request,
            scope: Scope {
                session_id: session_id.clone(),
                incognito: ctx.incognito,
            },
            cancelled: Box::new(move || token.as_ref().is_some_and(|t| t.is_cancelled())),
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
        truncated: bool,
        expires_in_seconds: u64,
    },
    SetValue {
        changed: bool,
        verified: bool,
    },
}

#[derive(Serialize)]
pub(crate) struct Response {
    supported: bool,
    result: Option<Outcome>,
    error: Option<String>,
}

pub(crate) async fn execute(args: &Value, ctx: &ToolExecContext) -> Result<Response, String> {
    let call = Call::new(Request::parse(args)?, ctx)?;
    // The AX worker checks only Accessibility at execution time. Avoid the
    // full permission catalog (including the Screen Recording subprocess).
    let bridge = super::available_bridge();
    let supported = bridge.is_some();
    let result = match bridge {
        Some(bridge) => bridge.background(call).await,
        None => Err(super::unsupported_reason().into()),
    };
    Ok(match result {
        Ok(result) => Response {
            supported,
            result: Some(result),
            error: None,
        },
        Err(error) => {
            super::record_error("background", &error);
            Response {
                supported,
                result: None,
                error: Some(error),
            }
        }
    })
}

/// The native adapter deliberately has no activate, click, key or clipboard primitive.
pub trait Desktop {
    type Node: PartialEq;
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
    created: Instant,
}

struct Controller<D: Desktop> {
    desktop: D,
    inspections: VecDeque<Inspection<D::Node>>,
    hashes: RandomState,
}

impl<D: Desktop> Controller<D> {
    fn new(desktop: D) -> Self {
        Self {
            desktop,
            inspections: VecDeque::new(),
            hashes: RandomState::new(),
        }
    }

    fn expire(&mut self) {
        self.inspections
            .retain(|snapshot| snapshot.created.elapsed() < LIFETIME);
    }

    fn run(&mut self, call: Call, disconnected: &dyn Fn() -> bool) -> Result<Outcome, String> {
        self.expire();
        let Call {
            scope,
            request,
            cancelled,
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
        match operation {
            Operation::Inspect => {
                // Even a failed re-inspection supersedes the earlier choice.
                self.inspections
                    .retain(|s| s.scope != scope || s.bundle_id != bundle_id || s.title != title);
                let window = self.desktop.window(&bundle_id, &title)?;
                self.desktop.foreground_excluding(&window)?;
                let (nodes, truncated) = self.desktop.fields(&window, &stopped)?;
                let mut fields = Vec::new();
                let mut bindings = Vec::new();
                for element in nodes {
                    if stopped() {
                        return Err(CANCELLED.into());
                    }
                    let Some(info) = self.desktop.read(&window, &element) else {
                        continue;
                    };
                    let id = format!("bg_{}", Uuid::new_v4().simple());
                    bindings.push(Binding {
                        id: id.clone(),
                        element,
                        fingerprint: self.hashes.hash_one(&info),
                    });
                    fields.push(Field {
                        field_id: id,
                        role: info.role,
                        label: info
                            .label
                            .filter(|s| {
                                !s.is_empty() && (info.value.is_empty() || !s.contains(&info.value))
                            })
                            .map(|s| ha_core::truncate_utf8(&s, 160).to_owned()),
                        characters: info.value.chars().count(),
                    });
                }
                if !bindings.is_empty() {
                    if self.inspections.len() >= MAX_WINDOWS {
                        self.inspections.pop_front();
                    }
                    self.inspections.push_back(Inspection {
                        scope,
                        bundle_id,
                        title,
                        window,
                        fields: bindings,
                        created: Instant::now(),
                    });
                }
                Ok(Outcome::Inspect {
                    fields,
                    truncated,
                    expires_in_seconds: LIFETIME.as_secs(),
                })
            }
            Operation::SetValue { field_id, value } => {
                // Consume the observation even on failure. Never retry a write on
                // an uncertain AX response or relocate by title, index or label.
                let index = self
                    .inspections
                    .iter()
                    .position(|s| {
                        s.scope == scope
                            && s.bundle_id == bundle_id
                            && s.title == title
                            && s.fields.iter().any(|f| f.id == field_id)
                    })
                    .ok_or(STALE)?;
                let snapshot = self.inspections.remove(index).ok_or(STALE)?;
                let binding = snapshot
                    .fields
                    .iter()
                    .find(|f| f.id == field_id)
                    .ok_or(STALE)?;
                let window = self.desktop.window(&bundle_id, &title)?;
                if window != snapshot.window {
                    return Err(STALE.into());
                }
                self.desktop.foreground_excluding(&window)?;
                let element = &binding.element;
                // Some controls outlive removal from AXChildren. Reconfirm
                // membership by object identity, never by the old list index.
                let (live, _) = self.desktop.fields(&window, &stopped)?;
                if !live.contains(element) || self.desktop.window(&bundle_id, &title)? != window {
                    return Err(STALE.into());
                }
                let current = self.desktop.read(&window, element).ok_or(STALE)?;
                if self.hashes.hash_one(&current) != binding.fingerprint {
                    return Err(STALE.into());
                }
                let before = self.desktop.foreground_excluding(&window)?;
                if snapshot.created.elapsed() >= LIFETIME {
                    return Err(STALE.into());
                }
                if stopped() {
                    return Err(CANCELLED.into());
                }
                let changed = current.value != value;
                if changed {
                    self.desktop
                        .set_value(element, &value)
                        .map_err(|_| UNVERIFIED)?;
                    let actual = self.desktop.read(&window, element).ok_or(UNVERIFIED)?;
                    if actual.value != value {
                        return Err(UNVERIFIED.into());
                    }
                    if self.desktop.foreground_excluding(&window).as_ref() != Ok(&before) {
                        return Err("Text verified, but foreground focus changed or could not be confirmed. Do not retry.".into());
                    }
                }
                Ok(Outcome::SetValue {
                    changed,
                    verified: true,
                })
            }
        }
    }
}

type Reply = tokio::sync::oneshot::Sender<Result<Outcome, String>>;

/// Keep retained AX references on one blocking thread, including their release.
/// Only plain data crosses the queue. A dropped reply cancels a queued edit.
pub struct Worker(std::sync::mpsc::SyncSender<(Call, Reply)>);

impl Worker {
    pub fn start<D: Desktop + 'static>(make: fn() -> D) -> Result<Self, String> {
        let (tx, rx) = std::sync::mpsc::sync_channel::<(Call, Reply)>(4);
        std::thread::Builder::new()
            .name("mac-background-ax".into())
            .spawn(move || {
                use std::sync::mpsc::RecvTimeoutError;
                let mut controller = Controller::new(make());
                loop {
                    let timeout = controller
                        .inspections
                        .front()
                        .map(|s| LIFETIME.saturating_sub(s.created.elapsed()))
                        .unwrap_or(LIFETIME);
                    match rx.recv_timeout(timeout) {
                        Ok((call, reply)) => {
                            let result = controller.run(call, &|| reply.is_closed());
                            let _ = reply.send(result);
                        }
                        Err(RecvTimeoutError::Timeout) => controller.expire(),
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .map_err(|_| "Failed to start the macOS background control worker.")?;
        Ok(Self(tx))
    }

    pub async fn execute(&self, call: Call) -> Result<Outcome, String> {
        let (reply, response) = tokio::sync::oneshot::channel();
        self.0
            .try_send((call, reply))
            .map_err(|_| "Background control is busy or unavailable.")?;
        response
            .await
            .map_err(|_| "Background control worker stopped. Check the result before retrying.")?
    }
}

#[cfg(test)]
mod tests;
