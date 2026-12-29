use super::*;

fn edit(c: &mut Controller<DesktopFixture>, mut spec: Value) -> Value {
    let listing = execute(c, json!({"op":"inspect"}));
    spec["fieldId"] = listing["fields"][0]["fieldId"].clone();
    execute(c, spec)
}

#[test]
fn edits_use_utf16_ranges_and_never_split_a_grapheme_or_target_the_active_app() {
    let mut c = Controller::new(fixture());
    let family = "👩‍👩‍👧‍👧";
    c.desktop.text.replace(format!("中{family}e\u{301}"));
    c.desktop.selection.set(Some(Selection {
        start: 1,
        length: 0,
    }));
    let right = edit(&mut c, json!({"op":"press","key":"right"}));
    assert_eq!(right, json!({"op":"press","changed":true,"verified":true}));
    assert_eq!(
        c.desktop.selection.get().unwrap().start,
        1 + family.encode_utf16().count()
    );
    edit(&mut c, json!({"op":"press","key":"backspace"}));
    assert_eq!(*c.desktop.text.borrow(), "中e\u{301}");
    edit(&mut c, json!({"op":"press","key":"delete"}));
    assert_eq!(*c.desktop.text.borrow(), "中");
    let result = edit(&mut c, json!({"op":"type","text":" 字 "}));
    assert_eq!(result, json!({"op":"type","changed":true,"verified":true}));
    assert_eq!(*c.desktop.text.borrow(), "中 字 ");
    edit(&mut c, json!({"op":"press","key":"select_all"}));
    edit(&mut c, json!({"op":"type","text":"🎬"}));
    assert_eq!(*c.desktop.text.borrow(), "🎬");
    assert_eq!(c.desktop.focus.get(), A);
    c.desktop.selection.set(Some(Selection {
        start: 1,
        length: 0,
    }));
    let list = execute(&mut c, json!({"op":"inspect"}));
    let split = operation(json!({"op":"type","fieldId":list["fields"][0]["fieldId"],"text":"!"}));
    assert!(c.run(split, &|| false).is_err());
    assert_eq!(*c.desktop.text.borrow(), "🎬");
}

#[test]
fn edits_bind_selection_and_require_an_explicit_boundary_when_it_is_missing() {
    for change in 0..5 {
        let mut c = Controller::new(fixture());
        if change == 1 {
            c.desktop.selection.set(Some(Selection {
                start: 1,
                length: 0,
            }));
        }
        let id = inspect(&mut c);
        let mut input = json!({"op":"type","fieldId":id,"text":"!"});
        match change {
            0 => {}
            1 => c.desktop.selection.set(Some(Selection {
                start: 3,
                length: 0,
            })),
            2 => input = json!({"op":"press","fieldId":id,"key":"enter"}),
            3 => input["insertAt"] = json!("start"),
            _ => input["insertAt"] = json!("end"),
        }
        let result = c.run(operation(input), &|| false);
        assert_eq!(result.is_ok(), change >= 3);
        assert_eq!(c.desktop.writes.get(), usize::from(change >= 3));
        let wanted = match change {
            3 => format!("!{OLD}"),
            4 => format!("{OLD}!"),
            _ => OLD.to_owned(),
        };
        assert_eq!(*c.desktop.text.borrow(), wanted);
    }
}

#[test]
fn visual_action_is_bound_to_the_same_method_pixels_and_label_and_is_not_replayed() {
    for change in 0..5 {
        let mut c = Controller::new(fixture());
        c.desktop.press_effect = |d| {
            d.status.set(Some(true));
            Ok(())
        };
        let result = execute(&mut c, json!({"op":"visual_find","controlLabel":"Count"}));
        assert_eq!(result["visualMethod"], "ax_press");
        assert_eq!(result.as_object().unwrap().len(), 4);
        let mut input = json!({"op":"visual_click","controlId":result["controlId"],"controlLabel":"Count","visualMethod":result["visualMethod"],"expectLabel":"Done"});
        match change {
            0 => {}
            1 => c.desktop.pixels = 2,
            2 => input["visualMethod"] = json!("window_event"),
            3 => input["controlLabel"] = json!("Delete"),
            _ => c.desktop.status.set(Some(true)),
        }
        let output = c.run(operation(input.clone()), &|| false);
        if change == 0 {
            assert_eq!(
                serde_json::to_value(output.unwrap()).unwrap()["verified"],
                true
            );
        } else {
            assert!(output.is_err());
        }
        assert!(c.run(operation(input), &|| false).is_err());
        assert_eq!(c.desktop.writes.get(), usize::from(change == 0));
    }
}

