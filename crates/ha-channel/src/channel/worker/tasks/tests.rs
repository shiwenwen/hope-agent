use super::*;
use ha_core::channel::types::SecurityConfig;
use ha_core::cron::{CronSchedule, NewCronJob};
use serde_json::json;

fn msg() -> MsgContext {
    MsgContext {
        channel_id: ChannelId::Telegram,
        account_id: "bot".into(),
        sender_id: "owner".into(),
        sender_name: None,
        sender_username: None,
        sender_tenant_id: None,
        chat_id: "owner".into(),
        chat_type: ChatType::Dm,
        chat_title: None,
        thread_id: None,
        message_id: "100".into(),
        text: Some("/tasks".into()),
        media: vec![],
        reply_to_message_id: None,
        timestamp: Utc::now(),
        was_mentioned: false,
        raw: serde_json::Value::Null,
    }
}

fn fixture() -> (tempfile::TempDir, Store, Scope, CronJob) {
    let dir = tempfile::tempdir().unwrap();
    let sessions = Arc::new(SessionDB::open(&dir.path().join("sessions.db")).unwrap());
    let channels = Arc::new(ChannelDB::new(sessions.clone()));
    channels.migrate().unwrap();
    let cron = Arc::new(CronDB::open(&dir.path().join("cron.db")).unwrap());
    let sid = channels
        .resolve_or_create_session(
            "telegram",
            "bot",
            "owner",
            None,
            Some("owner"),
            None,
            None,
            &ChatType::Dm,
            "primary",
        )
        .unwrap();
    let chat = channels.get_conversation_by_session(&sid).unwrap().unwrap();
    let scope = Scope::from_chat(&msg(), &sid, &chat).unwrap();
    let job: NewCronJob = serde_json::from_value(json!({
        "name":"Morning report",
        "schedule":{"type":"every","interval_ms":3600000},
        "payload":{"type":"agentTurn","prompt":"sensitive instructions"},
        "deliveryTargets":[{"channelId":"telegram","accountId":"bot","chatId":"owner"}]
    }))
    .unwrap();
    let job = cron.add_job(&job).unwrap();
    (
        dir,
        Store {
            channels,
            sessions,
            cron,
        },
        scope,
        job,
    )
}

fn display(step: Step) -> Menu {
    let Step::Display(menu) = step else {
        panic!("unexpected write");
    };
    menu
}

fn first(menu: &Menu) -> &str {
    menu.buttons[0][0]
        .callback_data
        .as_deref()
        .unwrap()
        .strip_prefix("slash:tasks ")
        .unwrap()
}

#[test]
fn no_implicit_admin_or_group_access_and_no_cross_route_tasks() {
    let mut config = ChannelAccountConfig {
        id: "bot".into(),
        channel_id: ChannelId::Telegram,
        label: "bot".into(),
        enabled: true,
        agent_id: None,
        credentials: json!({}),
        settings: json!({}),
        security: SecurityConfig::default(),
        auto_approve_tools: true,
        notify_session_eviction: true,
        notify_startup: true,
    };
    config.security.admin_ids.push("owner".into());
    assert!(!manager(&config, "owner"));
    config.settings = json!({"taskManagerIds":["owner"]});
    assert!(manager(&config, "owner"));
    assert!(!manager(&config, "other"));
    let (_dir, db, scope, mut job) = fixture();
    let chat = db
        .channels
        .get_conversation_by_session(&scope.session)
        .unwrap()
        .unwrap();
    let mut inbound = msg();
    for id in [ChannelId::WeChat, ChannelId::Telegram, ChannelId::Feishu] {
        inbound.channel_id = id;
        assert!(private(&inbound));
    }
    inbound.chat_type = ChatType::Group;
    assert!(!private(&inbound));
    assert!(Scope::from_chat(&inbound, &scope.session, &chat).is_none());
    assert!(scope.visible(&job));
    job.delivery_targets[0].thread_id = Some("other".into());
    assert!(!scope.visible(&job));
    job.delivery_targets[0].thread_id = None;
    job.delivery_targets[0].stale = true;
    assert!(!scope.visible(&job));
    job.payload = CronPayload::SessionTurn {
        session_id: "foreign".into(),
        prompt: "x".into(),
    };
    assert!(!scope.visible(&job));
    job.payload = CronPayload::SessionTurn {
        session_id: scope.session.clone(),
        prompt: "x".into(),
    };
    assert!(scope.visible(&job));
    job.payload = CronPayload::SessionLoop {
        loop_id: "l".into(),
        session_id: scope.session.clone(),
        prompt: "x".into(),
        agent_id: None,
        goal_id: None,
    };
    assert!(!scope.visible(&job));
}

