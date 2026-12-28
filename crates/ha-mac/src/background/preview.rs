//! The panel can refresh only the short-lived window already bound by a tool
//! call. Never resolve a guessed title or start a display capture on failure.
use super::*;
use crate::{MacControlFramePayload, MacControlScreenshotTarget};
use base64::Engine;

pub struct WindowImage {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, serde::Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PreviewState {
    Live,
    TakenOver,
    Unavailable,
    Paused,
    Expired,
}

#[derive(Clone)]
pub struct PreviewKey {
    pub(super) session: String,
    pub(super) id: String,
}

impl PreviewKey {
    pub(super) fn new(scope: &Scope) -> Self {
        Self {
            session: scope.session_id.clone(),
            id: Uuid::new_v4().simple().to_string(),
        }
    }
    pub(super) fn frame(&self, state: PreviewState) -> MacControlFramePayload {
        MacControlFramePayload {
            session_id: Some(self.session.clone()),
            snapshot_id: self.id.clone(),
            background_state: Some(state),
            target: MacControlScreenshotTarget::Window,
            media_id: None,
            path: None,
            action_id: None,
            jpeg_base64: String::new(),
            width_px: 0,
            height_px: 0,
            display_id: None,
            window_id: None,
            window_title: None,
            bounds_points: None,
            scale: None,
            captured_at: chrono::Utc::now().timestamp_millis(),
            frontmost_app: None,
        }
    }
}

const QUIET: Duration = Duration::from_millis(650);

#[derive(PartialEq, Eq, Clone, Copy)]
pub(super) enum Handoff {
    Live,
    User,
    Settling(Instant),
    Closed,
}

pub(super) struct Preview<N> {
    pub(super) handoff: Handoff,
    pub(super) scope: Scope,
    pub(super) key: PreviewKey,
    pub(super) bundle: String,
    pub(super) title: String,
    pub(super) window: N,
    pub(super) created: Instant,
    pub(super) cancelled: Cancelled,
}

impl<D: Desktop> Controller<D> {
    // Also run while an approval dialog is open. Taking over once invalidates
    // every outstanding binding, including those with a hidden preview.
    pub(super) fn watch_focus(&mut self) {
        self.expire();
        let desktop = &self.desktop;
        self.inspections
            .retain(|s| desktop.foreground_excluding(&s.window).is_ok());
        for p in &mut self.previews {
            if p.handoff == Handoff::Closed {
                continue;
            }
            if desktop.foreground_excluding(&p.window).is_err() {
                p.handoff = if desktop.taken_over(&p.window) {
                    Handoff::User
                } else {
                    Handoff::Closed
                };
                self.inspections.retain(|s| s.window != p.window);
            } else {
                p.handoff = match p.handoff {
                    Handoff::User => Handoff::Settling(Instant::now()),
                    Handoff::Settling(since) if since.elapsed() >= QUIET => Handoff::Live,
                    handoff => handoff,
                };
            }
        }
    }

    pub(super) fn capture(&mut self, key: &PreviewKey) -> MacControlFramePayload {
        self.watch_focus();
        let Some(index) = self
            .previews
            .iter()
            .position(|p| p.key.session == key.session && p.key.id == key.id)
        else {
            return key.frame(PreviewState::Expired);
        };
        let p = &self.previews[index];
        let same_window = || {
            !(p.cancelled)()
                && p.created.elapsed() < LIFETIME
                && self.desktop.window(&p.bundle, &p.title).as_ref() == Ok(&p.window)
        };
        if matches!(p.handoff, Handoff::User | Handoff::Settling(_)) && same_window() {
            return key.frame(PreviewState::TakenOver);
        }
        let current = || {
            p.handoff == Handoff::Live
                && same_window()
                && self.desktop.foreground_excluding(&p.window).is_ok()
        };
        if current() {
            let image = self.desktop.capture_window(&p.window, &p.title);
            // Re-check the retained AX object after the capture as well. If
            // focus moved, discard the pixels before publishing anything.
            if current() {
                if let Some(img) = image {
                    let mut frame = key.frame(PreviewState::Live);
                    frame.jpeg_base64 = base64::engine::general_purpose::STANDARD.encode(img.jpeg);
                    frame.width_px = img.width;
                    frame.height_px = img.height;
                    frame.window_title = Some(p.title.clone());
                    return frame;
                }
                self.previews.remove(index);
                return key.frame(PreviewState::Unavailable);
            }
        }
        self.inspections.retain(|s| s.window != p.window);
        if p.handoff != Handoff::Closed && same_window() && self.desktop.taken_over(&p.window) {
            self.previews[index].handoff = Handoff::User;
            return key.frame(PreviewState::TakenOver);
        }
        self.previews.remove(index);
        key.frame(PreviewState::Paused)
    }
}

/// Restricted desktop-only IPC. The opaque preview ID is generated locally
/// and is never exposed in model arguments or model-visible results.
pub async fn preview_window(
    session_id: String,
    preview_id: String,
) -> Option<MacControlFramePayload> {
    if session_id.is_empty() || preview_id.len() != 32 || Uuid::parse_str(&preview_id).is_err() {
        return None;
    }
    let key = PreviewKey {
        session: session_id,
        id: preview_id,
    };
    fetch(crate::available_bridge()?.as_ref(), key).await
}

pub(super) async fn fetch(
    bridge: &dyn crate::MacControlBridge,
    key: PreviewKey,
) -> Option<MacControlFramePayload> {
    tokio::time::timeout(Duration::from_secs(2), bridge.background_preview(key))
        .await
        .ok()
        .and_then(Result::ok)
}
