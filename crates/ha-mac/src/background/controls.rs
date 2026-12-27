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
#[derive(Default, Hash)]
pub struct MenuCommand {
    pub identifier: String,
    pub mark: Option<String>,
    pub key: Option<String>,
    pub modifiers: Option<i64>,
    pub virtual_key: Option<i64>,
    pub glyph: Option<i64>,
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
        let (nodes, truncated) = self.desktop.fields(&snapshot.window, stopped)?;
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

    pub(super) fn apply(
        &self,
        s: &Inspection<D::Node>,
        id: &str,
        change: Change,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Outcome, String> {
        let binding = s.fields.iter().find(|f| f.id == id).ok_or(STALE)?;
        let el = &binding.element;
        let window = &s.window;
        // Re-check membership. Removed AX objects can still answer reads.
        let menu = if let Change::Menu(path) = &change {
            let (label, prefix) = path.split_last().ok_or(STALE)?;
            let (entries, truncated) = self.desktop.menu_items(window, prefix, stopped)?;
            let mut hits = entries.into_iter().filter(|(_, item)| &item.label == label);
            let (node, info) = hits.next().ok_or(STALE)?;
            if truncated
                || hits.next().is_some()
                || node != *el
                || !matches!(info.kind, Kind::Menu { command: Some(_) })
                || self.hashes.hash_one((Some(prefix), &info)) != binding.fingerprint
            {
                return Err(STALE.into());
            }
            Some(info)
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
        if let Some(info) = menu {
            // Menus belong to the application. Its own focused window must
            // still be the requested background window at commit time.
            self.desktop.check_menu_window(window)?;
            let before = authorize()?;
            self.desktop.press(el).map_err(|_| UNVERIFIED)?;
            check_focus(before)?;
            return Ok(Outcome::Menu {
                accepted: true,
                verified: self.desktop.press_verified(window, el, &info),
            });
        }
        if let Change::Text(value) = change {
            let current = self.desktop.read(window, el).ok_or(STALE)?;
            if self.hashes.hash_one(&current) != binding.fingerprint {
                return Err(STALE.into());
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
            (Kind::Button { .. }, Change::Click(label)) if info.label == label => {
                let before = authorize()?;
                self.desktop.press(el).map_err(|_| UNVERIFIED)?;
                let verified = self.desktop.press_verified(window, el, &info);
                check_focus(before)?;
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
