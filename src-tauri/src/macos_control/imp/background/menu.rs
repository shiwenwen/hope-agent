//! Read the application's existing AXMenuBar without opening any menu.
//! Only a unique, enabled leaf action is offered. Never use AXShowMenu.
use super::super::{action_names, attribute_bool};
use super::*;
use ha_mac::background::{Kind, MenuCommand};
use std::collections::HashSet;

const UNAVAILABLE: &str = "Cannot confirm a unique, enabled application menu for this window.";
const LIMIT: usize = 128;

pub(super) fn owner(window: &Node) -> Result<CfOwned, String> {
    let pid = ax_pid(window.0.as_ptr()).ok_or(UNAVAILABLE)?;
    let app = app_element_for_pid(pid).ok_or(UNAVAILABLE)?;
    let focused = copy_attribute(app.as_ptr(), "AXFocusedWindow").ok_or(UNAVAILABLE)?;
    if !ax_elements_equal(focused.as_ptr(), window.0.as_ptr()) {
        return Err("This application would send its menu command to another window.".into());
    }
    if let Some(main) = optional_attribute(app.as_ptr(), "AXMainWindow")? {
        if !ax_elements_equal(main.as_ptr(), window.0.as_ptr()) {
            return Err(UNAVAILABLE.into());
        }
    }
    // App-wide menus are never background actions within the active app.
    if !matches!(Ax.foreground_excluding(window)?, (_, None)) {
        return Err("Application menus require an inactive target application.".into());
    }
    Ok(app)
}

fn children(parent: &Node, pid: i32) -> Result<Vec<Node>, String> {
    let Some(items) = optional_attribute(parent.0.as_ptr(), "AXChildren")? else {
        return Ok(Vec::new());
    };
    let raw = cf_array_values(items.as_ptr());
    if raw.len() > LIMIT {
        return Err("Too many menu entries to confirm uniqueness safely.".into());
    }
    raw.into_iter()
        .map(|ptr| {
            Node::retain(ptr)
                .filter(|_| ax_pid(ptr) == Some(pid))
                .ok_or_else(|| UNAVAILABLE.to_owned())
        })
        .collect()
}

fn names(
    parent: &Node,
    pid: i32,
    top: bool,
    stopped: &dyn Fn() -> bool,
) -> Result<Vec<(String, Node)>, String> {
    let mut seen = HashSet::new();
    let mut duplicates = HashSet::new();
    let mut entries = Vec::new();
    for node in children(parent, pid)? {
        if stopped() {
            return Err("Menu inspection stopped.".into());
        }
        let raw = node.0.as_ptr();
        let expected = if top { "AXMenuBarItem" } else { "AXMenuItem" };
        if attribute_string(raw, "AXRole").as_deref() != Some(expected) {
            continue;
        }
        let Some(title) = optional_attribute(raw, "AXTitle")? else {
            continue;
        };
        let title = string_value(&title).ok_or(UNAVAILABLE)?;
        if title.trim().is_empty() || (top && matches!(title.as_str(), "Apple" | "")) {
            continue;
        }
        if !seen.insert(title.clone()) {
            duplicates.insert(title);
            continue;
        }
        if attribute_bool(raw, "AXEnabled") == Some(true) {
            entries.push((title, node));
        }
    }
    entries.retain(|(title, _)| !duplicates.contains(title));
    Ok(entries)
}

fn submenu(node: &Node, pid: i32) -> Result<Option<Node>, String> {
    let mut entries = children(node, pid)?;
    if entries.is_empty() {
        return Ok(None);
    }
    if entries.len() != 1
        || attribute_string(entries[0].0.as_ptr(), "AXRole").as_deref() != Some("AXMenu")
    {
        return Err(UNAVAILABLE.into());
    }
    Ok(entries.pop())
}

fn command(raw: AXUIElementRef) -> Option<MenuCommand> {
    let string = |attr| -> Result<Option<String>, ()> {
        optional_attribute(raw, attr)
            .map_err(|_| ())?
            .map(|value| string_value(&value).ok_or(()))
            .transpose()
    };
    let number = |attr| -> Result<Option<i64>, ()> {
        optional_attribute(raw, attr)
            .map_err(|_| ())?
            .map(|value| super::super::cf_value_i64(value.as_ptr()).ok_or(()))
            .transpose()
    };
    // A label and an AX reference alone cannot distinguish a rebuilt item
    // at the same index. AppKit exposes the selector as AXIdentifier.
    let identifier = string("AXIdentifier").ok()??;
    if identifier.trim().is_empty() {
        return None;
    }
    Some(MenuCommand {
        identifier,
        mark: string("AXMenuItemMarkChar").ok()?,
        key: string("AXMenuItemCmdChar").ok()?,
        modifiers: number("AXMenuItemCmdModifiers").ok()?,
        virtual_key: number("AXMenuItemCmdVirtualKey").ok()?,
        glyph: number("AXMenuItemCmdGlyph").ok()?,
    })
}

pub(super) fn items(
    window: &Node,
    prefix: &[String],
    stopped: &dyn Fn() -> bool,
) -> Result<MenuEntries<Node>, String> {
    let app = owner(window)?;
    let pid = ax_pid(app.as_ptr()).ok_or(UNAVAILABLE)?;
    let mut menu = copy_attribute(app.as_ptr(), "AXMenuBar")
        .and_then(|bar| Node::retain(bar.as_ptr()))
        .ok_or(UNAVAILABLE)?;
    for (i, part) in prefix.iter().enumerate() {
        let (_, entry) = names(&menu, pid, i == 0, stopped)?
            .into_iter()
            .find(|(title, _)| title == part)
            .ok_or(UNAVAILABLE)?;
        menu = submenu(&entry, pid)?.ok_or(UNAVAILABLE)?;
    }
    let mut result = Vec::new();
    for (label, entry) in names(&menu, pid, prefix.is_empty(), stopped)? {
        if stopped() {
            return Err("Menu inspection stopped.".into());
        }
        let raw = entry.0.as_ptr();
        let nested = submenu(&entry, pid)?.is_some();
        if !nested && (prefix.is_empty() || !action_names(raw).iter().any(|s| s == "AXPress")) {
            continue;
        }
        let command = if nested {
            None
        } else if let Some(command) = command(raw) {
            Some(command)
        } else {
            continue;
        };
        let item = Control {
            role: if prefix.is_empty() {
                "AXMenuBarItem"
            } else {
                "AXMenuItem"
            }
            .into(),
            label,
            identifier: None,
            kind: Kind::Menu { command },
        };
        result.push((entry, item));
    }
    Ok((result, false))
}
