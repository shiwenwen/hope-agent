//! Scoped AX, previews, and opt-in OCR targeting. No global event posting,
//! activation, display capture, or foreground snapshot fallbacks.
mod controls;
mod editing;
mod menu;
mod observation;
mod preview;
mod visual;
use super::{
    app_element_for_pid, attribute_string, ax_elements_equal, ax_pid, cf_array_values, cf_bool,
    cf_string, cf_string_to_rust, copy_attribute, set_ax_string, AXUIElementCopyAttributeValue,
    AXUIElementGetTypeID, AXUIElementIsAttributeSettable, AXUIElementRef, CFGetTypeID, CFRetain,
    CFStringGetLength, CFStringGetTypeID, CfOwned, NSRunningApplication, NSString, NSWorkspace,
    AX_ERROR_SUCCESS,
};
use ha_mac::background::{
    Control, Desktop, MenuEntries, TextField, WindowImage, Worker, MAX_FIELDS,
};
use std::sync::OnceLock;

pub(super) fn worker() -> Result<&'static Worker, String> {
    static WORKER: OnceLock<Result<Worker, String>> = OnceLock::new();
    WORKER
        .get_or_init(|| Worker::start(|| Ax))
        .as_ref()
        .map_err(Clone::clone)
}

struct Ax;

struct Node(CfOwned);

impl Clone for Node {
    fn clone(&self) -> Self {
        Self(
            CfOwned::new(unsafe { CFRetain(self.0.as_ptr()) })
                .expect("retaining a live AX element"),
        )
    }
}

impl PartialEq for Node {
    fn eq(&self, other: &Self) -> bool {
        ax_elements_equal(self.0.as_ptr(), other.0.as_ptr())
    }
}

impl Node {
    fn retain(raw: AXUIElementRef) -> Option<Self> {
        // AXChildren may also contain non-element objects. Never reinterpret them.
        if raw.is_null() || unsafe { CFGetTypeID(raw) != AXUIElementGetTypeID() } {
            return None;
        }
        CfOwned::new(unsafe { CFRetain(raw) }).map(Self)
    }
}

// App-wide menu commands, web editor changes and window-local mouse
// packets are only safe for the inactive app's own current window.
fn inactive_owner(window: &Node) -> Result<CfOwned, String> {
    const UNAVAILABLE: &str =
        "Cannot confirm this window as the inactive application's current window.";
    let pid = ax_pid(window.0.as_ptr()).ok_or(UNAVAILABLE)?;
    let app = app_element_for_pid(pid).ok_or(UNAVAILABLE)?;
    let focused = copy_attribute(app.as_ptr(), "AXFocusedWindow").ok_or(UNAVAILABLE)?;
    if !ax_elements_equal(focused.as_ptr(), window.0.as_ptr()) {
        return Err("Another window owns this application's focus.".into());
    }
    if let Some(main) = optional_attribute(app.as_ptr(), "AXMainWindow")? {
        if !ax_elements_equal(main.as_ptr(), window.0.as_ptr()) {
            return Err(UNAVAILABLE.into());
        }
    }
    if !matches!(Ax.foreground_excluding(window)?, (_, None)) {
        return Err("This action requires an inactive target application.".into());
    }
    Ok(app)
}

impl Desktop for Ax {
    type Node = Node;
    type Focus = (i32, Option<Node>);

