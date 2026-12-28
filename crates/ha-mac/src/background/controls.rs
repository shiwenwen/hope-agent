use super::*;
use request::{valid, Change};

/// The native adapter only offers named press targets and bounded scroll bars.
/// Keep state and native identifiers private, including across the model boundary.
#[derive(Hash)]
pub struct Control {
    pub role: String,
    pub label: String,
    pub identifier: Option<String>,
    pub kind: Kind,
}

#[derive(Hash)]
pub enum Kind {
    Button { state: Option<String> },
    Scroll { horizontal: bool, millionths: u32 },
    Menu { command: Option<MenuCommand> },
}

/// AppKit can reuse an AX menu object for a new item at the same index.
/// Bind the exposed command too, without returning it to the model.
#[derive(Default, Hash, PartialEq, Eq)]
pub struct MenuCommand {
    pub identifier: String,
    pub mark: Option<String>,
    pub key: Option<String>,
    pub modifiers: Option<i64>,
    pub virtual_key: Option<i64>,
    pub glyph: Option<i64>,
}

pub(super) fn clipboard_chord(key: &str) -> bool {
    matches!(key, "c" | "x" | "v")
}

impl Control {
    /// Use the command's real key equivalent, never a guessed key code.
    /// AXMenuItemCmdModifiers bits are Shift, Option, Control, NoCommand.
    fn shortcut(&self) -> Option<Vec<String>> {
        let Kind::Menu {
            command: Some(command),
        } = &self.kind
        else {
            return None;
        };
        let flags = command.modifiers?;
        let key = command.key.as_deref()?.to_ascii_lowercase();
        if !(0..8).contains(&flags)
            || key.len() != 1
            || !key.as_bytes()[0].is_ascii_graphic()
            || clipboard_chord(&key)
        {
            return None;
        }
        let mut chord = vec!["cmd".to_owned()];
        for (bit, name) in [(4, "ctrl"), (2, "alt"), (1, "shift")] {
            if flags & bit != 0 {
                chord.push(name.to_owned());
            }
        }
        chord.push(key);
        Some(chord)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    #[serde(skip_serializing_if = "Option::is_none")]
    control_id: Option<String>,
    role: String,
    label: String,
    action: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    position: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    axis: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    keys: Option<Vec<String>>,
}

pub type MenuEntries<N> = (Vec<(N, Control)>, bool);

fn id() -> String {
    format!("bg_{}", Uuid::new_v4().simple())
}

impl<D: Desktop> Controller<D> {
    fn expose_control(
        &self,
        snapshot: &mut Inspection<D::Node>,
        node: D::Node,
        control: Control,
        menu_path: Option<&[String]>,
    ) -> Option<Item> {
        if !valid(&control.label, 256) {
            return None;
        }
        let (action, axis, position) = match control.kind {
            Kind::Button { .. } => ("click", None, None),
            Kind::Menu { command: None } => ("menu_list", None, None),
            Kind::Menu { command: Some(_) } => ("menu", None, None),
            Kind::Scroll {
                horizontal,
                millionths,
            } => (
                "scroll",
                Some(if horizontal { "horizontal" } else { "vertical" }),
                Some(f64::from(millionths) / 1e6),
            ),
        };
        let control_id = (action != "menu_list").then(id);
        if let Some(id) = &control_id {
            snapshot.fields.push(Binding {
                id: id.clone(),
                element: node,
                fingerprint: self.hashes.hash_one((menu_path, &control)),
            });
        }
        Some(Item {
            keys: control.shortcut(),
            control_id,
            role: control.role,
            label: control.label,
            action,
            axis,
            position,
        })
    }