#[test]
fn window_event_can_verify_a_delayed_label_and_stop_during_observation() {
    for stop_during_wait in [false, true] {
        let c = Controller::new(fixture());
        let snapshot = Inspection {
            scope: Scope {
                session_id: "session".into(),
                turn_id: Some("turn".into()),
                incognito: true,
            },
            bundle_id: "test.editor".into(),
            title: "Draft".into(),
            window: B,
            fields: Vec::new(),
            cancelled: Arc::new(|| false),
            created: Instant::now(),
        };
        let sent = Cell::new(None::<Instant>);
        let stopped = || {
            stop_during_wait
                && sent
                    .get()
                    .is_some_and(|at| at.elapsed() >= Duration::from_millis(150))
        };
        let outcome = c.press_once(
            &snapshot,
            A,
            &stopped,
            true,
            || {
                assert!(sent.replace(Some(Instant::now())).is_none());
                Ok(())
            },
            || Some(sent.get().unwrap().elapsed() >= Duration::from_millis(950)),
        );
        if stop_during_wait {
            assert_eq!(outcome, Err(UNVERIFIED.into()));
        } else {
            assert_eq!(outcome, Ok(true));
        }
        assert!(sent.get().is_some());
    }
}

#[test]
fn shortcuts_revalidate_command_path_and_modifiers_and_read_back_menu_mark() {
    for change in 0..6 {
        let mut c = Controller::new(fixture());
        c.desktop.shortcut = Some(("K", 7));
        c.desktop.press_effect = |d| {
            d.mark.set(true);
            Ok(())
        };
        let list = execute(&mut c, json!({"op":"menu_list","path":["File"]}));
        let item = &list["items"][0];
        assert_eq!(item["keys"], json!(["cmd", "ctrl", "alt", "shift", "k"]));
        let mut input = json!({"op":"hotkey","path":["File","Count"],"keys":item["keys"],"controlId":item["controlId"]});
        match change {
            0 => {}
            1 => c.desktop.shortcut = Some(("K", 1)),
            2 => input["keys"] = json!(["cmd", "k"]),
            3 => c.desktop.menu_owner = A,
            4 => c.desktop.mark.set(true),
            _ => c.desktop.menu_command = "other:",
        }
        let result = c.run(operation(input), &|| false);
        if change == 0 {
            assert_eq!(
                serde_json::to_value(result.unwrap()).unwrap(),
                json!({"op":"hotkey","accepted":true,"verified":true})
            );
        } else {
            assert!(result.is_err());
        }
        assert_eq!(c.desktop.writes.get(), usize::from(change == 0));
    }
}

#[test]
fn never_exposes_clipboard_or_unbound_keys_or_accepts_an_unscoped_click() {
    let id = format!("bg_{}", Uuid::new_v4().simple());
    for (key, flags) in [("x", 0), ("C", 1), ("v", 4), ("q", 8), ("F5", 0)] {
        let mut c = Controller::new(fixture());
        c.desktop.shortcut = Some((key, flags));
        let values = execute(&mut c, json!({"op":"menu_list","path":["File"]}));
        assert!(values["items"][0].get("keys").is_none());
    }
    for bad in [
        json!({"op":"hotkey","controlId":id,"path":["File","Copy"],"keys":["cmd","c"]}),
        json!({"op":"press","fieldId":id,"key":"return"}),
        json!({"op":"type","fieldId":id,"text":"word","insertAt":"cursor"}),
        json!({"op":"visual_click","controlId":id,"controlLabel":"Count"}),
        json!({"op":"visual_find","controlLabel":"Count","x":100}),
        json!({"op":"visual_click","controlId":id,"controlLabel":"Count","visualMethod":"window_event"}),
        json!({"op":"visual_click","controlId":id,"controlLabel":"Count","visualMethod":"window_event","expectLabel":" "}),
        json!({"op":"visual_click","controlId":id,"controlLabel":"Count","visualMethod":"window_event","expectLabel":"Done","y":200}),
    ] {
        let mut input = args();
        input
            .as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        assert!(Request::parse(&input).is_err(), "{input}");
    }
}

