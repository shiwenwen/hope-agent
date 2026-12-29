use super::*;
use serde_json::json;
use std::cell::{Cell, RefCell};

const A: u8 = 1;
const B: u8 = 2;
const FIELD: u8 = 11;
const CHECK: u8 = 12;
const BUTTON: u8 = 13;
const VERTICAL: u8 = 14;
const HORIZONTAL: u8 = 15;
const MENU: u8 = 16;
const OLD: &str = "private draft";
const NEW: &str = " 会议纪要 📝\n";

struct DesktopFixture {
    focus: Cell<u8>,
    current_focus: fn(&DesktopFixture) -> u8,
    windows: Vec<u8>,
    fields: Vec<u8>,
    writable: bool,
    text: RefCell<String>,
    selection: Cell<Option<Selection>>,
    web_field: bool,
    editor_ready: bool,
    status: Cell<Option<bool>>,
    shortcut: Option<(&'static str, i64)>,
    mark: Cell<bool>,
    pixels: u8,
    observations: Cell<usize>,
    writes: Cell<usize>,
    effect: fn(&DesktopFixture, &str) -> Result<(), String>,
    label: &'static str,
    toggle: Cell<bool>,
    scroll: Cell<u32>,
    menu_owner: u8,
    menu_nodes: Vec<u8>,
    menu_command: &'static str,
    press_effect: fn(&DesktopFixture) -> Result<(), String>,
    capture: fn(&DesktopFixture) -> Option<WindowImage>,
}

fn fixture() -> DesktopFixture {
    DesktopFixture {
        focus: Cell::new(A),
        current_focus: |d| d.focus.get(),
        windows: vec![B],
        fields: vec![10, FIELD, CHECK, BUTTON, VERTICAL, HORIZONTAL],
        label: "Pinned",
        toggle: Cell::new(false),
        scroll: Cell::new(250_000),
        menu_owner: B,
        menu_nodes: vec![MENU],
        menu_command: "count:",
        press_effect: |_| Ok(()),
        capture: |_| {
            Some(WindowImage {
                jpeg: vec![1, 2, 3],
                width: 120,
                height: 90,
            })
        },
        writable: true,
        text: RefCell::new(OLD.into()),
        selection: Cell::new(None),
        web_field: false,
        editor_ready: false,
        status: Cell::new(Some(false)),
        shortcut: None,
        mark: Cell::new(false),
        pixels: 1,
        observations: Cell::new(0),
        writes: Cell::new(0),
        effect: |d, value| {
            d.text.replace(value.into());
            Ok(())
        },
    }
}

impl Desktop for DesktopFixture {
    type Node = u8;
    type Focus = u8;

