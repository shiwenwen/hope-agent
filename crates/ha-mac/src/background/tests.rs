use super::*;
use serde_json::json;
use std::cell::{Cell, RefCell};

const A: u8 = 1;
const B: u8 = 2;
const FIELD: u8 = 11;
const OLD: &str = "private draft";
const NEW: &str = " 会议纪要 📝\n";

struct DesktopFixture {
    focus: Cell<u8>,
    windows: Vec<u8>,
    fields: Vec<u8>,
    writable: bool,
    text: RefCell<String>,
    writes: Cell<usize>,
    effect: fn(&DesktopFixture, &str) -> Result<(), String>,
}

fn fixture() -> DesktopFixture {
    DesktopFixture {
        focus: Cell::new(A),
        windows: vec![B],
        fields: vec![10, FIELD],
        writable: true,
        text: RefCell::new(OLD.into()),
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
        let focus = self.focus.get();
        if focus == *window {
            return Err("Window active".into());
        }
        Ok(focus)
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
        })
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
    edit.cancelled = Box::new(|| true);
    assert_eq!(worker.execute(edit).await.err().as_deref(), Some(CANCELLED));
    let mut edit = call(Some(&fields[0].field_id));
    let Operation::SetValue { value, .. } = &mut edit.request.operation else {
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