    fn window(&self, bundle_id: &str, title: &str) -> Result<Node, String> {
        if ha_core::permissions::raw_system_permission_probe("accessibility") != Some(true) {
            return Err("Background control requires macOS Accessibility permission.".into());
        }
        let pid = objc2::rc::autoreleasepool(|_| {
            let apps = NSRunningApplication::runningApplicationsWithBundleIdentifier(
                &NSString::from_str(bundle_id),
            )
            .to_vec();
            let [app] = apps.as_slice() else {
                return Err("Expected one running application with the exact bundleId.");
            };
            let pid = app.processIdentifier();
            let actual_id = app.bundleIdentifier().as_deref().map(ToString::to_string);
            if pid <= 0
                || pid as u32 == std::process::id()
                || app.isTerminated()
                || actual_id.as_deref() != Some(bundle_id)
            {
                return Err("Background control requires a running external application.");
            }
            Ok(pid)
        })?;
        let app = app_element_for_pid(pid).ok_or("Application is no longer available.")?;
        let windows = copy_attribute(app.as_ptr(), "AXWindows")
            .ok_or("Application does not expose accessible windows.")?;
        let mut found = None;
        for raw in cf_array_values(windows.as_ptr()) {
            let window = Node::retain(raw).ok_or("Invalid window reference.")?;
            if ax_pid(raw) != Some(pid) {
                return Err("Window ownership could not be verified.".into());
            }
            let name = optional_attribute(raw, "AXTitle")?
                .map(|name| string_value(&name).ok_or("Unreadable window title."))
                .transpose()?;
            if name.as_deref() == Some(title) {
                if found.is_some() {
                    return Err(
                        "Several windows have this title. Choose a unique title first.".into(),
                    );
                }
                found = Some(window);
            }
        }
        found.ok_or_else(|| "No matching background window. Check its exact title.".into())
    }

    fn foreground_excluding(&self, window: &Node) -> Result<Self::Focus, String> {
        // An unrelated frontmost app may not answer Accessibility requests.
        // Ask the workspace for the keyboard recipient, without querying its UI.
        let pid = objc2::rc::autoreleasepool(|_| {
            NSWorkspace::sharedWorkspace()
                .frontmostApplication()
                .filter(|app| app.isActive() && !app.isTerminated())
                .map(|app| app.processIdentifier())
        })
        .ok_or("Could not confirm the foreground process.")?;
        let owner = ax_pid(window.0.as_ptr()).ok_or("Target window closed.")?;
        if pid <= 0 || owner <= 0 {
            return Err("Could not verify the active application.".into());
        }
        if pid != owner {
            return Ok((pid, None));
        }
        let app = app_element_for_pid(owner).ok_or("Target application closed.")?;
        let focused = copy_attribute(app.as_ptr(), "AXFocusedWindow")
            .and_then(|w| Node::retain(w.as_ptr()))
            .ok_or("Could not exclude the user's active window.")?;
        if &focused == window || ax_pid(focused.0.as_ptr()) != Some(pid) {
            return Err("Cannot edit the user's active window in background mode.".into());
        }
        Ok((pid, Some(focused)))
    }

    fn fields(
        &self,
        window: &Node,
        stopped: &dyn Fn() -> bool,
    ) -> Result<(Vec<Node>, bool), String> {
        let mut fields = Vec::new();
        let mut budget = 500;
        let truncated = collect(window.0.as_ptr(), 0, &mut budget, &mut fields, stopped)?;
        Ok((fields, truncated))
    }

    fn taken_over(&self, window: &Node) -> bool {
        let Some(pid) = ax_pid(window.0.as_ptr()).filter(|p| *p > 0) else {
            return false;
        };
        let active = objc2::rc::autoreleasepool(|_| {
            NSWorkspace::sharedWorkspace()
                .frontmostApplication()
                .is_some_and(|app| {
                    app.processIdentifier() == pid && app.isActive() && !app.isTerminated()
                })
        });
        active
            && app_element_for_pid(pid)
                .and_then(|app| copy_attribute(app.as_ptr(), "AXFocusedWindow"))
                .is_some_and(|current| ax_elements_equal(current.as_ptr(), window.0.as_ptr()))
    }

    fn has_label(&self, window: &Node, label: &str, stopped: &dyn Fn() -> bool) -> Option<bool> {
        observation::has_label(window, label, stopped)
    }

    fn visual_target(
        &self,
        window: &Node,
        title: &str,
        label: &str,
        expected: Option<&str>,
        stopped: &dyn Fn() -> bool,
    ) -> Result<(Node, ha_mac::background::VisualTarget), String> {
        visual::locate(window, title, label, expected, stopped)
    }