#[test]
fn back_finds_the_current_task_page_and_time_menu_omits_unchanged_interval() {
    let (_dir, db, scope, _) = fixture();
    for i in 1..=view::PAGE_SIZE {
        let new: NewCronJob = serde_json::from_value(json!({
            "name":format!("Report {i}"),
            "schedule":{"type":"every","interval_ms":3600000},
            "payload":{"type":"agentTurn","prompt":"only on desktop"},
            "deliveryTargets":[{"channelId":"telegram","accountId":"bot","chatId":"owner"}]
        }))
        .unwrap();
        db.cron.add_job(&new).unwrap();
    }
    let last = display(open(&db, &scope, "page 2", true).unwrap());
    let key = first(&last);
    let detail = display(open(&db, &scope, key, true).unwrap());
    let back = detail
        .buttons
        .iter()
        .flatten()
        .find_map(|b| b.callback_id().strip_prefix("slash:tasks list "))
        .unwrap();
    assert_eq!(key, back);
    let page = display(open(&db, &scope, &format!("list {back}"), true).unwrap());
    assert!(page.content.contains("2/2"));
    assert_eq!(first(&page), key);
    let time = display(open(&db, &scope, &format!("time {key}"), false).unwrap());
    assert!(!time.content.contains(&format!("/tasks time {key} 1h")));
    assert!(time.content.contains(&format!("/tasks time {key} 2h")));
}

#[test]
fn controls_are_copyable_short_and_require_one_bound_confirmation() {
    let (_dir, db, scope, job) = fixture();
    let cards = display(open(&db, &scope, "", true).unwrap());
    let text = display(open(&db, &scope, "", false).unwrap());
    let key = first(&cards);
    assert!(text.content.contains(&format!("/tasks {key}")));
    assert!(!text.content.contains("sensitive instructions"));
    for args in [
        key.to_string(),
        format!("time {key}"),
        format!("history {key}"),
        format!("pause {key}"),
    ] {
        let menu = display(open(&db, &scope, &args, true).unwrap());
        assert!(menu
            .buttons
            .iter()
            .flatten()
            .all(|b| b.callback_id().len() <= 64));
    }
    let menu = display(open(&db, &scope, &format!("pause {key}"), true).unwrap());
    assert_eq!(
        db.cron.get_job(&job.id).unwrap().unwrap().status,
        CronJobStatus::Active
    );
    let confirm = first(&menu);
    let mut foreign = scope.clone();
    foreign.sender = "another-person".into();
    assert!(display(open(&db, &foreign, confirm, true).unwrap())
        .buttons
        .is_empty());
    foreign = scope.clone();
    foreign.attach += 1;
    assert!(display(open(&db, &foreign, confirm, true).unwrap())
        .buttons
        .is_empty());
    let Step::Commit(pending, current) = open(&db, &scope, confirm, true).unwrap() else {
        panic!("missing write");
    };
    assert!(db.cron.edit_schedule_cas(&current, &pending.edit).unwrap());
    assert!(!db.cron.edit_schedule_cas(&current, &pending.edit).unwrap());
    assert!(display(open(&db, &scope, confirm, true).unwrap())
        .buttons
        .is_empty());
    assert!(
        display(open(&db, &scope, &format!("resume {key}"), true).unwrap())
            .buttons
            .is_empty()
    );
    let paused_job = db.cron.get_job(&job.id).unwrap().unwrap();
    assert_eq!(paused_job.status, CronJobStatus::Paused);
    let change = display(
        open(
            &db,
            &scope,
            &format!("time {} 90m", scope.key(&paused_job)),
            true,
        )
        .unwrap(),
    );
    let Step::Commit(pending, current) = open(&db, &scope, first(&change), true).unwrap() else {
        panic!("missing reschedule");
    };
    assert!(db.cron.edit_schedule_cas(&current, &pending.edit).unwrap());
    let edited = db.cron.get_job(&job.id).unwrap().unwrap();
    assert_eq!(edited.status, CronJobStatus::Paused);
    assert!(matches!(
        edited.schedule,
        CronSchedule::Every {
            interval_ms: 5_400_000,
            ..
        }
    ));
    assert!(db
        .cron
        .edit_schedule_cas(&edited, &ScheduleEdit::Resume)
        .unwrap());
    let resumed = db.cron.get_job(&job.id).unwrap().unwrap();
    assert_eq!(resumed.status, CronJobStatus::Active);
    assert!(resumed.next_run_at.is_some() && resumed.revision == job.revision + 3);
    assert_eq!(
        serde_json::to_value(&resumed.payload).unwrap(),
        serde_json::to_value(job.payload).unwrap()
    );
    assert!(scope.target(&resumed).is_some());
}