    fn window(&self, bundle: &str, title: &str) -> Result<u8, String> {
        assert_eq!((bundle, title), ("test.editor", "Draft"));
        match self.windows.as_slice() {
            [one] => Ok(*one),
            _ => Err("No unique window".into()),
        }
    }
    fn foreground_excluding(&self, window: &u8) -> Result<u8, String> {
        let focus = (self.current_focus)(self);
        if focus == *window {
            return Err("Window active".into());
        }
        Ok(focus)
    }
    fn taken_over(&self, window: &u8) -> bool {
        (self.current_focus)(self) == *window
    }
    fn has_label(&self, window: &u8, label: &str, _: &dyn Fn() -> bool) -> Option<bool> {
        assert_eq!((*window, label), (B, "Done"));
        self.observations.set(self.observations.get() + 1);
        self.status.get()
    }
    fn visual_target(
        &self,
        window: &u8,
        title: &str,
        label: &str,
        expected: Option<&str>,
        _: &dyn Fn() -> bool,
    ) -> Result<(u8, VisualTarget), String> {
        assert_eq!((*window, title), (B, "Draft"));
        if label != "Count" || (expected.is_some() && self.status.get() != Some(false)) {
            return Err(STALE.into());
        }
        Ok((
            BUTTON,
            VisualTarget {
                role: "AXButton".into(),
                identifier: Some("internal-id".into()),
                method: VisualMethod::AxPress,
                window_id: 91,
                frame: [1, 2, 500, 400],
                position: [100, 200],
                geometry: [60, 180, 80, 40],
                region: vec![self.pixels],
            },
        ))
    }
    fn visual_label(
        &self,
        window: &u8,
        _: &str,
        control_label: &str,
        expected: &str,
        stopped: &dyn Fn() -> bool,
    ) -> Option<bool> {
        assert_eq!(control_label, "Count");
        self.has_label(window, expected, stopped)
    }
    fn set_selection(&self, field: &u8, selection: Selection) -> Result<(), String> {
        assert_eq!(*field, FIELD);
        self.selection.set(Some(selection));
        Ok(())
    }
    fn web_editor_ready(&self, window: &u8, field: &u8) -> bool {
        *window == B && *field == FIELD && self.editor_ready
    }
    fn replace_selection(&self, field: &u8, text: &str) -> Result<(), String> {
        let sel = self.selection.get().unwrap();
        let mut value = self.text.borrow().encode_utf16().collect::<Vec<_>>();
        value.splice(sel.start..sel.start + sel.length, text.encode_utf16());
        self.set_value(field, &String::from_utf16(&value).unwrap())?;
        self.selection.set(Some(Selection {
            start: sel.start + text.encode_utf16().count(),
            length: 0,
        }));
        Ok(())
    }
    fn fields(&self, window: &u8, _: &dyn Fn() -> bool) -> Result<(Vec<u8>, bool), String> {
        assert_eq!(*window, B);
        Ok((self.fields.clone(), false))
    }
    fn read(&self, window: &u8, field: &u8) -> Option<TextField> {
        assert_eq!(*window, B);
        (*field == FIELD && self.writable).then(|| TextField {
            role: "AXTextField".into(),
            label: Some("Title".into()),
            identifier: Some("internal-id".into()),
            value: self.text.borrow().clone(),
            selection: self.selection.get(),
            web_field: self.web_field,
        })
    }
    fn control(&self, window: &u8, el: &u8) -> Option<Control> {
        assert_eq!(*window, B);
        if !self.writable {
            return None;
        }
        let (role, label, kind) = match *el {
            BUTTON => ("AXButton", "Count", Kind::Button { state: None }),
            CHECK => (
                "AXCheckBox",
                self.label,
                Kind::Button {
                    state: Some(self.toggle.get().to_string()),
                },
            ),
            VERTICAL | HORIZONTAL => (
                "AXScrollBar",
                "Rows",
                Kind::Scroll {
                    horizontal: *el == HORIZONTAL,
                    millionths: self.scroll.get(),
                },
            ),
            _ => return None,
        };
        Some(Control {
            role: role.into(),
            label: label.into(),
            identifier: Some("internal-id".into()),
            kind,
        })
    }
    fn check_application_window(&self, window: &u8) -> Result<(), String> {
        if *window != self.menu_owner {
            return Err("different window".into());
        }
        Ok(())
    }
    fn menu_items(
        &self,
        window: &u8,
        prefix: &[String],
        _: &dyn Fn() -> bool,
    ) -> Result<MenuEntries<u8>, String> {
        self.check_application_window(window)?;
        let root = prefix.is_empty();
        let entries = self
            .menu_nodes
            .iter()
            .map(|node| {
                (
                    *node,
                    Control {
                        role: if root { "AXMenuBarItem" } else { "AXMenuItem" }.into(),
                        label: if root { "File" } else { "Count" }.into(),
                        identifier: None,
                        kind: Kind::Menu {
                            command: (!root).then(|| MenuCommand {
                                identifier: self.menu_command.into(),
                                mark: self.mark.get().then(|| "✓".to_owned()),
                                key: self.shortcut.map(|(k, _)| k.into()),
                                modifiers: self.shortcut.map(|(_, m)| m),
                                ..Default::default()
                            }),
                        },
                    },
                )
            })
            .collect();
        Ok((entries, false))
    }
    fn capture_window(&self, window: &u8, title: &str) -> Option<WindowImage> {
        assert_eq!((*window, title), (B, "Draft"));
        (self.capture)(self)
    }
    fn press(&self, node: &u8) -> Result<(), String> {
        assert!(matches!(*node, BUTTON | CHECK | MENU));
        assert_ne!(self.focus.get(), B);
        self.writes.set(self.writes.get() + 1);
        if *node == CHECK {
            self.toggle.set(!self.toggle.get());
        }
        (self.press_effect)(self)
    }
    fn scroll(&self, node: &u8, value: f64) -> Result<(), String> {
        assert!(matches!(*node, VERTICAL | HORIZONTAL));
        assert_ne!(self.focus.get(), B);
        self.writes.set(self.writes.get() + 1);
        self.scroll.set((value * 1000.0).round() as u32 * 1000);
        Ok(())
    }
    fn set_value(&self, field: &u8, text: &str) -> Result<(), String> {
        assert_eq!(*field, FIELD);
        assert_ne!(self.focus.get(), B);
        self.writes.set(self.writes.get() + 1);
        (self.effect)(self, text)
    }
}

fn args() -> Value {
    json!({"action":"background","op":"inspect","bundleId":"test.editor","windowTitle":"Draft"})
}

fn call(field_id: Option<&str>) -> Call {
    let mut input = args();
    if let Some(id) = field_id {
        input["op"] = json!("set_value");
        input["fieldId"] = json!(id);
        input["value"] = json!(NEW);
    }
    let ctx = ToolExecContext {
        session_id: Some("s".into()),
        ..Default::default()
    };
    Call::new(Request::parse(&input).unwrap(), &ctx).unwrap()
}

fn inspect(c: &mut Controller<DesktopFixture>) -> String {
    let result = serde_json::to_value(c.run(call(None), &|| false).unwrap()).unwrap();
    assert!(!result.to_string().contains(OLD));
    assert!(!result.to_string().contains("internal-id"));
    assert_eq!(result["fields"].as_array().unwrap().len(), 1);
    assert_eq!(result["fields"][0]["label"], "Title");
    assert_eq!(result["fields"][0]["characters"], OLD.len());
    result["fields"][0]["fieldId"].as_str().unwrap().into()
}

#[test]
fn edit_uses_live_object_once_and_respects_new_foreground_during_approval() {
    let mut c = Controller::new(fixture());
    let id = inspect(&mut c);
    c.desktop.focus.set(3);
    c.desktop.fields.reverse();
    let result = c.run(call(Some(&id)), &|| false).unwrap();
    assert_eq!(
        serde_json::to_value(result).unwrap(),
        json!({"op":"set_value","changed":true,"verified":true})
    );
    assert_eq!(c.desktop.focus.get(), 3);
    assert_eq!(*c.desktop.text.borrow(), NEW);
    assert!(c.run(call(Some(&id)), &|| false).is_err());
    assert_eq!(c.desktop.writes.get(), 1);
}

#[test]
fn expiry_new_scan_and_changes_in_either_window_block_writes() {
    for change in 0..9 {
        let mut c = Controller::new(fixture());
        let id = inspect(&mut c);
        match change {
            0 => c.desktop.windows.clear(),
            1 => c.desktop.windows.push(3),
            2 => c.desktop.windows[0] = 4,
            3 => c.desktop.fields.clear(),
            4 => c.desktop.writable = false,
            5 => c.desktop.focus.set(B),
            6 => c.inspections[0].created -= LIFETIME,
            7 => {
                inspect(&mut c);
            }
            8 => {
                c.desktop.windows.push(3);
                assert!(c.run(call(None), &|| false).is_err());
                c.desktop.windows.pop();
            }
            _ => unreachable!(),
        }
        assert!(c.run(call(Some(&id)), &|| false).is_err());
        assert_eq!(c.desktop.writes.get(), 0);
    }
}

#[test]
fn user_edit_cannot_be_overwritten_and_consumes_the_old_binding() {
    let mut c = Controller::new(fixture());
    let id = inspect(&mut c);
    c.desktop.text.replace("typed by user".into());
    assert!(c.run(call(Some(&id)), &|| false).is_err());
    c.desktop.text.replace(OLD.into());
    assert!(c.run(call(Some(&id)), &|| false).is_err());
    assert_eq!(c.desktop.writes.get(), 0);
}

#[test]
fn scope_and_disconnection_are_checked_before_commit() {
    let mut c = Controller::new(fixture());
    let id = inspect(&mut c);
    let mut other = call(Some(&id));
    other.scope.incognito = true;
    assert!(c.run(other, &|| false).is_err());
    let mut other = call(Some(&id));
    other.scope.turn_id = Some("another turn".into());
    assert!(c.run(other, &|| false).is_err());
    let mut other = call(Some(&id));
    other.scope.session_id.push('2');
    assert!(c.run(other, &|| false).is_err());
    let mut other = call(Some(&id));
    other.request.window_title.push('2');
    assert!(c.run(other, &|| false).is_err());
    assert!(c.run(call(Some(&id)), &|| true).is_err());
    let checks = Cell::new(0);
    let stopped = || checks.replace(checks.get() + 1) > 0;
    assert_eq!(
        c.run(call(Some(&id)), &stopped).err().as_deref(),
        Some(CANCELLED)
    );
    assert_eq!(c.desktop.writes.get(), 0);
}

#[test]
fn stop_between_calls_expires_the_preview_and_inspection() {
    use ha_core::chat_engine::{active_turn, stream_seq::ChatSource};
    use std::sync::atomic::AtomicBool;

    let mut c = Controller::new(fixture());
    let sid = Uuid::new_v4().to_string();
    let turn_id = "background-turn";
    let _guard = active_turn::try_acquire(
        &sid,
        ChatSource::Desktop,
        turn_id.into(),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    let ctx = ToolExecContext {
        session_id: Some(sid.clone()),
        turn_id: Some(turn_id.into()),
        ..Default::default()
    };
    let scan = Call::new(Request::parse(&args()).unwrap(), &ctx).unwrap();
    let key = scan.preview_key.clone();
    let Outcome::Inspect { fields, .. } = c.run(scan, &|| false).unwrap() else {
        panic!()
    };
    assert_eq!(c.capture(&key).background_state, Some(PreviewState::Live));
    active_turn::cancel_current(&sid, Some(turn_id));
    assert!(c.capture(&key).jpeg_base64.is_empty());
    assert!(c.inspections.is_empty());
    let apply = Call::new(call(Some(&fields[0].field_id)).request, &ctx).unwrap();
    assert_eq!(c.run(apply, &|| false).err().as_deref(), Some(CANCELLED));
    assert_eq!(c.desktop.writes.get(), 0);
}

#[test]
fn ambiguous_write_and_focus_drift_are_not_success_or_retried() {
    for effect in 0..3 {
        let mut c = Controller::new(fixture());
        let id = inspect(&mut c);
        c.desktop.effect = match effect {
            0 => |_, _| Err("AX timed out".into()),
            1 => |_, _| Ok(()),
            _ => |d, value| {
                d.focus.set(B);
                d.text.replace(value.into());
                Ok(())
            },
        };
        assert!(c.run(call(Some(&id)), &|| false).is_err());
        assert!(c.run(call(Some(&id)), &|| false).is_err());
        assert_eq!(c.desktop.writes.get(), 1);
    }
}

#[tokio::test]
async fn worker_checks_cancellation_and_skips_an_already_matching_value() {
    let worker = Worker::start(fixture).unwrap();
    let Outcome::Inspect { fields, .. } = worker.execute(call(None)).await.unwrap() else {
        panic!()
    };
    let mut edit = call(Some(&fields[0].field_id));
    edit.cancelled = Arc::new(|| true);
    assert_eq!(worker.execute(edit).await.err().as_deref(), Some(CANCELLED));
    let mut edit = call(Some(&fields[0].field_id));
    let Operation::Apply {
        change: request::Change::Text(value),
        ..
    } = &mut edit.request.operation
    else {
        panic!()
    };
    *value = OLD.into();
    assert!(matches!(
        worker.execute(edit).await,
        Ok(Outcome::SetValue {
            changed: false,
            verified: true
        })
    ));
}

#[test]
fn preflight_refuses_ambiguous_or_foreground_arguments() {
    let mut bad = args();
    for (key, invalid) in [
        ("windowTitle", "  "),
        ("bundleId", ""),
        ("op", "click"),
        ("op", "set_value"),
        ("value", "extra"),
        ("windowId", "win_1"),
        ("fieldId", "el_1"),
    ] {
        bad[key] = json!(invalid);
        assert!(crate::preflight_tool_args(&bad).is_some());
        bad = args();
    }
    let invalid = json!({"action":"act","op":"type","fieldId":"bg_1","text":"x"});
    assert!(crate::preflight_tool_args(&invalid).is_some());
    assert!(Call::new(
        Request::parse(&args()).unwrap(),
        &ToolExecContext::default()
    )
    .is_err());
}

fn operation(params: Value) -> Call {
    let mut input = args();
    input
        .as_object_mut()
        .unwrap()
        .extend(params.as_object().unwrap().clone());
    let mut call = call(None);
    call.request = Request::parse(&input).unwrap();
    call
}

fn execute(c: &mut Controller<DesktopFixture>, params: Value) -> Value {
    serde_json::to_value(c.run(operation(params), &|| false).unwrap()).unwrap()
}

fn prepare(c: &mut Controller<DesktopFixture>, index: usize) -> Value {
    let inspection = execute(c, json!({"op":"inspect"}));
    assert!(!inspection.to_string().contains("internal-id"));
    let control = &inspection["controls"][index];
    let mut args = json!({"op":control["action"],"controlId":control["controlId"]});
    if control["action"] == "click" {
        args["controlLabel"] = control["label"].clone();
    }
    if control["action"] == "scroll" {
        args["direction"] = json!(if control["axis"] == "horizontal" {
            "left"
        } else {
            "down"
        });
    }
    args
}

#[test]
fn clicks_bind_exact_state_and_distinguish_acceptance_from_verification() {
    let mut c = Controller::new(fixture());
    for index in [0, 1] {
        let action = prepare(&mut c, index);
        let result = execute(&mut c, action.clone());
        assert_eq!(
            result,
            json!({"op":"click","accepted":true,"verified":index == 0})
        );
        assert!(c.run(operation(action), &|| false).is_err());
        assert_eq!(c.desktop.focus.get(), A);
        assert!(c.desktop.toggle.get());
    }
    assert_eq!(c.desktop.writes.get(), 2);
}

#[test]
fn click_rechecks_live_target_before_press_and_never_retries_ambiguous_results() {
    for change in 0..9 {
        let mut c = Controller::new(fixture());
        let mut action = prepare(&mut c, 0);
        match change {
            0 => c.desktop.toggle.set(true),
            1 => c.desktop.writable = false,
            2 => c.desktop.fields.retain(|n| *n != CHECK),
            3 => c.desktop.label = "Delete",
            4 => action["controlLabel"] = json!("Different"),
            5 => c.desktop.focus.set(B),
            6 => c.desktop.windows = vec![3],
            7 => c.desktop.press_effect = |_| Err("AX timeout".to_owned()),
            _ => {
                c.desktop.press_effect = |d| {
                    d.focus.set(B);
                    Ok(())
                }
            }
        }
        for _ in 0..2 {
            assert!(c.run(operation(action.clone()), &|| false).is_err());
        }
        assert_eq!(c.desktop.writes.get(), usize::from(change >= 7));
    }
}

#[test]
fn scroll_checks_axis_progress_rounding_and_user_scroll() {
    let mut c = Controller::new(fixture());
    let mut args = prepare(&mut c, 2);
    args["amount"] = json!(0.2002);
    assert_eq!(
        execute(&mut c, args),
        json!({"op":"scroll","changed":true,"verified":true,"position":0.45})
    );
    let mut args = prepare(&mut c, 3);
    args["amount"] = json!(1);
    assert_eq!(
        execute(&mut c, args),
        json!({"op":"scroll","changed":true,"verified":true,"position":0.0})
    );
    let args = prepare(&mut c, 3);
    assert_eq!(execute(&mut c, args)["changed"], false);
    let mut args = prepare(&mut c, 3);
    args["direction"] = json!("up");
    assert!(c.run(operation(args), &|| false).is_err());
    let args = prepare(&mut c, 2);
    c.desktop.scroll.set(250_000);
    assert!(c.run(operation(args), &|| false).is_err());
    assert_eq!(c.desktop.writes.get(), 2);
    let mut args = prepare(&mut c, 2);
    args["amount"] = json!(0.00001);
    assert_eq!(
        c.run(operation(args), &|| false).err().as_deref(),
        Some(UNVERIFIED)
    );
    assert_eq!(c.desktop.writes.get(), 3);
}

#[test]
fn menu_requires_the_same_window_unique_leaf_and_entire_path() {
    for change in 0..8 {
        let mut c = Controller::new(fixture());
        let top = execute(&mut c, json!({"op":"menu_list"}));
        assert_eq!(top["items"][0]["action"], "menu_list");
        assert!(top["items"][0]["controlId"].is_null());
        let list = execute(&mut c, json!({"op":"menu_list","path":["File"]}));
        let mut action =
            json!({"op":"menu","path":["File","Count"],"controlId":list["items"][0]["controlId"]});
        match change {
            0 => {
                assert_eq!(
                    execute(&mut c, action.clone()),
                    json!({"op":"menu","accepted":true,"verified":false})
                );
            }
            1 => action["path"][0] = json!("Edit"),
            2 => action["path"][1] = json!("Different"),
            3 => c.desktop.menu_nodes.push(17),
            4 => c.desktop.menu_nodes = vec![17],
            5 => c.desktop.menu_nodes.clear(),
            6 => c.desktop.menu_command = "other:",
            _ => c.desktop.menu_owner = A,
        }
        assert!(c.run(operation(action), &|| false).is_err());
        assert_eq!(c.desktop.writes.get(), usize::from(change == 0));
    }
}

#[test]
fn window_preview_is_scoped_ephemeral_and_excluded_from_model_output() {
    let mut c = Controller::new(fixture());
    inspect(&mut c);
    let key = c.previews[0].key.clone();
    let live = c.capture(&key);
    assert_eq!(live.background_state, Some(PreviewState::Live));
    assert_eq!(live.jpeg_base64, "AQID");
    assert!(live.media_id.is_none() && live.path.is_none() && live.frontmost_app.is_none());
    let response = Response {
        preview: Some(live),
        supported: true,
        error: None,
        result: None,
    };
    assert_eq!(
        serde_json::to_value(response).unwrap(),
        json!({"supported":true,"result":null,"error":null})
    );
    let mut foreign = key.clone();
    foreign.session.push('x');
    assert_eq!(
        c.capture(&foreign).background_state,
        Some(PreviewState::Expired)
    );
    inspect(&mut c);
    assert_eq!(
        c.capture(&key).background_state,
        Some(PreviewState::Expired)
    );
    let second = c.previews[0].key.clone();
    c.previews[0].created -= LIFETIME;
    assert_eq!(
        c.capture(&second).background_state,
        Some(PreviewState::Expired)
    );
    inspect(&mut c);
    let third = c.previews[0].key.clone();
    c.previews[0].cancelled = Arc::new(|| true);
    assert!(c.capture(&third).jpeg_base64.is_empty());
}

#[test]
fn takeover_discards_pixels_and_binding_but_missing_recording_does_not_block_ax() {
    for change in 0..4 {
        let mut c = Controller::new(fixture());
        let action = prepare(&mut c, 1);
        let key = c.previews[0].key.clone();
        match change {
            0 => c.desktop.capture = |_| None,
            1 => {
                c.desktop.capture = |d| {
                    d.focus.set(B);
                    Some(WindowImage {
                        jpeg: vec![1],
                        width: 1,
                        height: 1,
                    })
                }
            }
            2 => c.desktop.focus.set(B),
            _ => c.desktop.windows.clear(),
        }
        let frame = c.capture(&key);
        assert!(frame.jpeg_base64.is_empty() && frame.window_title.is_none());
        assert_eq!(
            frame.background_state,
            Some(if change == 0 {
                PreviewState::Unavailable
            } else if matches!(change, 1 | 2) {
                PreviewState::TakenOver
            } else {
                PreviewState::Paused
            })
        );
        c.desktop.windows = vec![B];
        c.desktop.focus.set(A);
        assert_eq!(c.run(operation(action), &|| false).is_ok(), change == 0);
        assert_eq!(c.desktop.writes.get(), usize::from(change == 0));
    }
}

#[test]
fn legacy_forms_route_before_approval_but_do_not_weaken_the_background_contract() {
    let id = format!("bg_{}", Uuid::new_v4().simple());
    let click = json!({"action":"act","target":{"bundleId":"test.editor","windowTitle":"Draft","text":"Count","elementId":id}});
    let menu = json!({"action":"menu","op":"click","scope":"app","bundleId":"test.editor","windowTitle":"Draft","controlId":id,"path":["File","Count"]});
    for mut args in [click, menu] {
        let routed = crate::sanitize_tool_args(&args);
        assert_eq!(routed["action"], "background");
        assert!(ha_core::tool_defs::mac_explicit_approval(&routed));
        assert!(crate::preflight_tool_args(&routed).is_none());
        let mut malformed = args.clone();
        malformed["op"] = json!(123);
        assert!(crate::preflight_tool_args(&crate::sanitize_tool_args(&malformed)).is_some());
        args["foreground"] = json!(true);
        assert!(crate::preflight_tool_args(&crate::sanitize_tool_args(&args)).is_some());
        args["foreground"] = json!(false);
        args["modifiers"] = json!(["cmd"]);
        assert!(crate::preflight_tool_args(&crate::sanitize_tool_args(&args)).is_some());
    }
    for (action, op) in [
        ("act", "click_point"),
        ("apps", "activate"),
        ("windows", "focus"),
        ("menu", "click"),
        ("clipboard", "set"),
        ("dock", "hide"),
        ("dialog", "accept"),
        ("spaces", "switch"),
    ] {
        assert!(crate::preflight_tool_args(&json!({"action":action,"op":op})).is_some());
    }
    for amount in [json!(0), json!(-1), json!(1.01), json!("0.2")] {
        assert!(Request::parse(&json!({"op":"scroll","bundleId":"test","windowTitle":"Draft","controlId":id,"direction":"down","amount":amount})).is_err());
    }
}

mod extended;
