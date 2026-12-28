use super::super::{set_ax_value, AXValueCreate, AXValueGetType, AXValueGetValue};
use super::*;
use ha_mac::background::Selection;
use std::ffi::c_void;

const RANGE: i32 = 4; // kAXValueCFRangeType

#[repr(C)]
#[derive(Default)]
struct CFRange {
    location: isize,
    length: isize,
}

unsafe extern "C" {
    fn AXValueGetTypeID() -> usize;
}

pub(super) fn selection(field: AXUIElementRef) -> Option<Selection> {
    if !is_settable(field, "AXSelectedTextRange") || !is_settable(field, "AXSelectedText") {
        return None;
    }
    let value = copy_attribute(field, "AXSelectedTextRange")?;
    let mut range = CFRange::default();
    // SAFETY: the value stays retained through both type checks and the
    // checked copy into a writable CFRange with the SDK's CFIndex layout.
    if !unsafe {
        CFGetTypeID(value.as_ptr()) == AXValueGetTypeID()
            && AXValueGetType(value.as_ptr()) == RANGE
            && AXValueGetValue(value.as_ptr(), RANGE, (&mut range as *mut CFRange).cast()) != 0
    } {
        return None;
    }
    let start = usize::try_from(range.location).ok()?;
    let length = usize::try_from(range.length).ok()?;
    (start.checked_add(length)? <= 200_000).then_some(Selection { start, length })
}

pub(super) fn select(field: &Node, selection: Selection) -> Result<(), String> {
    let range = CFRange {
        location: selection
            .start
            .try_into()
            .map_err(|_| "Invalid text offset.")?,
        length: selection
            .length
            .try_into()
            .map_err(|_| "Invalid text length.")?,
    };
    // SAFETY: AXValueCreate copies this CFRange synchronously.
    let value =
        CfOwned::new(unsafe { AXValueCreate(RANGE, &range as *const CFRange as *const c_void) })
            .ok_or("Cannot create text range.")?;
    let key = cf_string("AXSelectedTextRange")?;
    set_ax_value(field.0.as_ptr(), key.as_ptr(), value.as_ptr())
}

// A DOM attribute alone is insufficient. Verify that this is still inside
// an actual web document in the same window before replacing plain text.
pub(super) fn web_area(window: &Node, field: &Node) -> Option<bool> {
    let pid = ax_pid(window.0.as_ptr())?;
    let mut current = field.clone();
    for _ in 0..16 {
        let parent = copy_attribute(current.0.as_ptr(), "AXParent")
            .and_then(|v| Node::retain(v.as_ptr()))?;
        let raw = parent.0.as_ptr();
        if &parent == window {
            return Some(false);
        }
        if ax_pid(raw)? != pid {
            return None;
        }
        if attribute_string(raw, "AXRole")? == "AXWebArea" {
            let owner = copy_attribute(raw, "AXWindow")?;
            return ax_elements_equal(window.0.as_ptr(), owner.as_ptr()).then_some(true);
        }
        current = parent;
    }
    None
}