#[test]
fn status_checks_never_treat_a_missing_read_or_a_preexisting_label_as_success() {
    for change in 0..5 {
        let mut c = Controller::new(fixture());
        let mut action = prepare(&mut c, 1);
        action["expectLabel"] = json!("Done");
        match change {
            0 => c.desktop.status.set(Some(true)),
            1 => c.desktop.status.set(None),
            2 => {
                c.desktop.press_effect = |d| {
                    d.status.set(None);
                    Ok(())
                }
            }
            3 => {
                c.desktop.press_effect = |d| {
                    d.status.set(Some(true));
                    Ok(())
                }
            }
            _ => {}
        }
        let result = c.run(operation(action), &|| false);
        if change < 2 {
            assert!(result.is_err());
        } else {
            let out = serde_json::to_value(result.unwrap()).unwrap();
            assert_eq!(out["accepted"], true);
            assert_eq!(out["verified"], change == 3);
        }
        assert_eq!(c.desktop.writes.get(), usize::from(change >= 2));
        if change == 4 {
            assert!(c.desktop.observations.get() > 2);
        }
    }
}

#[test]
fn handoff_clears_bindings_without_polling_and_only_the_retained_window_can_resume() {
    for change in 0..5 {
        let mut c = Controller::new(fixture());
        let id = inspect(&mut c);
        let key = c.previews[0].key.clone();
        let created = c.previews[0].created;
        c.desktop.focus.set(B);
        c.watch_focus();
        assert!(c.inspections.is_empty());
        let frame = c.capture(&key);
        assert!(frame.jpeg_base64.is_empty() && frame.window_title.is_none());
        assert_eq!(frame.background_state, Some(PreviewState::TakenOver));
        assert!(call(Some(&id)).pending_read().is_none());
        c.desktop.focus.set(A);
        assert_eq!(
            c.capture(&key).background_state,
            Some(PreviewState::TakenOver)
        );
        assert_eq!(c.previews[0].created, created);
        c.previews[0].handoff = Handoff::Settling(Instant::now() - Duration::from_secs(1));
        match change {
            0 => {}
            1 => c.desktop.windows = vec![3],
            2 => c.previews[0].created -= LIFETIME,
            3 => c.previews[0].cancelled = Arc::new(|| true),
            _ => c.desktop.focus.set(B),
        }
        let frame = c.capture(&key);
        assert_eq!(
            frame.background_state == Some(PreviewState::Live),
            change == 0
        );
        assert!(c.run(call(Some(&id)), &|| false).is_err());
        assert_eq!(c.desktop.writes.get(), 0);
    }
}

#[test]
fn a_queued_read_never_follows_an_expired_session_or_replacement_window() {
    for change in 0..5 {
        let mut c = Controller::new(fixture());
        inspect(&mut c);
        c.desktop.focus.set(B);
        let read = call(None);
        let next = read.pending_read().unwrap();
        assert!(matches!(c.run(read,&||false),Err(e) if e==HANDOFF));
        c.desktop.focus.set(A);
        c.previews[0].handoff = Handoff::Settling(Instant::now() - Duration::from_secs(1));
        match change {
            0 => {}
            1 => c.desktop.windows = vec![3],
            2 => c.previews[0].created -= LIFETIME,
            3 => c.previews[0].key.id = "other".into(),
            _ => c.previews[0].cancelled = Arc::new(|| true),
        }
        let result = c.run(next, &|| false);
        assert_eq!(result.is_ok(), change == 0);
        assert_eq!(c.desktop.writes.get(), 0);
    }
}

