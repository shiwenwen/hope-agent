//! Read public UI metadata only. Any gap in the bounded walk means unknown,
//! never evidence that a status was absent before a write.
use super::super::{CFArrayGetCount, CFArrayGetTypeID};
use super::*;

pub(super) fn flag(raw: AXUIElementRef, key: &str) -> Option<bool> {
    match optional_attribute(raw, key).ok()? {
        None => Some(false),
        Some(v) => cf_bool(v.as_ptr()),
    }
}

pub(super) fn walk(
    window: &Node,
    stopped: &dyn Fn() -> bool,
    mut visit: impl FnMut(&Node, &str, bool) -> Option<bool>,
) -> Option<()> {
    let pid = ax_pid(window.0.as_ptr())?;
    let mut budget = 500usize;
    let mut pending = vec![(window.clone(), 0)];
    while let Some((node, depth)) = pending.pop() {
        if stopped() || depth > 16 || budget == 0 {
            return None;
        }
        budget -= 1;
        let raw = node.0.as_ptr();
        if ax_pid(raw) != Some(pid) {
            return None;
        }
        let role = attribute_string(raw, "AXRole")?;
        if flag(raw, "AXHidden")? {
            continue;
        }
        let private = text_role(&role) || flag(raw, "AXProtectedContent")?;
        if !visit(&node, &role, private)? || private {
            continue;
        }
        let Some(children) = optional_attribute(raw, "AXChildren").ok()? else {
            continue;
        };
        // SAFETY: check the type and element count before allocating the list.
        if unsafe { CFGetTypeID(children.as_ptr()) != CFArrayGetTypeID() } {
            return None;
        }
        let count = usize::try_from(unsafe { CFArrayGetCount(children.as_ptr().cast()) }).ok()?;
        if count > budget.checked_sub(pending.len())? {
            return None;
        }
        let children = cf_array_values(children.as_ptr());
        if children.len() != count {
            return None;
        }
        for child in children {
            pending.push((Node::retain(child)?, depth + 1));
        }
    }
    Some(())
}

pub(super) fn has_label(window: &Node, label: &str, stopped: &dyn Fn() -> bool) -> Option<bool> {
    let mut found = false;
    walk(window, stopped, |node, role, private| {
        if private {
            return Some(false);
        }
        if !matches!(
            role,
            "AXStaticText" | "AXButton" | "AXLink" | "AXCheckBox" | "AXRadioButton" | "AXHeading"
        ) {
            return Some(true);
        }
        let raw = node.0.as_ptr();
        for name in ["AXTitle", "AXValue"] {
            if name == "AXValue" && role != "AXStaticText" {
                continue;
            }
            if let Some(v) = optional_attribute(raw, name).ok()? {
                if string_value(&v)? == label {
                    let owner = copy_attribute(raw, "AXWindow")?;
                    if !ax_elements_equal(owner.as_ptr(), window.0.as_ptr()) {
                        return None;
                    }
                    found = true;
                }
            }
        }
        Some(role != "AXStaticText")
    })?;
    Some(found)
}