#[test]
fn cancelled_expired_and_superseded_previews_cannot_write() {
    let (_dir, db, scope, job) = fixture();
    let menu = preview(&scope, &job, ScheduleEdit::Pause, true);
    let confirm = first(&menu);
    let cancel = confirm.replace("confirm", "cancel");
    display(open(&db, &scope, &cancel, true).unwrap());
    display(open(&db, &scope, confirm, true).unwrap());
    let menu = preview(&scope, &job, ScheduleEdit::Pause, true);
    let code = first(&menu).strip_prefix("confirm ").unwrap();
    PENDING.lock().unwrap().get_mut(code).unwrap().expires = Instant::now();
    display(open(&db, &scope, first(&menu), true).unwrap());
    let menu = preview(&scope, &job, ScheduleEdit::Pause, true);
    let mut desktop = job.clone();
    desktop.name = "New name".into();
    db.cron.update_job(&desktop).unwrap();
    display(open(&db, &scope, first(&menu), true).unwrap());
    assert!(!db
        .cron
        .edit_schedule_cas(&job, &ScheduleEdit::Pause)
        .unwrap());
    assert_eq!(db.cron.get_job(&job.id).unwrap().unwrap().name, "New name");
}

#[test]
fn switching_away_and_back_never_revives_an_old_confirmation() {
    let (_dir, db, original, job) = fixture();
    let other = db.sessions.create_session("primary").unwrap();
    let current = || {
        let chat = db
            .channels
            .get_conversation_by_session(&original.session)
            .unwrap()
            .unwrap();
        Scope::from_chat(&msg(), &original.session, &chat).unwrap()
    };
    for explicit in [true, false] {
        let before = current();
        let preview = preview(&before, &job, ScheduleEdit::Pause, false);
        let command = preview
            .content
            .lines()
            .find_map(|line| line.split_once("/tasks confirm "))
            .unwrap()
            .1;
        for sid in [&other.id, &original.session] {
            if explicit {
                db.channels
                    .attach_session(
                        "telegram",
                        "bot",
                        "owner",
                        None,
                        sid,
                        ha_core::channel::db::ATTACH_SOURCE_ATTACH,
                        Some("owner"),
                        None,
                        None,
                        &ChatType::Dm,
                    )
                    .unwrap();
            } else {
                assert!(db
                    .channels
                    .update_session("telegram", "bot", "owner", None, sid)
                    .unwrap());
            }
        }
        let after = current();
        assert_eq!(before.attach, after.attach);
        assert_eq!(before.generation + 2, after.generation);
        assert_ne!(before.key(&job), after.key(&job));
        let rejected = display(open(&db, &after, &format!("confirm {command}"), true).unwrap());
        assert!(rejected.buttons.is_empty());
        assert_eq!(
            db.cron.get_job(&job.id).unwrap().unwrap().revision,
            job.revision
        );
    }
}

#[test]
fn a_new_claim_invalidates_a_preview_and_pause_does_not_abort_the_run() {
    let (_dir, db, scope, job) = fixture();
    let menu = preview(&scope, &job, ScheduleEdit::Pause, true);
    let claim = db
        .cron
        .claim_immediate_job_for_execution(&job)
        .unwrap()
        .unwrap();
    assert!(display(open(&db, &scope, first(&menu), true).unwrap())
        .buttons
        .is_empty());
    assert!(!db
        .cron
        .edit_schedule_cas(&job, &ScheduleEdit::Pause)
        .unwrap());
    let live = db.cron.get_job(&job.id).unwrap().unwrap();
    assert!(view::time_menu(&scope, &live, true, false)
        .buttons
        .is_empty());
    let edit = ScheduleEdit::Reschedule(CronSchedule::Every {
        interval_ms: 120_000,
        start_at: None,
    });
    assert!(!db.cron.edit_schedule_cas(&live, &edit).unwrap());
    let fresh = preview(&scope, &live, ScheduleEdit::Pause, true);
    assert!(fresh.content.contains(words::ongoing()));
    let Step::Commit(change, running) = open(&db, &scope, first(&fresh), true).unwrap() else {
        panic!("current pause should still be actionable");
    };
    assert!(db.cron.edit_schedule_cas(&running, &change.edit).unwrap());
    let paused = db.cron.get_job(&job.id).unwrap().unwrap();
    assert_eq!(paused.status, CronJobStatus::Paused);
    assert_eq!(
        paused.running_at.as_deref(),
        Some(claim.claimed_at.as_str())
    );
    assert!(db
        .cron
        .clear_running_if_owner(&job.id, &claim.claimed_at)
        .unwrap());
}