#[tokio::test]
async fn worker_keeps_preview_available_during_handoff_and_resumes_only_reads() {
    use std::sync::atomic::AtomicU8;
    static ACTIVE: AtomicU8 = AtomicU8::new(A);
    let worker = Worker::start(|| DesktopFixture {
        current_focus: |_| ACTIVE.load(Ordering::SeqCst),
        effect: |_, _| panic!("a write was replayed after handoff"),
        ..fixture()
    })
    .unwrap();
    let Outcome::Inspect { fields, .. } = worker.execute(call(None)).await.unwrap() else {
        panic!()
    };
    let id = &fields[0].field_id;
    ACTIVE.store(B, Ordering::SeqCst);
    let blocked = worker.execute(call(Some(id))).await;
    assert_eq!(blocked.err().as_deref(), Some(HANDOFF));

    let read = call(None);
    let key = read.preview_key.clone();
    let pending = worker.execute(read);
    tokio::pin!(pending);
    // Enqueue the read first. The worker must still serve a preview
    // request while the same-window read is waiting for the user.
    tokio::select! {
        biased;
        _ = &mut pending => panic!("read finished during handoff"),
        frame = worker.preview(key.clone()) => {
            let frame = frame.unwrap();
            assert_eq!(frame.background_state, Some(PreviewState::TakenOver));
            assert!(frame.jpeg_base64.is_empty());
        }
    }
    ACTIVE.store(A, Ordering::SeqCst);
    let result = tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .unwrap();
    let Ok(Outcome::Inspect { fields, .. }) = result else {
        panic!()
    };
    assert_ne!(&fields[0].field_id, id);
    let frame = worker.preview(key).await.unwrap();
    assert_eq!(frame.background_state, Some(PreviewState::Live));
    assert!(worker.execute(call(Some(id))).await.is_err());
}

#[test]
fn a_closed_binding_cannot_resume_but_a_new_inspection_can_start_over() {
    let mut c = Controller::new(fixture());
    let id = inspect(&mut c);
    let read = call(None);
    let queued = read.pending_read().unwrap();
    c.desktop.focus.set(B);
    assert!(matches!(c.run(read, &|| false), Err(e) if e == HANDOFF));
    c.desktop.focus.set(A);
    c.previews[0].handoff = Handoff::Closed;
    assert!(c.run(queued, &|| false).is_err());
    assert!(c.run(call(Some(&id)), &|| false).is_err());
    assert_ne!(id, inspect(&mut c));
    assert_eq!(c.desktop.writes.get(), 0);
}

#[test]
fn web_append_requires_explicit_plain_text_and_internal_field_ownership() {
    for change in 0..6 {
        let mut c = Controller::new(fixture());
        c.desktop.web_field = true;
        c.desktop.editor_ready = true;
        c.desktop.selection.set(Some(Selection {
            start: 0,
            length: 0,
        }));
        let result = execute(&mut c, json!({"op":"inspect"}));
        let field = &result["fields"][0];
        assert_eq!(field["requiresPlainTextRewrite"], true);
        let mut input = json!({"op":"type","fieldId":field["fieldId"],"text":"!","insertAt":"end","rewritePlainText":true});
        match change {
            0 => {}
            1 => input["rewritePlainText"] = json!(false),
            2 => c.desktop.editor_ready = false,
            3 => c.desktop.menu_owner = A,
            4 => c.desktop.web_field = false,
            _ => input = json!({"op":"press","fieldId":field["fieldId"],"key":"delete"}),
        }
        let ok = c.run(operation(input), &|| false).is_ok();
        assert_eq!(ok, change == 0);
        assert_eq!(c.desktop.writes.get(), usize::from(change == 0));
        assert_eq!(
            *c.desktop.text.borrow(),
            if change == 0 {
                format!("{OLD}!")
            } else {
                OLD.to_owned()
            }
        );
    }
}

#[test]
fn keyboard_aliases_are_bound_before_permission_and_reject_global_input_options() {
    let id = format!("bg_{}", Uuid::new_v4().simple());
    let foreground = json!({
        "action": "act", "op": "type", "text": "draft",
        "foreground": true, "rewritePlainText": true
    });
    assert!(crate::preflight_tool_args(&foreground)
        .is_some_and(|error| error.contains("background control")));
    for mut args in [
        json!({"action":"act","op":"type","fieldId":id,"text":"draft"}),
        json!({"action":"act","op":"press","fieldId":id,"key":"backspace"}),
        json!({"action":"act","op":"hotkey","controlId":id,"path":["File","Save"],"keys":["cmd","s"]}),
    ] {
        args["bundleId"] = json!("test.editor");
        args["windowTitle"] = json!("Draft");
        let routed = crate::sanitize_tool_args(&args);
        assert_eq!(routed["action"], "background");
        assert!(ha_core::tool_defs::mac_explicit_approval(&routed));
        assert!(crate::preflight_tool_args(&routed).is_none());
        for (key, value) in [
            ("foreground", json!(true)),
            ("typingDelayMs", json!(10)),
            ("x", json!(20)),
        ] {
            let mut conflict = args.clone();
            conflict[key] = value;
            assert!(crate::preflight_tool_args(&crate::sanitize_tool_args(&conflict)).is_some());
        }
    }
}