    pub(super) fn inspect(
        &self,
        snapshot: &mut Inspection<D::Node>,
        menu: Option<&[String]>,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Outcome, String> {
        let expires_in_seconds = LIFETIME.as_secs();
        if let Some(prefix) = menu {
            let (items, truncated) = self.desktop.menu_items(&snapshot.window, prefix, stopped)?;
            let items = items
                .into_iter()
                .filter_map(|(node, info)| self.expose_control(snapshot, node, info, Some(prefix)))
                .collect();
            return Ok(Outcome::MenuList {
                items,
                truncated,
                expires_in_seconds,
            });
        }
        let (mut nodes, mut truncated) = self.desktop.fields(&snapshot.window, stopped)?;
        // A newly observed WebKit view can publish its AX children only after
        // the first read. Give empty trees two short, read-only probes. Never
        // focus the web view to expose more nodes, or retry during a write.
        for delay in [100, 300] {
            if !nodes.is_empty() || truncated {
                break;
            }
            for _ in 0..delay / 20 {
                if stopped() {
                    return Err(CANCELLED.into());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if self.desktop.window(&snapshot.bundle_id, &snapshot.title)? != snapshot.window {
                return Err(STALE.into());
            }
            self.desktop.foreground_excluding(&snapshot.window)?;
            (nodes, truncated) = self.desktop.fields(&snapshot.window, stopped)?;
        }
        let mut fields = Vec::new();
        let mut controls = Vec::new();
        for element in nodes {
            if stopped() {
                return Err(CANCELLED.into());
            }
            if let Some(info) = self.desktop.read(&snapshot.window, &element) {
                let field_id = id();
                snapshot.fields.push(Binding {
                    id: field_id.clone(),
                    element,
                    fingerprint: self.hashes.hash_one(&info),
                });
                fields.push(Field {
                    field_id,
                    role: info.role,
                    label: info
                        .label
                        .filter(|s| {
                            !s.is_empty() && (info.value.is_empty() || !s.contains(&info.value))
                        })
                        .map(|s| ha_core::truncate_utf8(&s, 160).to_owned()),
                    characters: info.value.chars().count(),
                    supports_selection: info.selection.is_some(),
                    requires_plain_text_rewrite: info.web_field,
                });
            } else if let Some(info) = self.desktop.control(&snapshot.window, &element) {
                if let Some(item) = self.expose_control(snapshot, element, info, None) {
                    controls.push(item);
                }
            }
        }
        Ok(Outcome::Inspect {
            fields,
            controls,
            truncated,
            expires_in_seconds,
        })
    }

    pub(super) fn find_visual(
        &self,
        s: &mut Inspection<D::Node>,
        label: &str,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Outcome, String> {
        let (element, target) = self
            .desktop
            .visual_target(&s.window, &s.title, label, None, stopped)?;
        let visual_method = target.method;
        let control_id = id();
        s.fields.push(Binding {
            id: control_id.clone(),
            element,
            fingerprint: self.hashes.hash_one(("visual", label, target)),
        });
        Ok(Outcome::VisualFind {
            control_id,
            visual_method,
            expires_in_seconds: LIFETIME.as_secs(),
        })
    }

    pub(super) fn apply(
        &self,
        s: &Inspection<D::Node>,
        id: &str,
        change: Change,
        expect: Option<&str>,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Outcome, String> {
        let binding = s.fields.iter().find(|f| f.id == id).ok_or(STALE)?;
        let el = &binding.element;
        let window = &s.window;
        // Compare before resolving the control again, so an already-present
        // status can never be misreported as evidence of this press.
        if let Some(label) = expect.filter(|_| !matches!(change, Change::VisualClick(..))) {
            if self.desktop.has_label(window, label, stopped) != Some(false) {
                return Err("Expected label already present or its absence cannot be established. Nothing was pressed.".into());
            }
        }
        // Re-check membership. Removed AX objects can still answer reads.
        let mut visual = None;
        let menu = if let Change::Menu { path, keys } = &change {
            let (label, prefix) = path.split_last().ok_or(STALE)?;
            let (entries, truncated) = self.desktop.menu_items(window, prefix, stopped)?;
            let mut hits = entries.into_iter().filter(|(_, item)| &item.label == label);
            let (node, info) = hits.next().ok_or(STALE)?;
            if truncated
                || hits.next().is_some()
                || node != *el
                || !matches!(info.kind, Kind::Menu { command: Some(_) })
                || (keys.is_some() && info.shortcut().as_ref() != keys.as_ref())
                || self.hashes.hash_one((Some(prefix), &info)) != binding.fingerprint
            {
                return Err(STALE.into());
            }
            Some((info, prefix, keys.is_some()))
        } else if let Change::VisualClick(label, method) = &change {
            let (node, target) = self
                .desktop
                .visual_target(window, &s.title, label, expect, stopped)?;
            if node != *el
                || target.method != *method
                || self.hashes.hash_one(("visual", label, &target)) != binding.fingerprint
            {
                return Err(STALE.into());
            }
            visual = Some((label.as_str(), target));
            None
        } else {
            let (live, _) = self.desktop.fields(window, stopped)?;
            if !live.contains(el) {
                return Err(STALE.into());
            }
            None
        };
        if self.desktop.window(&s.bundle_id, &s.title)? != *window {
            return Err(STALE.into());
        }

        let authorize = || {
            let before = self.desktop.foreground_excluding(window)?;
            if s.created.elapsed() >= LIFETIME {
                return Err(STALE.to_string());
            }
            if stopped() {
                return Err(CANCELLED.to_string());
            }
            Ok(before)
        };
        let check_focus = |before: D::Focus| {
            if self.desktop.foreground_excluding(window).as_ref() != Ok(&before) {
                return Err("Action attempted, but foreground focus changed or could not be confirmed. Stop. Do not retry.".to_owned());
            }
            Ok(())
        };
        if let Some((info, prefix, hotkey)) = menu {
            // Menus belong to the application. Its own focused window must
            // still be the requested background window at commit time.
            self.desktop.check_application_window(window)?;
            let before = authorize()?;
            let verified = self.press_once(
                s,
                before,
                stopped,
                false,
                || self.desktop.press(el),
                || match expect {
                    Some(label) => self.desktop.has_label(window, label, stopped),
                    None => self.menu_mark_changed(window, el, prefix, &info, stopped),
                },
            )?;
            return Ok(if hotkey {
                Outcome::Hotkey {
                    accepted: true,
                    verified,
                }
            } else {
                Outcome::Menu {
                    accepted: true,
                    verified,
                }
            });
        }
        if let Some((label, target)) = visual {
            let before = authorize()?;
            let window_event = target.method == VisualMethod::WindowEvent;
            let verified = self.press_once(
                s,
                before,
                stopped,
                window_event,
                || self.desktop.press_visual(el, &target, stopped),
                || {
                    self.desktop
                        .visual_label(window, &s.title, label, expect?, stopped)
                },
            )?;
            return Ok(Outcome::VisualClick {
                accepted: true,
                verified,
                warning: (window_event && !verified).then_some(
                    "The expected window result was not confirmed. Ask the user to check the target window before continuing. Do not repeat the click.",
                ),
            });
        }
        if let Change::Edit(edit) = change {
            return self.edit_field(s, binding, &edit, stopped);
        }
        if let Change::Text(value) = change {
            let current = self.desktop.read(window, el).ok_or(STALE)?;
            if self.hashes.hash_one(&current) != binding.fingerprint {
                return Err(STALE.into());
            }
            if current.web_field && current.value != value {
                return self.edit_field(s, binding, &super::editing::Edit::Replace(value), stopped);
            }
            let before = authorize()?;
            let changed = current.value != value;
            if changed {
                self.desktop.set_value(el, &value).map_err(|_| UNVERIFIED)?;
                let actual = self.desktop.read(window, el).ok_or(UNVERIFIED)?;
                if actual.value != value {
                    return Err(UNVERIFIED.into());
                }
                check_focus(before)?;
            }
            return Ok(Outcome::SetValue {
                changed,
                verified: true,
            });
        }

        let info = self.desktop.control(window, el).ok_or(STALE)?;
        if self.hashes.hash_one((None::<&[String]>, &info)) != binding.fingerprint {
            return Err(STALE.into());
        }
        match (&info.kind, change) {
            (Kind::Button { state }, Change::Click(label)) if info.label == label => {
                let before = authorize()?;
                let verified = self.press_once(
                    s,
                    before,
                    stopped,
                    false,
                    || self.desktop.press(el),
                    || match expect {
                        Some(label) => self.desktop.has_label(window, label, stopped),
                        None => state
                            .as_ref()
                            .map(|_| self.desktop.press_verified(window, el, &info)),
                    },
                )?;
                Ok(Outcome::Click {
                    accepted: true,
                    verified,
                })
            }
            (
                Kind::Scroll {
                    horizontal,
                    millionths,
                },
                Change::Scroll { direction, amount },
            ) => {
                if *horizontal != matches!(direction.as_str(), "left" | "right") {
                    return Err("Use the scroll bar matching the requested axis.".into());
                }
                let old = f64::from(*millionths) / 1e6;
                let delta = if matches!(direction.as_str(), "up" | "left") {
                    -amount
                } else {
                    amount
                };
                let target = (old + delta).clamp(0.0, 1.0);
                let before = authorize()?;
                if old == target {
                    return Ok(Outcome::Scroll {
                        changed: false,
                        verified: true,
                        position: old,
                    });
                }
                self.desktop.scroll(el, target).map_err(|_| UNVERIFIED)?;
                let updated = self.desktop.control(window, el).ok_or(UNVERIFIED)?;
                let Kind::Scroll {
                    horizontal: axis,
                    millionths: actual,
                } = updated.kind
                else {
                    return Err(UNVERIFIED.into());
                };
                let position = f64::from(actual) / 1e6;
                // A scroll view rounds to pixels. Require actual progress in
                // the intended direction as well as proximity to the target.
                if axis != *horizontal
                    || updated.identifier != info.identifier
                    || updated.label != info.label
                    || (position - old) * delta <= 0.0
                    || (position - target).abs() > 0.01
                {
                    return Err(UNVERIFIED.into());
                }
                check_focus(before)?;
                Ok(Outcome::Scroll {
                    changed: true,
                    verified: true,
                    position,
                })
            }
            _ => Err(STALE.into()),
        }
    }
}
