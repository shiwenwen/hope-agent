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

pub(super) struct Preview<N> {
    pub(super) key: PreviewKey,
    pub(super) bundle: String,
    pub(super) title: String,
    pub(super) window: N,
    pub(super) created: Instant,
    pub(super) cancelled: Cancelled,
}

impl<D: Desktop> Controller<D> {
    pub(super) fn capture(&mut self, key: &PreviewKey) -> MacControlFramePayload {
        self.expire();
        let Some(index) = self
            .previews
            .iter()
            .position(|p| p.key.session == key.session && p.key.id == key.id)
        else {
            return key.frame(PreviewState::Expired);
        };
        let p = &self.previews[index];
        let current = || {
            !(p.cancelled)()
                && p.created.elapsed() < LIFETIME
                && self.desktop.window(&p.bundle, &p.title).as_ref() == Ok(&p.window)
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
        self.inspections
            .retain(|s| s.scope.session_id != key.session || s.window != p.window);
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
