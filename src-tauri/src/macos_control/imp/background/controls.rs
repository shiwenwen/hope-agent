use super::super::{
    action_names, attribute_bool, set_ax_value, CFNumberCreate, CFNumberGetTypeID, CFNumberGetValue,
};
use super::*;
use ha_mac::background::Kind;
use std::ffi::c_void;

const FLOAT64: i32 = 6; // kCFNumberFloat64Type

pub(super) fn candidate(role: &str) -> bool {
    matches!(
        role,
        "AXButton"
            | "AXCheckBox"
            | "AXRadioButton"
            | "AXSwitch"
            | "AXDisclosureTriangle"
            | "AXLink"
            | "AXScrollBar"
    )
}

pub(super) fn read(window: &Node, el: &Node) -> Option<Control> {
    let raw = el.0.as_ptr();
    let role = attribute_string(raw, "AXRole")?;
    if !candidate(&role)
        || ax_pid(raw)? != ax_pid(window.0.as_ptr())?
        || !ax_elements_equal(copy_attribute(raw, "AXWindow")?.as_ptr(), window.0.as_ptr())
        || !attribute_bool(raw, "AXEnabled")?
    {
        return None;
    }
    if let Some(value) = optional_attribute(raw, "AXProtectedContent").ok()? {
        if cf_bool(value.as_ptr())? {
            return None;
        }
    }
    let identifier = attribute_string(raw, "AXIdentifier");
    if role == "AXScrollBar" {
        if !is_settable(raw, "AXValue") {
            return None;
        }
        let horizontal = match attribute_string(raw, "AXOrientation")?.as_str() {
            "AXVerticalOrientation" => false,
            "AXHorizontalOrientation" => true,
            _ => return None,
        };
        let position = scroll_position(raw)?;
        let parent = copy_attribute(raw, "AXParent").and_then(|v| Node::retain(v.as_ptr()))?;
        if attribute_string(parent.0.as_ptr(), "AXRole")? != "AXScrollArea"
            || ax_pid(parent.0.as_ptr())? != ax_pid(raw)?
        {
            return None;
        }
        let label = title(raw)
            .or_else(|| title(parent.0.as_ptr()))
            .unwrap_or_else(|| "AXScrollArea".to_string());
        return Some(Control {
            role,
            label,
            identifier,
            kind: Kind::Scroll {
                horizontal,
                millionths: (position * 1e6).round() as u32,
            },
        });
    }
    // Do not expose the window's close/minimize/full-screen buttons, the
    // scroll bar's arrow buttons, or subroles with unrelated semantics.
    if let Some(sr) = optional_attribute(raw, "AXSubrole").ok()? {
        if !matches!(
            string_value(&sr)?.as_str(),
            "AXUnknown" | "AXSwitch" | "AXTabButton"
        ) {
            return None;
        }
    }
    if !action_names(raw).iter().any(|s| s == "AXPress") {
        return None;
    }
    let label = title(raw)?;
    let state = match role.as_str() {
        "AXCheckBox" | "AXRadioButton" | "AXSwitch" | "AXDisclosureTriangle" => {
            let value = copy_attribute(raw, "AXValue")?;
            Some(
                super::super::cf_value_i64(value.as_ptr())
                    .map(|n| n.to_string())
                    .or_else(|| super::super::cf_value_string(value.as_ptr()))?,
            )
        }
        _ => None,
    };
    Some(Control {
        role,
        label,
        identifier,
        kind: Kind::Button { state },
    })
}

fn title(raw: AXUIElementRef) -> Option<String> {
    ["AXTitle", "AXDescription"]
        .iter()
        .find_map(|attr| string_value(&copy_attribute(raw, attr)?).filter(|v| !v.trim().is_empty()))
}

fn scroll_position(raw: AXUIElementRef) -> Option<f64> {
    let value = copy_attribute(raw, "AXValue")?;
    if unsafe { CFGetTypeID(value.as_ptr()) != CFNumberGetTypeID() } {
        return None;
    }
    let mut fraction = 0.0_f64;
    let ok =
        unsafe { CFNumberGetValue(value.as_ptr(), FLOAT64, (&mut fraction as *mut f64).cast()) };
    (ok != 0 && (0.0..=1.0).contains(&fraction)).then_some(fraction)
}

pub(super) fn scroll(bar: &Node, position: f64) -> Result<(), String> {
    if !(0.0..=1.0).contains(&position) {
        return Err("Invalid scroll fraction.".into());
    }
    let number = CfOwned::new(unsafe {
        CFNumberCreate(
            std::ptr::null(),
            FLOAT64,
            &position as *const f64 as *const c_void,
        )
    })
    .ok_or("Unable to create scroll value.")?;
    let key = cf_string("AXValue")?;
    set_ax_value(bar.0.as_ptr(), key.as_ptr(), number.as_ptr())
}