#[test]
fn history_requires_positive_delivery_to_this_exact_route() {
    let (_dir, db, scope, job) = fixture();
    let now = db
        .cron
        .claim_immediate_job_for_execution(&job)
        .unwrap()
        .unwrap()
        .claimed_at;
    let run = db
        .cron
        .add_running_run_log(&job.id, &scope.session, &now)
        .unwrap();
    db.cron
        .finalize_run_log(
            run,
            "success",
            &now,
            Some(22),
            Some("only this chat"),
            None,
            Some("delivered"),
        )
        .unwrap();
    assert!(db.cron.clear_running_if_owner(&job.id, &now).unwrap());
    let view = || view::history(&db, &scope, &job, 1, true).unwrap().content;
    assert!(!view().contains("only this chat"));
    let target = scope.target(&job).unwrap();
    let mut other = target.clone();
    other.chat_id = "not-me".into();
    db.cron
        .update_terminal_run_delivery_status(
            run,
            Some("partial"),
            &[ha_core::cron::delivery_route_key(&other)],
        )
        .unwrap();
    assert!(!view().contains("only this chat"));
    db.cron
        .update_terminal_run_delivery_status(
            run,
            Some("partial"),
            &[ha_core::cron::delivery_route_key(target)],
        )
        .unwrap();
    assert!(view().contains("only this chat"));
    assert!(!view().contains("sensitive instructions"));
    let mut threaded = target.clone();
    threaded.thread_id = Some(String::new());
    assert!(!db.cron.delivered_to(run, &threaded).unwrap());
    threaded.thread_id = Some("another-topic".into());
    assert!(!db.cron.delivered_to(run, &threaded).unwrap());
    let mut another = target.clone();
    another.account_id = "other-bot".into();
    assert!(!db.cron.delivered_to(run, &another).unwrap());
    assert!(view::history(&db, &scope, &job, usize::MAX, true)
        .unwrap()
        .buttons
        .is_empty());
}

#[tokio::test]
async fn only_the_delivered_view_can_edit_the_original_message() {
    use super::super::menu::{action, capture, is_control, remember, Action};
    let (_dir, db, scope, _) = fixture();
    let mut inbound = msg();
    inbound.raw = json!({"slash_callback_rest":"model page 2"});
    inbound.text = Some("/model page 2".into());
    assert!(is_control(inbound.text.as_deref()));
    assert!(is_control(Some("/TASKS confirm 123")));
    assert!(super::super::menu::private_view("/tasks confirm XXX"));
    assert!(super::super::menu::private_view("/model #d24f00b"));
    assert!(super::super::menu::private_view("/models"));
    assert!(!super::super::menu::private_view("/model specified-name"));
    assert!(!is_control(None));
    assert!(!is_control(Some("/tasks_extra")));
    let mut menu = Menu::new("Page 1", true);
    menu.page_links("model page", 1, 3);
    let binding = capture(&db.channels, &inbound, &scope.session)
        .await
        .unwrap();
    remember(&inbound, Some(&binding), Some("100"), &menu.buttons);
    let mut other = inbound.clone();
    other.message_id = "101".into();
    assert!(matches!(action(&other, Some(&binding)), Action::Expired));
    other = inbound.clone();
    other.sender_id = "guest".into();
    assert!(matches!(action(&other, Some(&binding)), Action::Expired));
    assert!(matches!(action(&inbound, None), Action::Expired));
    assert!(matches!(action(&inbound, Some(&binding)), Action::Edit));
    assert!(matches!(action(&inbound, Some(&binding)), Action::Expired));
    remember(&inbound, Some(&binding), Some("100"), &menu.buttons);
    let other = db.sessions.create_session("primary").unwrap();
    for sid in [&other.id, &scope.session] {
        assert!(db
            .channels
            .update_session("telegram", "bot", "owner", None, sid)
            .unwrap());
    }
    let rebound = capture(&db.channels, &inbound, &scope.session)
        .await
        .unwrap();
    assert_ne!(binding, rebound);
    assert!(matches!(action(&inbound, Some(&rebound)), Action::Expired));
    inbound.raw = json!({});
    assert!(matches!(action(&inbound, Some(&binding)), Action::Send));
}