    fn visual_label(
        &self,
        window: &Node,
        title: &str,
        control_label: &str,
        expected: &str,
        stopped: &dyn Fn() -> bool,
    ) -> Option<bool> {
        visual::has_label(window, title, control_label, expected, stopped)
    }

    fn press_visual(
        &self,
        node: &Node,
        target: &ha_mac::background::VisualTarget,
        stopped: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        visual::press(node, target, stopped)
    }

    fn read(&self, window: &Node, field: &Node) -> Option<TextField> {
        let raw = field.0.as_ptr();
        let owner = copy_attribute(raw, "AXWindow")?;
        if !ax_elements_equal(window.0.as_ptr(), owner.as_ptr())
            || ax_pid(window.0.as_ptr())? != ax_pid(raw)?
        {
            return None;
        }
        // Never read AXValue until we have checked the role, secure subrole,
        // protected-content flag and writability. AX errors fail closed.
        let role = attribute_string(raw, "AXRole")?;
        if !text_role(&role) {
            return None;
        }
        if let Some(subrole) = optional_attribute(raw, "AXSubrole").ok()? {
            let subrole = string_value(&subrole)?;
            if !matches!(
                subrole.as_str(),
                "AXSearchField" | "AXUnknown" | "AXStandardTextField"
            ) {
                return None;
            }
        }
        if let Some(flag) = optional_attribute(raw, "AXProtectedContent").ok()? {
            if cf_bool(flag.as_ptr())? {
                return None;
            }
        }
        // NSTextView omits AXEnabled and can advertise AXValue as writable
        // even when read-only. Its AXSelectedText setter tracks editability.
        // Inspecting a field must never change its selection.
        match optional_attribute(raw, "AXEnabled").ok()? {
            Some(flag) if cf_bool(flag.as_ptr())? => {}
            None if role == "AXTextArea" => {}
            _ => return None,
        }
        if !is_settable(raw, "AXValue")
            || (role == "AXTextArea" && !is_settable(raw, "AXSelectedText"))
        {
            return None;
        }
        let dom = optional_attribute(raw, "AXDOMIdentifier").ok()?;
        // A page can omit both an ID and classes. Do not confuse such
        // an editor (or an unreadable parent chain) with a native field.
        let web_field = dom.is_some()
            || optional_attribute(raw, "AXDOMClassList").ok()?.is_some()
            || editing::web_area(window, field)?;
        Some(TextField {
            web_field,
            role,
            label: attribute_string(raw, "AXTitle")
                .or_else(|| attribute_string(raw, "AXDescription"))
                .or_else(|| attribute_string(raw, "AXPlaceholderValue")),
            identifier: dom
                .as_ref()
                .and_then(string_value)
                .filter(|id| !id.is_empty())
                .or_else(|| attribute_string(raw, "AXIdentifier")),
            value: string_value(&copy_attribute(raw, "AXValue")?)?,
            selection: editing::selection(raw),
        })
    }

    fn set_selection(
        &self,
        field: &Node,
        selection: ha_mac::background::Selection,
    ) -> Result<(), String> {
        editing::select(field, selection)
    }

    fn web_editor_ready(&self, window: &Node, field: &Node) -> bool {
        inactive_owner(window).is_ok()
            && super::attribute_bool(field.0.as_ptr(), "AXFocused") == Some(true)
            && editing::web_area(window, field) == Some(true)
    }

    fn replace_selection(&self, field: &Node, text: &str) -> Result<(), String> {
        set_ax_string(field.0.as_ptr(), "AXSelectedText", text)
    }

    fn control(&self, window: &Node, element: &Node) -> Option<Control> {
        controls::read(window, element)
    }

    fn press(&self, node: &Node) -> Result<(), String> {
        super::perform_ax_action(node.0.as_ptr(), "AXPress")
    }

    fn scroll(&self, node: &Node, position: f64) -> Result<(), String> {
        controls::scroll(node, position)
    }

    fn menu_items(
        &self,
        window: &Node,
        prefix: &[String],
        stopped: &dyn Fn() -> bool,
    ) -> Result<MenuEntries<Node>, String> {
        menu::items(window, prefix, stopped)
    }

    fn check_application_window(&self, window: &Node) -> Result<(), String> {
        inactive_owner(window).map(|_| ())
    }

    fn capture_window(&self, window: &Node, title: &str) -> Option<WindowImage> {
        preview::capture(window, title)
    }

    fn set_value(&self, field: &Node, text: &str) -> Result<(), String> {
        set_ax_string(field.0.as_ptr(), "AXValue", text)
    }
}

fn is_settable(element: AXUIElementRef, name: &str) -> bool {
    let Ok(key) = cf_string(name) else {
        return false;
    };
    let mut writable = 0;
    let err = unsafe { AXUIElementIsAttributeSettable(element, key.as_ptr(), &mut writable) };
    err == AX_ERROR_SUCCESS && writable != 0
}

fn text_role(role: &str) -> bool {
    matches!(role, "AXTextArea" | "AXTextField" | "AXSearchField")
}

fn collect(
    element: AXUIElementRef,
    depth: usize,
    budget: &mut usize,
    fields: &mut Vec<Node>,
    stopped: &dyn Fn() -> bool,
) -> Result<bool, String> {
    if stopped() {
        return Err("Background inspection stopped.".into());
    }
    if *budget == 0 || fields.len() == MAX_FIELDS {
        return Ok(true);
    }
    *budget -= 1;
    if let Some(role) = attribute_string(element, "AXRole") {
        if text_role(&role) || controls::candidate(&role) {
            if let Some(field) = Node::retain(element) {
                if !fields.contains(&field) {
                    fields.push(field);
                }
            }
            return Ok(false);
        }
        if role == "AXScrollArea" {
            for attr in ["AXVerticalScrollBar", "AXHorizontalScrollBar"] {
                if fields.len() >= MAX_FIELDS {
                    return Ok(true);
                }
                if let Some(bar) =
                    copy_attribute(element, attr).and_then(|v| Node::retain(v.as_ptr()))
                {
                    if !fields.contains(&bar) {
                        fields.push(bar);
                    }
                }
            }
        }
    }
    let Some(children) = optional_attribute(element, "AXChildren")? else {
        return Ok(false);
    };
    let mut truncated = false;
    for child in cf_array_values(children.as_ptr()) {
        if depth >= 16 || *budget == 0 || fields.len() == MAX_FIELDS {
            return Ok(true);
        }
        if unsafe { CFGetTypeID(child) == AXUIElementGetTypeID() } {
            truncated |= collect(child, depth + 1, budget, fields, stopped)?;
        }
    }
    Ok(truncated)
}

// A missing optional attribute is expected. A transport failure must not be
// mistaken for an absent security marker or a second window with no title.
fn optional_attribute(raw: AXUIElementRef, name: &str) -> Result<Option<CfOwned>, String> {
    const UNSUPPORTED: i32 = -25205;
    const NO_VALUE: i32 = -25212;
    let name = cf_string(name)?;
    let mut value = std::ptr::null();
    match unsafe { AXUIElementCopyAttributeValue(raw, name.as_ptr(), &mut value) } {
        AX_ERROR_SUCCESS if !value.is_null() => Ok(CfOwned::new(value)),
        UNSUPPORTED | NO_VALUE => Ok(None),
        _ => Err("Could not verify Accessibility attributes.".into()),
    }
}

fn string_value(value: &CfOwned) -> Option<String> {
    if unsafe { CFGetTypeID(value.as_ptr()) != CFStringGetTypeID() } {
        return None;
    }
    // Refuse oversized fields and embedded NULs rather than matching a prefix.
    let len = unsafe { CFStringGetLength(value.as_ptr()) };
    if !(0..=200_000).contains(&len) {
        return None;
    }
    let text = cf_string_to_rust(value.as_ptr())?;
    (text.encode_utf16().count() == len as usize).then_some(text)
}
