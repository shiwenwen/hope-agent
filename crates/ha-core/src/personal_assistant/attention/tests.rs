use super::*;
use crate::personal_assistant::items::{
    AssistantCheckChange, AssistantCheckTime, AssistantCheckTrigger, AssistantItem,
};
use crate::personal_assistant::research::*;
use crate::personal_assistant::tests::{
    admit as admit_item, input as item_input, seed_source, seed_target,
};
use crate::personal_assistant_im::{
    DirectMessageSource, IngressOutcome, PollLease, SessionGrant, TelegramInput, TelegramInputKind,
};
use crate::session::CreateStreamRun;
use chrono::Timelike;
use std::sync::Arc;
fn isolated(test: impl FnOnce(Arc<SessionDB>, &std::path::Path)) {
    let directory = tempfile::tempdir().unwrap();
    crate::test_support::with_env_vars(&[("HA_DATA_DIR", directory.path())], || {
        let db = Arc::new(SessionDB::open(&directory.path().join("sessions.db")).unwrap());
        crate::channel::db::ChannelDB::new(db.clone())
            .migrate()
            .unwrap();
        let workspace = directory.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        db.conn.lock().unwrap().execute("INSERT INTO sessions(id,agent_id,title,working_dir,created_at,updated_at) VALUES('work','ha-main','Work',?1,'now','now')",[workspace.to_str().unwrap()]).unwrap();
        let settings = super::super::policy::AssistantPolicySettings {
            research_enabled: true,
            ..Default::default()
        };
        db.request_assistant_policy(0, settings).unwrap();
        // Unit fixture: no config or Primary process is published by this helper.
        db.conn.lock().unwrap().execute("UPDATE assistant_policy_gate SET applied_revision=requested_revision,applied_json=requested_json",[]).unwrap();
        test(db, &workspace);
    });
}
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}
fn input(path: &str) -> AssistantSourceInput {
    AssistantSourceInput {
        request_key: uuid::Uuid::new_v4().to_string(),
        session_id: "work".into(),
        relative_path: path.into(),
        focus: "Watch for a meeting conflict and prepare two useful alternatives".into(),
        duration_days: 7,
    }
}
fn share(db: Arc<SessionDB>, root: &std::path::Path, path: &str) -> AssistantSource {
    std::fs::write(
        root.join(path),
        "Planning: Friday 09:00\nReview: Friday 10:00\n",
    )
    .unwrap();
    runtime().block_on(create_source(db, input(path))).unwrap()
}
fn claim(db: &SessionDB) -> PendingResearch {
    db.claim_assistant_research(chrono::Utc::now().timestamp())
        .unwrap()
        .unwrap()
}
fn admit(db: &SessionDB, pending: &PendingResearch) -> String {
    let proof = db.research_proof(&pending.run_id).unwrap();
    let execution = uuid::Uuid::new_v4().to_string();
    let registration = db
        .admit_research_stream(
            &proof,
            &crate::session::CreateStreamRun {
                run_id: execution.clone(),
                session_id: pending.session_id.clone(),
                source: "assistant_research".into(),
                stream_id: Some(uuid::Uuid::new_v4().to_string()),
                turn_id: None,
                provider_shape: None,
            },
        )
        .unwrap();
    assert!(!registration.1.is_empty());
    execution
}
fn finding(source: &AssistantSource) -> ResearchFindingInput {
    ResearchFindingInput {
        attention_until: None,
        topic_key: "meeting-conflict".into(),
        fact: "The supplied agenda has changed".into(),
        inference: "The meetings may overlap".into(),
        uncertainty: "Confirm travel time before choosing".into(),
        prepared: "Option A: move the review. Option B: join remotely.".into(),
        references: vec![SourceReference {
            source_id: source.id.clone(),
            revision: source.revision,
            version: source.version.clone().unwrap(),
            start_line: 1,
            end_line: 1,
        }],
    }
}
fn publish(db: &SessionDB, execution: &str, source: &AssistantSource) {
    db.report_assistant_research(execution, vec![finding(source)])
        .unwrap();
    assert!(
        db.list_assistant_findings(chrono::Utc::now().timestamp())
            .unwrap()
            .is_empty(),
        "a proposal is not a committed result"
    );
    db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE chat_stream_runs SET status='committed' WHERE run_id=?1",
            [execution],
        )
        .unwrap();
    db.settle_assistant_research(chrono::Utc::now().timestamp())
        .unwrap();
}

fn configure(db: &SessionDB, route: super::super::policy::AssistantNoticeRoute) {
    let current = db.assistant_policy_status().unwrap();
    let settings = super::super::policy::AssistantPolicySettings {
        research_enabled: true,
        notice_route: route,
        timezone: Some("UTC".into()),
        quiet_start_hour: (chrono::Utc::now().hour() + 2) % 24,
        quiet_end_hour: (chrono::Utc::now().hour() + 3) % 24,
        desktop_to_im_notices: true,
        ..Default::default()
    };
    db.request_assistant_policy(current.requested_revision, settings)
        .unwrap();
    db.conn.lock().unwrap().execute("UPDATE assistant_policy_gate SET applied_revision=requested_revision,applied_json=requested_json",[]).unwrap();
    // This fixture activates policy in the preceding second. Boundary tests
    // below install their own exact event and activation timestamps.
    db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE assistant_attention_boundary SET eligible_after=?1,desktop_eligible_after=?1",
            [now() - 1],
        )
        .unwrap();
}
fn connected(db: &SessionDB, now: i64) -> PollLease {
    db.save_assistant_im_connection(100, "private_bot", &uuid::Uuid::new_v4().to_string(), now)
        .unwrap();
    let code = db.begin_assistant_im_pairing(now).unwrap();
    let lease = db.assistant_im_poll_lease(now).unwrap().unwrap();
    let event = |id, kind| TelegramInput {
        update_id: id,
        sent_at: Some(now),
        user_id: 42,
        chat_id: 42,
        kind,
    };
    db.receive_assistant_im_update(
        &lease,
        event(1, TelegramInputKind::PairCode(code.code)),
        now,
    )
    .unwrap();
    let activation = db
        .confirm_assistant_im_pairing(lease.generation, 42, 42, now)
        .unwrap();
    let token = activation
        .callback_data
        .strip_prefix(crate::personal_assistant_im::ACTIVATE_PREFIX)
        .unwrap()
        .to_owned();
    db.receive_assistant_im_update(&lease, event(2, TelegramInputKind::Activate(token)), now)
        .unwrap();
    db.set_assistant_im_notifications_paused(false).unwrap();
    // Pairing predates the test's newly produced events, without sleeping.
    db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE assistant_attention_boundary SET im_eligible_after=?1",
            [now - 1],
        )
        .unwrap();
    db.assistant_im_poll_lease(now).unwrap().unwrap()
}
fn consent(db: &SessionDB, source: &AssistantSource, enabled: bool, lease: &PollLease, now: i64) {
    let (_, revision) =
        source_disclosure_status(&db.read_conn().unwrap(), &source.id, source.revision, now)
            .unwrap();
    db.set_assistant_source_im_disclosure(
        &source.id,
        source.revision,
        enabled,
        revision,
        &lease.connection_id,
        lease.generation,
        now,
    )
    .unwrap();
}
fn claim_notice(db: &SessionDB, route: &str, now: i64) -> Option<claims::Claimed> {
    db.reconcile_assistant_attention(now).unwrap();
    let mut conn = db.conn.lock().unwrap();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let keys = claims::preflight_keys(&tx, route, now).unwrap();
    let result = claims::claim(
        &tx,
        &keys,
        route,
        None,
        &uuid::Uuid::new_v4().to_string(),
        now,
    )
    .unwrap();
    tx.commit().unwrap();
    result
}
fn source_finding(db: Arc<SessionDB>, root: &std::path::Path) -> AssistantSource {
    let source = share(db.clone(), root, "agenda.md");
    db.request_assistant_source_review(&source.id, &uuid::Uuid::new_v4().to_string(), now())
        .unwrap();
    let pending = claim(&db);
    let execution = admit(&db, &pending);
    publish(&db, &execution, &source);
    source
}
fn seed_item(db: &SessionDB) -> String {
    seed_item_with_input(db, item_input("target"))
}
fn seed_item_with_input(
    db: &SessionDB,
    input: crate::personal_assistant::AssistantDispatchInput,
) -> String {
    let home = seed_source(db);
    seed_target(db, "target");
    let item = db.enqueue_personal_assistant_request(input).unwrap();
    admit_item(db, &home, &item, "worker-turn").unwrap();
    db.create_assistant_work_stream(&CreateStreamRun {
        run_id: "worker-stream".into(),
        session_id: "target".into(),
        source: "session_tool".into(),
        stream_id: None,
        turn_id: Some("worker-turn".into()),
        provider_shape: None,
    })
    .unwrap();
    item.id
}
fn verified(db: &SessionDB) {
    db.report_assistant_item(
        "target",
        "worker-stream",
        "done",
        "Verified by readback",
        None,
    )
    .unwrap();
    finish_item_run(db, "worker-stream", "worker-turn");
}
fn finish_item_run(db: &SessionDB, execution: &str, turn: &str) {
    let conn = db.conn.lock().unwrap();
    conn.execute(
        "UPDATE chat_stream_runs SET status='committed' WHERE run_id=?1",
        [execution],
    )
    .unwrap();
    conn.execute(
        "UPDATE chat_turns SET status='completed' WHERE id=?1",
        [turn],
    )
    .unwrap();
    drop(conn);
    db.reconcile_personal_assistant_requests().unwrap();
    db.settle_assistant_execution(execution).unwrap();
}

fn connected_direct(
    db: &SessionDB,
    platform: crate::personal_assistant_im::ImPlatform,
    subject: &str,
    at: i64,
) -> PollLease {
    use crate::personal_assistant_im::{direct_fixtures::peer, DirectInput, ACTIVATE_PREFIX};
    db.save_assistant_direct_connection(
        platform,
        subject,
        &uuid::Uuid::new_v4().to_string(),
        db.assistant_im_connection().unwrap().as_ref(),
        at,
    )
    .unwrap();
    let pairing = db.begin_assistant_im_pairing(at).unwrap();
    let expected = db.assistant_im_poll_lease(at).unwrap().unwrap();
    let send = |id: &str, text: String| {
        db.receive_assistant_direct_update(
            &expected,
            DirectInput {
                peer: peer(platform),
                message_id: id.into(),
                parent_id: None,
                sent_at: at,
                text,
            },
            at,
        )
        .unwrap()
    };
    assert_eq!(
        send("pair", format!("/ha_pair {}", pairing.code)),
        IngressOutcome::PairingCandidate
    );
    let chat = db
        .assistant_im_connection()
        .unwrap()
        .unwrap()
        .chat_id
        .unwrap();
    let prompt = db
        .confirm_assistant_im_pairing(expected.generation, chat, chat, at)
        .unwrap();
    assert_eq!(
        send(
            "activate",
            format!(
                "/ha_activate {}",
                prompt.callback_data.strip_prefix(ACTIVATE_PREFIX).unwrap()
            )
        ),
        IngressOutcome::Activated
    );
    db.set_assistant_im_notifications_paused(false).unwrap();
    db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE assistant_attention_boundary SET im_eligible_after=?1",
            [at - 1],
        )
        .unwrap();
    db.assistant_im_runtime_snapshot().unwrap().unwrap()
}

#[test]
fn personal_assistant_im_direct_work_notifies_once_and_never_moves_to_another_pairing() {
    use crate::personal_assistant_im::{CommandTerminal, DirectInput, ImPlatform};
    use crate::session::{ChatTurnStatus, NewMessage};
    for (platform, subject) in crate::personal_assistant_im::direct_fixtures::PLATFORMS {
        for phase in ["no_change", "switch_before_report", "switch_before_send"] {
            isolated(|db, _| {
                configure(&db, super::super::policy::AssistantNoticeRoute::Im);
                let at = now();
                let paired = connected_direct(&db, platform, subject, at);
                seed_target(&db, "target");
                let grant = || {
                    db.set_assistant_im_grant(
                        SessionGrant {
                            session_id: "target".into(),
                            revision: 0,
                            query_status: true,
                            delegate: true,
                            stop: false,
                            completion_notice: true,
                            expires_at: at + 3600,
                        },
                        at,
                    )
                    .unwrap()
                };
                grant();
                assert_eq!(
                    db.receive_assistant_direct_update(
                        &paired,
                        DirectInput {
                            peer: paired.peer.clone().unwrap(),
                            message_id: "task".into(),
                            parent_id: None,
                            sent_at: at,
                            text: "Ask the release team for a report".into(),
                        },
                        at
                    )
                    .unwrap(),
                    IngressOutcome::Queued
                );
                let command = db.assistant_im_pending_commands().unwrap().remove(0);
                let ctx = db
                    .prepare_assistant_im_context(&command.request_id, at)
                    .unwrap();
                db.claim_assistant_im_command(&command.request_id, at)
                    .unwrap()
                    .unwrap();
                let mut user = NewMessage::user(&ctx.text);
                user.source = Some("channel".into());
                db.append_message_and_create_chat_turn_with_id_surface_dispatch(
                    &ctx.request_id,
                    &ctx.view_session_id,
                    "channel",
                    None,
                    &user,
                    None,
                    None,
                    None,
                    Some(
                        db.foreground_stop_admission(Some(&ctx.view_session_id))
                            .unwrap(),
                    ),
                )
                .unwrap();
                let mut input = item_input("target");
                input.source_turn_id = ctx.request_id.clone();
                input.global_stop_epoch = db.global_stop_epoch().unwrap();
                let request = db
                    .enqueue_personal_assistant_request(input.clone())
                    .unwrap();
                assert_eq!(
                    db.enqueue_personal_assistant_request(input).unwrap().id,
                    request.id
                );
                let home = db.ensure_personal_assistant_home().unwrap();
                admit_item(&db, &home, &request, "worker-turn").unwrap();
                db.create_assistant_work_stream(&CreateStreamRun {
                    run_id: "worker-stream".into(),
                    session_id: "target".into(),
                    source: "session_tool".into(),
                    stream_id: None,
                    turn_id: Some("worker-turn".into()),
                    provider_shape: None,
                })
                .unwrap();
                db.finish_chat_turn_once(
                    &ctx.request_id,
                    ChatTurnStatus::Completed,
                    None,
                    None,
                    None,
                )
                .unwrap();
                db.settle_assistant_im_command(&ctx.request_id, CommandTerminal::Completed)
                    .unwrap();
                if phase == "switch_before_report" {
                    connected(&db, at);
                    grant();
                    let error = db
                        .report_assistant_item("target", "worker-stream", "done", "late", None)
                        .unwrap_err();
                    assert_eq!(
                        error.downcast_ref::<crate::personal_assistant_im::AssistantImError>(),
                        Some(&crate::personal_assistant_im::AssistantImError::PermissionDenied)
                    );
                    assert!(claim_notice(&db, "im", at + 61).is_none());
                    return;
                }
                verified(&db);
                if phase == "switch_before_send" {
                    connected(&db, at);
                    grant();
                }
                assert!(!db
                    .enqueue_assistant_im_request_completion(&request.id, at)
                    .unwrap());
                let notice = claim_notice(&db, "im", at + 61);
                if phase == "switch_before_send" {
                    assert!(notice.is_none(), "old work must never follow a new pairing");
                } else {
                    let notice = notice.expect("granted IM work has a completion notice");
                    assert!(db
                        .assistant_attention_im_send_current(&notice.id, at + 61)
                        .unwrap());
                    let lease = db.assistant_im_runtime_snapshot().unwrap().unwrap();
                    let receipt = db
                        .record_assistant_direct_receipt(&lease, "native-ack", at + 61)
                        .unwrap();
                    db.finish_assistant_attention_im(&notice.id, Some(receipt), at + 61)
                        .unwrap();
                    assert!(claim_notice(&db, "im", at + 122).is_none());
                    if platform == ImPlatform::Qqbot {
                        // A continuation quotes the outgoing notice. Its immediate
                        // reply must reference the new C2C message, not that notice
                        // or the original work request.
                        let time = at + 123;
                        let continuation = || DirectInput {
                            peer: lease.peer.clone().unwrap(),
                            message_id: "continue-c2c".into(),
                            parent_id: Some("native-ack".into()),
                            sent_at: time,
                            text: "Continue this work".into(),
                        };
                        assert_eq!(
                            db.receive_assistant_direct_update(&lease, continuation(), time)
                                .unwrap(),
                            IngressOutcome::Queued
                        );
                        assert_eq!(
                            db.receive_assistant_direct_update(&lease, continuation(), time)
                                .unwrap(),
                            IngressOutcome::Duplicate
                        );
                        let pending = db.assistant_im_pending_commands().unwrap();
                        assert_eq!(pending.len(), 1);
                        let command = &pending[0].request_id;
                        let next = db.prepare_assistant_im_context(command, time).unwrap();
                        assert_eq!(next.text, "Continue this work");
                        assert_eq!(next.targets.len(), 1);
                        let reply = db
                            .enqueue_assistant_im_dialog_reply(command, "Continuing", time)
                            .unwrap();
                        let delivery = db.prepare_assistant_im_delivery(time).unwrap().unwrap();
                        assert_eq!(delivery.id, reply);
                        assert_eq!(
                            db.assistant_qq_reply_id(
                                &lease,
                                DirectMessageSource::Dialog(reply.clone()),
                                time
                            )
                            .unwrap()
                            .as_deref(),
                            Some("continue-c2c")
                        );
                        assert!(db
                            .assistant_qq_reply_id(
                                &lease,
                                DirectMessageSource::Dialog(reply.clone()),
                                time + 3600
                            )
                            .unwrap()
                            .is_none());
                    }
                }
            });
        }
    }
}

#[test]
fn reopened_delegation_recovers_its_check_and_notifies_only_the_verified_result() {
    isolated(|db, root| {
        configure(&db, super::super::policy::AssistantNoticeRoute::Desktop);
        let source = root.join("review.txt");
        std::fs::write(&source, "pending").unwrap();
        let mut input = item_input("target");
        input.instruction =
            "Follow the review until approved, then deliver a short summary.".into();
        let criteria = "Read back the approval and deliver the review summary.";
        input.completion_criteria = Some(format!(" {criteria} "));
        let item_id = seed_item_with_input(&db, input.clone());
        assert_eq!(
            db.enqueue_personal_assistant_request(input.clone())
                .unwrap()
                .id,
            item_id
        );
        input.completion_criteria = Some("Different agreement".into());
        assert!(db.enqueue_personal_assistant_request(input).is_err());
        let accepted = &db.list_assistant_items().unwrap()[0];
        assert_eq!(accepted.completion_criteria.as_deref(), Some(criteria));

        assert_eq!(std::fs::read_to_string(&source).unwrap(), "pending");
        db.report_assistant_item_with_delay(
            "target",
            "worker-stream",
            "waiting",
            "Waiting for the review to be approved.",
            Some("Read review.txt and check the approval state."),
            Some(120),
        )
        .unwrap();
        finish_item_run(&db, "worker-stream", "worker-turn");
        assert!(claim_notice(&db, "desktop", now() + 61).is_none());
        let before = db.list_assistant_items().unwrap().pop().unwrap();
        let path = root_path(&db);
        drop(db);

        let reopened = SessionDB::open(&path).unwrap();
        let waiting = reopened.list_assistant_items().unwrap().pop().unwrap();
        assert_eq!(waiting.id, item_id);
        assert_eq!(waiting.completion_criteria.as_deref(), Some(criteria));
        assert_eq!(
            waiting.waiting_for.as_deref(),
            Some("Waiting for the review to be approved.")
        );
        assert_eq!(waiting.next_check, before.next_check);
        let check = waiting.next_check.unwrap();
        assert!(
            check.due_at > now(),
            "persisted check stays scheduled after reopening"
        );
        assert_eq!(
            check.instruction,
            "Read review.txt and check the approval state."
        );
        assert_eq!(reopened.queue_assistant_followups().unwrap(), 0);

        std::fs::write(&source, "approved").unwrap();
        let check_now = || AssistantCheckChange {
            item_revision: waiting.revision,
            check_version: check.check_version.clone().unwrap(),
            when: AssistantCheckTime::Now {},
        };
        reopened
            .reschedule_assistant_check(&item_id, check_now())
            .unwrap();
        assert!(reopened
            .reschedule_assistant_check(&item_id, check_now())
            .is_err());
        assert!(claim_notice(&reopened, "desktop", now() + 61).is_none());
        assert_eq!(reopened.queue_assistant_followups().unwrap(), 1);
        assert_eq!(reopened.queue_assistant_followups().unwrap(), 0);
        assert!(reopened
            .reschedule_assistant_check(&item_id, check_now())
            .is_err());
        let followup = reopened
            .queued_personal_assistant_requests(2)
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(
            reopened
                .assistant_item_for_request(&followup.id)
                .unwrap()
                .as_deref(),
            Some(item_id.as_str())
        );
        let home = reopened.ensure_personal_assistant_home().unwrap();
        admit_item(&reopened, &home, &followup, "recheck-turn").unwrap();
        reopened
            .create_assistant_work_stream(&CreateStreamRun {
                run_id: "recheck-stream".into(),
                session_id: "target".into(),
                source: "session_tool".into(),
                stream_id: None,
                turn_id: Some("recheck-turn".into()),
                provider_shape: None,
            })
            .unwrap();
        let context: serde_json::Value = serde_json::from_str(
            &reopened
                .assistant_execution_owner_events("recheck-stream")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(context["completionCriteria"], criteria);
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "approved");
        let result = reopened
            .append_message(
                "target",
                &crate::session::NewMessage {
                    persistence_run_id: Some("recheck-stream".into()),
                    logical_block_seq: Some(1),
                    ..crate::session::NewMessage::assistant("Review approved. Summary is ready.")
                },
            )
            .unwrap();
        reopened
            .report_assistant_item(
                "target",
                "recheck-stream",
                "done",
                "Review approved. Summary is ready.",
                None,
            )
            .unwrap();
        finish_item_run(&reopened, "recheck-stream", "recheck-turn");

        let items = reopened.list_assistant_items().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, item_id);
        assert!(matches!(
            items[0].state,
            super::super::items::ItemState::Done
        ));
        assert!(items[0].waiting_for.is_none() && items[0].next_check.is_none());
        let update = reopened.list_assistant_updates().unwrap().pop().unwrap();
        assert_eq!(update.item_id, item_id);
        assert_eq!(update.kind, "result");
        assert_eq!(update.target_session_id, "target");
        assert_eq!(update.result_message_id, Some(result));
        assert!(claim_notice(&reopened, "desktop", now() + 61).is_some());
        assert!(claim_notice(&reopened, "desktop", now() + 62).is_none());
    });
}

#[test]
fn source_disclosure_is_separate_default_off_and_actual_sent_text_stays_private() {
    isolated(|db, root| {
        configure(&db, super::super::policy::AssistantNoticeRoute::Im);
        let lease = connected(&db, now());
        let source = source_finding(db.clone(), root);
        assert!(!db.list_assistant_sources().unwrap()[0].im_summary_allowed);
        assert!(claim_notice(&db, "im", now() + 61).is_none());
        consent(&db, &source, true, &lease, now());
        let notice = claim_notice(&db, "im", now() + 61).unwrap();
        assert!(notice.body.contains("Option A"));
        assert!(notice.body.len() < 3500);
        assert!(db
            .assistant_attention_im_send_current(&notice.id, now() + 61)
            .unwrap());
        let conn = db.read_conn().unwrap();
        let copies: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE content LIKE '%Option A%'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(copies, 0);
        let copies: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM assistant_im_deliveries WHERE text LIKE '%Option A%'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(copies, 0);
        let copies: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM assistant_attention_payloads WHERE body LIKE '%Option A%'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(copies, 1);
    });
}
#[test]
fn disclosure_revoke_and_reenable_never_revives_old_reply_or_cached_send() {
    isolated(|db, root| {
        configure(&db, super::super::policy::AssistantNoticeRoute::Im);
        let lease = connected(&db, now());
        let source = source_finding(db.clone(), root);
        consent(&db, &source, true, &lease, now());
        let notice = claim_notice(&db, "im", now() + 61).unwrap();
        db.finish_assistant_attention_im(&notice.id, Some(100), now() + 61)
            .unwrap();
        let event = TelegramInput {
            update_id: 3,
            sent_at: Some(now()),
            user_id: 42,
            chat_id: 42,
            kind: TelegramInputKind::Reply {
                message_id: 101,
                reply_to_message_id: 100,
                text: "Prepare a third option".into(),
            },
        };
        assert_eq!(
            db.receive_assistant_im_update(&lease, event, now())
                .unwrap(),
            IngressOutcome::Queued
        );
        let conn = db.read_conn().unwrap();
        let query: String = conn
            .query_row(
                "SELECT id FROM assistant_research_queries WHERE im_reply_id IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(replies::query_scope_current(&conn, &query, now()).unwrap());
        let body: String = conn
            .query_row(
                "SELECT prior_finding FROM assistant_research_queries WHERE id=?1",
                [&query],
                |row| row.get(0),
            )
            .unwrap();
        assert!(body.contains("Option A"));
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM assistant_im_commands", [], |row| row
                .get::<_, i64>(
                0
            ))
            .unwrap(),
            0
        );
        drop(conn);
        consent(&db, &source, false, &lease, now());
        consent(&db, &source, true, &lease, now());
        assert!(!replies::query_scope_current(&db.read_conn().unwrap(), &query, now()).unwrap());
        assert_eq!(
            db.read_conn()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM assistant_attention_payloads",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        assert!(
            claim_notice(&db, "im", now() + 62).is_none(),
            "no second disposition after re-enable"
        );
    });
}
#[test]
fn final_send_rechecks_source_disclosure_stop_policy_and_full_input_scope() {
    for boundary in ["disclosure", "source", "stop", "policy"] {
        isolated(|db, root| {
            configure(&db, super::super::policy::AssistantNoticeRoute::Im);
            let lease = connected(&db, now());
            let source = source_finding(db.clone(), root);
            consent(&db, &source, true, &lease, now());
            let notice = claim_notice(&db, "im", now() + 61).unwrap();
            assert!(db
                .assistant_attention_im_send_current(&notice.id, now() + 61)
                .unwrap());
            match boundary {
                "disclosure" => consent(&db, &source, false, &lease, now()),
                "source" => db.revoke_assistant_source(&source.id, now()).unwrap(),
                "stop" => {
                    let home = db.ensure_personal_assistant_home().unwrap();
                    db.prepare_session_autonomy_pause(&home.id).unwrap();
                }
                _ => {
                    let status = db.assistant_policy_status().unwrap();
                    db.request_assistant_policy(status.requested_revision, Default::default())
                        .unwrap();
                }
            }
            assert!(
                !db.assistant_attention_im_send_current(&notice.id, now() + 61)
                    .unwrap(),
                "{boundary}"
            );
            db.cancel_unsubmitted_assistant_attention_im(&notice.id, now() + 61)
                .unwrap();
            assert_eq!(
                db.read_conn()
                    .unwrap()
                    .query_row(
                        "SELECT COUNT(*) FROM assistant_im_notification_attempts",
                        [],
                        |row| row.get::<_, i64>(0)
                    )
                    .unwrap(),
                1
            );
        });
    }
}
#[test]
fn stale_pairing_cannot_enable_source_disclosure_and_unknown_reply_cannot_enter_ordinary_history() {
    isolated(|db, root| {
        configure(&db, super::super::policy::AssistantNoticeRoute::Im);
        let lease = connected(&db, now());
        let source = source_finding(db.clone(), root);
        assert!(db
            .set_assistant_source_im_disclosure(
                &source.id,
                source.revision,
                true,
                0,
                "old-connection",
                lease.generation,
                now()
            )
            .is_err());
        let event = TelegramInput {
            update_id: 3,
            sent_at: Some(now()),
            user_id: 42,
            chat_id: 42,
            kind: TelegramInputKind::Reply {
                message_id: 101,
                reply_to_message_id: 999,
                text: "PRIVATE_FOLLOWUP".into(),
            },
        };
        assert_eq!(
            db.receive_assistant_im_update(&lease, event, now())
                .unwrap(),
            IngressOutcome::Ignored
        );
        assert_eq!(
            db.read_conn()
                .unwrap()
                .query_row("SELECT COUNT(*) FROM assistant_im_commands", [], |row| row
                    .get::<_, i64>(
                    0
                ))
                .unwrap(),
            0
        );
    });
}
#[test]
fn task_coalescing_presence_viewed_suppression_and_two_clients_share_one_claim() {
    isolated(|db, _| {
        configure(&db, super::super::policy::AssistantNoticeRoute::Desktop);
        seed_item(&db);
        verified(&db);
        assert!(claim_notice(&db, "desktop", now()).is_none());
        let client = uuid::Uuid::new_v4().to_string();
        db.update_assistant_presence(&client, true, now() + 61)
            .unwrap();
        assert!(claim_notice(&db, "desktop", now() + 62).is_none());
        db.update_assistant_presence(&client, false, now() + 62)
            .unwrap();
        let notice = claim_notice(&db, "desktop", now() + 62).unwrap();
        assert!(notice.body.contains("核实"));
        let other = SessionDB::open(&root_path(&db)).unwrap();
        assert!(claim_notice(&other, "desktop", now() + 63).is_none());
        let count: i64 = db
            .read_conn()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM assistant_im_notification_attempts",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    });
}
fn root_path(_db: &SessionDB) -> std::path::PathBuf {
    crate::paths::root_dir().unwrap().join("sessions.db")
}
#[test]
fn an_opened_update_or_answered_question_is_not_notified() {
    for question in [false, true] {
        isolated(|db, _| {
            configure(&db, super::super::policy::AssistantNoticeRoute::Desktop);
            seed_item(&db);
            if question {
                let group = db
                    .create_assistant_question("worker-stream", "Which option?", vec![])
                    .unwrap();
                let target = group.owner_response.unwrap().assistant_item.unwrap();
                let answers:Vec<crate::ask_user::AskUserQuestionAnswer>=serde_json::from_value(serde_json::json!([{"questionId":"decision","selected":[],"customInput":"A","files":[]}])).unwrap();
                db.answer_assistant_question(&group.request_id, &target, &answers)
                    .unwrap();
            } else {
                verified(&db);
                let update = db.list_assistant_updates().unwrap().pop().unwrap();
                db.view_assistant_update(&update.id).unwrap();
            }
            assert!(claim_notice(&db, "desktop", now() + 61).is_none());
        });
    }
}
#[test]
fn home_background_guard_and_exact_ordinary_execution_do_not_mix() {
    isolated(|db, _| {
        configure(&db, super::super::policy::AssistantNoticeRoute::Desktop);
        seed_item(&db);
        // The target has A's persistent privacy marker, but a fresh ordinary
        // owner's turn is not assistant-owned execution.
        assert!(db.is_personal_assistant_private_session("target").unwrap());
        verified(&db);
        db.create_chat_turn_with_id("ordinary-turn", "target", "desktop", None, None)
            .unwrap();
        assert_eq!(
            db.assistant_notification_execution_ownership("ordinary-turn")
                .unwrap(),
            NotificationOwnership::Ordinary
        );
        assert_eq!(
            db.assistant_notification_execution_ownership("worker-stream")
                .unwrap(),
            NotificationOwnership::Assistant
        );
        assert_eq!(
            db.assistant_notification_execution_ownership("missing")
                .unwrap(),
            NotificationOwnership::Unknown
        );
        assert!(signals::private_source_with_conn(
            &db.read_conn().unwrap(),
            &db.ensure_personal_assistant_home().unwrap().id
        )
        .unwrap());
        assert!(!signals::private_source_with_conn(&db.read_conn().unwrap(), "target").unwrap());
    });
}

#[test]
fn a_late_mobile_answer_is_consumed_and_does_not_poison_the_next_update() {
    isolated(|db, _| {
        configure(&db, super::super::policy::AssistantNoticeRoute::Im);
        let lease = connected(&db, now());
        seed_item(&db);
        db.set_assistant_im_grant(
            SessionGrant {
                session_id: "target".into(),
                revision: 0,
                query_status: true,
                delegate: true,
                stop: true,
                completion_notice: true,
                expires_at: now() + 3600,
            },
            now(),
        )
        .unwrap();
        let question = db
            .create_assistant_question("worker-stream", "Choose one", vec![])
            .unwrap();
        let notice = claim_notice(&db, "im", now() + 1).unwrap();
        db.finish_assistant_attention_im(&notice.id, Some(100), now() + 1)
            .unwrap();
        let target = question.owner_response.unwrap().assistant_item.unwrap();
        let answers:Vec<crate::ask_user::AskUserQuestionAnswer>=serde_json::from_value(serde_json::json!([{"questionId":"decision","selected":[],"customInput":"Desktop answer","files":[]}])).unwrap();
        db.answer_assistant_question(&question.request_id, &target, &answers)
            .unwrap();
        let event = |id, kind| TelegramInput {
            update_id: id,
            sent_at: Some(now()),
            user_id: 42,
            chat_id: 42,
            kind,
        };
        assert_eq!(
            db.receive_assistant_im_update(
                &lease,
                event(
                    3,
                    TelegramInputKind::Reply {
                        message_id: 101,
                        reply_to_message_id: 100,
                        text: "Late mobile answer".into()
                    }
                ),
                now()
            )
            .unwrap(),
            IngressOutcome::Ignored
        );
        assert_eq!(
            db.receive_assistant_im_update(
                &lease,
                event(4, TelegramInputKind::Message("Fresh request".into())),
                now()
            )
            .unwrap(),
            IngressOutcome::Queued
        );
        assert_eq!(
            db.assistant_im_poll_lease(now()).unwrap().unwrap().cursor,
            5
        );
    });
}
#[test]
fn blank_oversize_or_over_capacity_source_replies_are_consumed_without_model_work() {
    for case in ["blank", "oversize", "full"] {
        isolated(|db, root| {
            configure(&db, super::super::policy::AssistantNoticeRoute::Im);
            let lease = connected(&db, now());
            let source = source_finding(db.clone(), root);
            consent(&db, &source, true, &lease, now());
            let notice = claim_notice(&db, "im", now() + 61).unwrap();
            db.finish_assistant_attention_im(&notice.id, Some(100), now() + 61)
                .unwrap();
            if case == "full" {
                for _ in 0..8 {
                    db.request_assistant_source_review(
                        &source.id,
                        &uuid::Uuid::new_v4().to_string(),
                        now(),
                    )
                    .unwrap();
                }
            }
            let text = match case {
                "blank" => "   ".into(),
                "oversize" => "x".repeat(8_001),
                _ => "Another option".into(),
            };
            let event = TelegramInput {
                update_id: 3,
                sent_at: Some(now()),
                user_id: 42,
                chat_id: 42,
                kind: TelegramInputKind::Reply {
                    message_id: 101,
                    reply_to_message_id: 100,
                    text,
                },
            };
            assert_eq!(
                db.receive_assistant_im_update(&lease, event, now())
                    .unwrap(),
                IngressOutcome::Ignored,
                "{case}"
            );
            assert_eq!(
                db.assistant_im_poll_lease(now()).unwrap().unwrap().cursor,
                4
            );
        });
    }
}

fn two_source_notice(
    db: &Arc<SessionDB>,
    root: &std::path::Path,
    lease: &PollLease,
) -> (AssistantSource, claims::Claimed) {
    let first = source_finding(db.clone(), root);
    consent(db, &first, true, lease, now());
    db.request_assistant_source_review(&first.id, &uuid::Uuid::new_v4().to_string(), now())
        .unwrap();
    let pending = claim(db);
    let execution = admit(db, &pending);
    let mut alternate = finding(&first);
    alternate.topic_key = "separate-topic".into();
    alternate.fact = "Another independent observation".into();
    db.report_assistant_research(&execution, vec![alternate])
        .unwrap();
    db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE chat_stream_runs SET status='committed' WHERE run_id=?1",
            [&execution],
        )
        .unwrap();
    db.settle_assistant_research(now()).unwrap();
    let notice = claim_notice(db, "im", now() + 61).unwrap();
    assert!(notice.body.contains("2."));
    (first, notice)
}

#[test]
fn personal_assistant_im_qq_clarification_and_answer_reference_separate_inbound_messages() {
    use crate::personal_assistant_im::{DirectInput, ImPlatform};
    isolated(|db, root| {
        configure(&db, super::super::policy::AssistantNoticeRoute::Im);
        let lease = connected_direct(&db, ImPlatform::Qqbot, "123456", now());
        let (source, notice) = two_source_notice(&db, root, &lease);
        let reply_id = |notice: &claims::Claimed| {
            db.assistant_qq_reply_id(
                &lease,
                DirectMessageSource::Attention(notice.id.clone()),
                now(),
            )
            .unwrap()
        };
        let finish = |notice: &claims::Claimed, native: &str| {
            let handle = db
                .record_assistant_direct_receipt(&lease, native, now())
                .unwrap();
            db.finish_assistant_attention_im(&notice.id, Some(handle), now())
                .unwrap();
        };
        let reply = |message: &str, parent: &str, text: &str| {
            let update = DirectInput {
                peer: lease.peer.clone().unwrap(),
                message_id: message.into(),
                parent_id: Some(parent.into()),
                sent_at: now(),
                text: text.into(),
            };
            assert_eq!(
                db.receive_assistant_direct_update(&lease, update, now())
                    .unwrap(),
                IngressOutcome::Queued
            );
        };
        // The original proactive batch cannot borrow the activation or any
        // other recent C2C message. A clarification is a direct response.
        assert!(reply_id(&notice).is_none());
        finish(&notice, "summary");
        reply("ask", "summary", "Tell me more");
        let clarification = claim_notice(&db, "im", now()).unwrap();
        assert!(clarification.body.contains("编号"));
        assert_eq!(reply_id(&clarification).as_deref(), Some("ask"));
        finish(&clarification, "number-prompt");
        assert!(reply_id(&clarification).is_none());

        reply("selected", "number-prompt", "2: Prepare another option");
        let pending = claim(&db);
        let execution = admit(&db, &pending);
        let mut answer = finding(&source);
        answer.topic_key = "follow-up-option".into();
        db.report_assistant_research(&execution, vec![answer])
            .unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE chat_stream_runs SET status='committed' WHERE run_id=?1",
                [&execution],
            )
            .unwrap();
        db.settle_assistant_research(now()).unwrap();
        let result = claim_notice(&db, "im", now()).unwrap();
        assert_eq!(reply_id(&result).as_deref(), Some("selected"));
        assert!(db
            .assistant_qq_reply_id(
                &lease,
                DirectMessageSource::Attention(result.id.clone()),
                now() + 3600
            )
            .unwrap()
            .is_none());
        finish(&result, "answer");
        assert_eq!(
            db.read_conn()
                .unwrap()
                .query_row(
                    "SELECT count(*) FROM assistant_im_notification_attempts",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
    });
}

#[test]
fn multiple_sent_items_require_an_explicit_index_and_research_uses_only_that_snapshot() {
    isolated(|db, root| {
        configure(&db, super::super::policy::AssistantNoticeRoute::Im);
        let lease = connected(&db, now());
        let (_, notice) = two_source_notice(&db, root, &lease);
        db.finish_assistant_attention_im(&notice.id, Some(100), now() + 61)
            .unwrap();
        let event = |id, text: &str| TelegramInput {
            update_id: id,
            sent_at: Some(now()),
            user_id: 42,
            chat_id: 42,
            kind: TelegramInputKind::Reply {
                message_id: 100 + id,
                reply_to_message_id: 100,
                text: text.into(),
            },
        };
        db.receive_assistant_im_update(&lease, event(3, "Tell me more"), now())
            .unwrap();
        assert_eq!(
            db.read_conn()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM assistant_research_queries WHERE im_reply_id IS NOT NULL",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        let status = db.assistant_policy_status().unwrap();
        let mut settings = status.settings;
        settings.timezone = Some("Asia/Shanghai".into());
        db.request_assistant_policy(status.requested_revision, settings)
            .unwrap();
        db.reconcile_assistant_attention(now()).unwrap();
        assert_eq!(
            db.read_conn()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM assistant_attention_candidates WHERE kind='reply_status'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            1,
            "temporary policy publication must retain the requested clarification"
        );
        db.conn.lock().unwrap().execute("UPDATE assistant_policy_gate SET applied_revision=requested_revision,applied_json=requested_json",[]).unwrap();
        let clarification = claim_notice(&db, "im", now()).unwrap();
        db.finish_assistant_attention_im(&clarification.id, Some(200), now())
            .unwrap();
        let response = TelegramInput {
            update_id: 4,
            sent_at: Some(now()),
            user_id: 42,
            chat_id: 42,
            kind: TelegramInputKind::Reply {
                message_id: 201,
                reply_to_message_id: 200,
                text: "2: Prepare another option".into(),
            },
        };
        db.receive_assistant_im_update(&lease, response, now())
            .unwrap();
        let conn = db.read_conn().unwrap();
        let prior:String=conn.query_row("SELECT prior_finding FROM assistant_research_queries WHERE im_reply_id IS NOT NULL",[],|row|row.get(0)).unwrap();
        let sent: String = conn
            .query_row(
                "SELECT body FROM assistant_attention_payloads WHERE delivery_id=?1 AND ordinal=2",
                [notice.id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(prior, sent);
    });
}
#[test]
fn full_input_disclosure_and_time_sensitive_deadlines_gate_interruption() {
    isolated(|db, root| {
        configure(&db, super::super::policy::AssistantNoticeRoute::Im);
        let lease = connected(&db, now());
        let first = share(db.clone(), root, "one.md");
        let second = share(db.clone(), root, "two.md");
        // Discovery consumes both inputs even when the reported citation only
        // mentions the first one. Both inputs need separate IM consent.
        std::fs::write(root.join("one.md"), "Planning 09:00\nReview 09:00\n").unwrap();
        runtime()
            .block_on(refresh_owner_sources(db.clone()))
            .unwrap();
        let first = db
            .list_assistant_sources()
            .unwrap()
            .into_iter()
            .find(|source| source.id == first.id)
            .unwrap();
        let pending = claim(&db);
        let execution = admit(&db, &pending);
        publish(&db, &execution, &first);
        consent(&db, &first, true, &lease, now());
        assert!(claim_notice(&db, "im", now() + 61).is_none());
        consent(&db, &second, true, &lease, now());
        assert!(claim_notice(&db, "im", now() + 61).is_some());
    });
    isolated(|db, root| {
        configure(&db, super::super::policy::AssistantNoticeRoute::Desktop);
        let source = share(db.clone(), root, "agenda.md");
        db.request_assistant_source_review(&source.id, &uuid::Uuid::new_v4().to_string(), now())
            .unwrap();
        let pending = claim(&db);
        let execution = admit(&db, &pending);
        let mut expired = finding(&source);
        expired.attention_until =
            Some((chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339());
        db.report_assistant_research(&execution, vec![expired])
            .unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE chat_stream_runs SET status='committed' WHERE run_id=?1",
                [&execution],
            )
            .unwrap();
        db.settle_assistant_research(now()).unwrap();
        assert!(claim_notice(&db, "desktop", now() + 61).is_none());
    });
}
#[test]
fn home_cannot_start_background_work_even_through_legacy_or_bypass_paths() {
    isolated(|db, root| {
        let home = seed_source(&db);
        let output = root.join("should-not-exist");
        for args in [
            serde_json::json!({"command":"unused","run_in_background":true}),
            serde_json::json!({"command":"unused","background":true}),
            serde_json::json!({"command":"unused","yield_ms":1}),
        ] {
            let ctx = crate::tool_defs::ToolExecContext {
                session_id: Some(home.id.clone()),
                turn_id: Some("owner-turn".into()),
                session_db: Some(crate::tools::SessionDbHandle(db.clone())),
                bypass_async_dispatch: true,
                ..Default::default()
            };
            let result =
                runtime().block_on(crate::tools::execute_tool_with_context("exec", &args, &ctx));
            assert!(result.unwrap_err().to_string().contains("Hope background"));
            assert!(!output.exists());
        }
    });
}
#[test]
fn followup_requests_keep_permanent_ownership_after_content_is_removed() {
    isolated(|db, _| {
        seed_item(&db);
        db.report_assistant_item(
            "target",
            "worker-stream",
            "continue",
            "Partial checked",
            Some("Check the remainder"),
        )
        .unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE chat_stream_runs SET status='committed' WHERE run_id='worker-stream'",
                [],
            )
            .unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE chat_turns SET status='completed' WHERE id='worker-turn'",
                [],
            )
            .unwrap();
        db.reconcile_personal_assistant_requests().unwrap();
        db.settle_assistant_execution("worker-stream").unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute("UPDATE assistant_followups SET due_at=0", [])
            .unwrap();
        db.queue_assistant_followups().unwrap();
        let conn = db.read_conn().unwrap();
        let request: String = conn
            .query_row(
                "SELECT request_id FROM assistant_followups WHERE request_id IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(conn.query_row("SELECT EXISTS(SELECT 1 FROM assistant_attention_owned_requests WHERE request_id=?1)",[&request],|row|row.get::<_,bool>(0)).unwrap());
        drop(conn);
        db.delete_session("target").unwrap();
        assert!(db.read_conn().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM assistant_attention_owned_requests WHERE request_id=?1)",[request],|row|row.get::<_,bool>(0)).unwrap());
    });
}

#[test]
fn more_than_two_hundred_stale_candidates_do_not_hide_a_new_pending_question() {
    isolated(|db, _| {
        configure(&db, super::super::policy::AssistantNoticeRoute::Desktop);
        seed_item(&db);
        db.create_assistant_question("worker-stream", "A fresh decision", vec![])
            .unwrap();
        {
            let conn = db.conn.lock().unwrap();
            let home = db
                .read_conn()
                .unwrap()
                .query_row(
                    "SELECT id FROM sessions WHERE kind='personal_assistant'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .unwrap();
            for index in 0..201 {
                conn.execute("INSERT INTO assistant_attention_candidates(logical_key,kind,subject_id,subject_revision,home_session_id,global_stop_epoch,home_stop_epoch,created_at,ready_at,expires_at) VALUES(?1,'question','removed-update',1,?2,0,0,?3,?3,?4)",params![format!("stale:{index:03}"),home,now()-10,now()+3600]).unwrap();
            }
        }
        let notice = claim_notice(&db, "desktop", now() + 1)
            .expect("invalid old candidates cannot starve the fresh question");
        assert!(notice.body.contains("等你回答"));
    });
}

#[test]
fn upgrade_seeds_a_stable_boundary_without_requiring_another_policy_save() {
    isolated(|db, _| {
        configure(&db, super::super::policy::AssistantNoticeRoute::Desktop);
        db.conn
            .lock()
            .unwrap()
            .execute("DELETE FROM assistant_attention_boundary", [])
            .unwrap();
        super::migrate(&db.conn.lock().unwrap()).unwrap();
        let initial: i64 = db
            .read_conn()
            .unwrap()
            .query_row(
                "SELECT eligible_after FROM assistant_attention_boundary WHERE singleton=1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(initial > 0 && initial <= now());
        seed_item(&db);
        verified(&db);
        // The first eligible event is strictly after the upgrade's sealed second.
        let created = chrono::DateTime::from_timestamp(initial + 1, 100_000_000)
            .unwrap()
            .to_rfc3339();
        db.conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE assistant_updates SET created_at=?1 WHERE kind='result'",
                [created],
            )
            .unwrap();
        assert!(
            claim_notice(&db, "desktop", initial + 61).is_some(),
            "an existing applied policy works without another save after upgrade"
        );
        db.conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE assistant_attention_boundary SET eligible_after=123",
                [],
            )
            .unwrap();
        super::migrate(&db.conn.lock().unwrap()).unwrap();
        assert_eq!(
            db.read_conn()
                .unwrap()
                .query_row(
                    "SELECT eligible_after FROM assistant_attention_boundary WHERE singleton=1",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            123
        );
    });
}

#[test]
fn resuming_im_notices_discards_old_proactive_results_without_affecting_desktop_or_direct_replies()
{
    isolated(|db, root| {
        configure(&db, super::super::policy::AssistantNoticeRoute::Im);
        let lease = connected(&db, now());
        let source = source_finding(db.clone(), root);
        consent(&db, &source, true, &lease, now());
        db.set_assistant_im_notifications_paused(true).unwrap();
        db.set_assistant_im_notifications_paused(false).unwrap();
        // A controlled clock advances the same transactional resume boundary.
        let resume_at = now() + 10;
        note_im_notice_resume(&db.conn.lock().unwrap(), resume_at).unwrap();
        assert!(
            claim_notice(&db, "im", now() + 61).is_none(),
            "paused-period results are not replayed"
        );
        db.set_assistant_im_notifications_paused(false).unwrap();
        assert_eq!(
            db.read_conn()
                .unwrap()
                .query_row(
                    "SELECT im_eligible_after FROM assistant_attention_boundary",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            resume_at
        );
    });
    isolated(|db, _| {
        configure(&db, super::super::policy::AssistantNoticeRoute::Desktop);
        connected(&db, now());
        seed_item(&db);
        verified(&db);
        note_im_notice_resume(&db.conn.lock().unwrap(), now() + 10).unwrap();
        assert!(claim_notice(&db, "desktop", now() + 61).is_some());
    });
    isolated(|db, root| {
        configure(&db, super::super::policy::AssistantNoticeRoute::Im);
        let lease = connected(&db, now());
        let source = source_finding(db.clone(), root);
        consent(&db, &source, true, &lease, now());
        let notice = claim_notice(&db, "im", now() + 61).unwrap();
        db.finish_assistant_attention_im(&notice.id, Some(100), now() + 61)
            .unwrap();
        db.set_assistant_im_notifications_paused(true).unwrap();
        let event = TelegramInput {
            update_id: 3,
            sent_at: Some(now()),
            user_id: 42,
            chat_id: 42,
            kind: TelegramInputKind::Reply {
                message_id: 101,
                reply_to_message_id: 100,
                text: "Prepare another option".into(),
            },
        };
        assert_eq!(
            db.receive_assistant_im_update(&lease, event, now())
                .unwrap(),
            IngressOutcome::Queued
        );
        assert!(
            db.claim_assistant_research(now()).unwrap().is_some(),
            "a direct source question keeps its authority while proactive notices are muted"
        );
    });
}

#[test]
fn each_notification_boundary_seals_the_same_second_and_accepts_the_next() {
    for boundary in [
        "eligible_after",
        "desktop_eligible_after",
        "im_eligible_after",
    ] {
        for offset in [0, 1] {
            isolated(|db, root| {
                let route = if boundary == "eligible_after" {
                    "desktop"
                } else {
                    "im"
                };
                configure(
                    &db,
                    if route == "desktop" {
                        super::super::policy::AssistantNoticeRoute::Desktop
                    } else {
                        super::super::policy::AssistantNoticeRoute::Im
                    },
                );
                let lease = (route == "im").then(|| connected(&db, now()));
                if boundary == "im_eligible_after" {
                    let source = source_finding(db.clone(), root);
                    consent(&db, &source, true, lease.as_ref().unwrap(), now());
                } else {
                    seed_item(&db);
                    verified(&db);
                    if route == "im" {
                        db.set_assistant_im_grant(
                            SessionGrant {
                                session_id: "target".into(),
                                revision: 0,
                                query_status: true,
                                delegate: true,
                                stop: true,
                                completion_notice: true,
                                expires_at: now() + 3600,
                            },
                            now(),
                        )
                        .unwrap();
                    }
                }
                let boundary_at = now();
                let created = chrono::DateTime::from_timestamp(boundary_at + offset, 100_000_000)
                    .unwrap()
                    .to_rfc3339();
                {
                    let conn = db.conn.lock().unwrap();
                    conn.execute("UPDATE assistant_attention_boundary SET eligible_after=0,desktop_eligible_after=0,im_eligible_after=0",[]).unwrap();
                    conn.execute(
                        &format!("UPDATE assistant_attention_boundary SET {boundary}=?1"),
                        [boundary_at],
                    )
                    .unwrap();
                    if boundary == "im_eligible_after" {
                        conn.execute("UPDATE assistant_findings SET updated_at=?1", [&created])
                            .unwrap();
                    } else {
                        conn.execute(
                            "UPDATE assistant_updates SET created_at=?1 WHERE kind='result'",
                            [&created],
                        )
                        .unwrap();
                    }
                }
                assert_eq!(
                    claim_notice(&db, route, boundary_at + 61).is_some(),
                    offset == 1,
                    "{boundary}: same-second events stay local; the next second is eligible"
                );
            });
        }
    }
}

fn direct_home_context_fixture(db: &Arc<SessionDB>) -> crate::tool_defs::ToolExecContext {
    crate::test_support::home_tool_context(db)
}

fn home_gate_fixture(
    db: &Arc<SessionDB>,
    ctx: &crate::tool_defs::ToolExecContext,
    question: bool,
    deadline: i64,
) -> (
    String,
    Option<crate::ask_user::ToolQuestionPersistenceGuard>,
) {
    let id = uuid::Uuid::new_v4().to_string();
    let persistence = if question {
        let group:crate::ask_user::AskUserQuestionGroup=serde_json::from_value(serde_json::json!({
            "requestId":id,"sessionId":ctx.session_id,"source":"personal_assistant",
            "questions":[{"questionId":"decision","text":"PRIVATE_HOME_QUESTION_SENTINEL","options":[]}]
        })).unwrap();
        let guard = crate::ask_user::ToolQuestionPersistenceGuard::new(
            id.clone(),
            group.session_id.clone(),
            Some(db.clone()),
        );
        runtime().block_on(guard.persist(&group)).unwrap();
        assert!(runtime()
            .block_on(signals::register_question_handoff(
                ctx,
                &id,
                Some(deadline),
                guard.target()
            ))
            .unwrap());
        Some(guard)
    } else {
        runtime()
            .block_on(signals::register_handoff(ctx, &id, Some(deadline)))
            .unwrap();
        None
    };
    (id, persistence)
}
#[test]
fn direct_home_approval_and_question_have_body_free_desktop_notices_without_items() {
    for question in [false, true] {
        isolated(|db, _| {
            configure(&db, super::super::policy::AssistantNoticeRoute::Desktop);
            let ctx = direct_home_context_fixture(&db);
            let (id, _persistence) = home_gate_fixture(&db, &ctx, question, now() + 3600);
            assert!(db.list_assistant_items().unwrap().is_empty());
            let notice = claim_notice(&db, "desktop", now() + 1)
                .expect("direct Home interaction is represented without a delegated item");
            assert!(
                notice.body.contains("Hope")
                    && !notice.body.contains("PRIVATE_HOME_QUESTION_SENTINEL")
            );
            assert!(claim_notice(&db, "desktop", now() + 2).is_none());
            signals::close_handoff_later(&id);
            runtime().block_on(signals::close_handoff(&id));
        });
    }
}
#[test]
fn direct_home_handoffs_never_borrow_an_im_target_grant_or_ignore_selected_route() {
    for route in [
        super::super::policy::AssistantNoticeRoute::None,
        super::super::policy::AssistantNoticeRoute::Im,
    ] {
        for question in [false, true] {
            isolated(|db, _| {
                configure(&db, route);
                connected(&db, now());
                let ctx = direct_home_context_fixture(&db);
                let (id, _persistence) = home_gate_fixture(&db, &ctx, question, now() + 3600);
                assert!(claim_notice(&db, "desktop", now() + 1).is_none());
                assert!(claim_notice(&db, "im", now() + 1).is_none());
                assert_eq!(
                    db.read_conn()
                        .unwrap()
                        .query_row(
                            "SELECT COUNT(*) FROM assistant_im_notification_attempts",
                            [],
                            |row| row.get::<_, i64>(0)
                        )
                        .unwrap(),
                    0
                );
                signals::close_handoff_later(&id);
                runtime().block_on(signals::close_handoff(&id));
            });
        }
    }
}
#[test]
fn direct_home_handoffs_reject_closed_expired_restarted_stopped_or_noninteractive_sources() {
    for terminal in [
        "closed",
        "expired",
        "restart",
        "stop",
        "stream_end",
        "source",
        "delete",
        "question_answered",
    ] {
        isolated(|db, _| {
            configure(&db, super::super::policy::AssistantNoticeRoute::Desktop);
            let ctx = direct_home_context_fixture(&db);
            let deadline = now() + 30;
            let (id, _persistence) = home_gate_fixture(&db, &ctx, true, deadline);
            db.reconcile_assistant_attention(now()).unwrap();
            assert!(
                !claims::preflight_keys(&db.read_conn().unwrap(), "desktop", now())
                    .unwrap()
                    .is_empty()
            );
            let mut claim_at = now() + 1;
            match terminal {
                "closed" => {
                    let held = db.conn.lock().unwrap();
                    signals::close_handoff_later(&id);
                    drop(held);
                }
                "expired" => claim_at = deadline + 1,
                "restart" => {
                    db.conn.lock().unwrap().execute("UPDATE assistant_attention_home_handoffs SET instance_id='previous-process'",[]).unwrap();
                }
                "stop" => {
                    db.conn.lock().unwrap().execute("UPDATE runtime_control_epochs SET epoch=epoch+1 WHERE key='global_stop'",[]).unwrap();
                }
                "stream_end" => {
                    db.conn.lock().unwrap().execute("UPDATE chat_stream_runs SET status='committed' WHERE run_id='home-stream'",[]).unwrap();
                }
                "source" => {
                    db.conn
                        .lock()
                        .unwrap()
                        .execute(
                            "UPDATE chat_turns SET source='cron' WHERE id='owner-turn'",
                            [],
                        )
                        .unwrap();
                }
                "delete" => db.delete_session(ctx.session_id.as_ref().unwrap()).unwrap(),
                "question_answered" => {
                    db.conn
                        .lock()
                        .unwrap()
                        .execute(
                            "UPDATE ask_user_questions SET status='answered' WHERE request_id=?1",
                            [&id],
                        )
                        .unwrap();
                }
                _ => unreachable!(),
            }
            assert!(
                claim_notice(&db, "desktop", claim_at).is_none(),
                "{terminal} cannot leave a late Home reminder"
            );
            signals::close_handoff_later(&id);
            runtime().block_on(signals::close_handoff(&id));
        });
    }
}
#[test]
fn a_direct_home_answer_closes_live_notice_before_database_cleanup() {
    isolated(|db, _| {
        configure(&db, super::super::policy::AssistantNoticeRoute::Desktop);
        let ctx = direct_home_context_fixture(&db);
        let (id, persistence) = home_gate_fixture(&db, &ctx, true, now() + 3600);
        runtime().block_on(async {
            let persistence = persistence.unwrap();
            let (sender, receiver) = tokio::sync::oneshot::channel();
            crate::ask_user::register_tool_ask_user_question(
                id.clone(),
                ctx.session_id.clone().unwrap(),
                sender,
                persistence.target(),
            )
            .await;
            let held = db.conn.lock().unwrap();
            let request = id.clone();
            let response = tokio::spawn(async move {
                crate::ask_user::submit_ask_user_question_response(&request, vec![]).await
            });
            assert!(matches!(
                tokio::time::timeout(std::time::Duration::from_secs(3), receiver)
                    .await
                    .expect("the decision arrives before persistence cleanup can acquire the DB"),
                Ok(crate::ask_user::QuestionReply::Answered(answers)) if answers.is_empty()
            ));
            assert!(!signals::handoff_pending(&id));
            drop(held);
            response.await.unwrap().unwrap();
            assert!(db
                .read_conn()
                .unwrap()
                .query_row(
                    "SELECT status='answered' FROM ask_user_questions WHERE request_id=?1",
                    [&id],
                    |row| row.get::<_, bool>(0)
                )
                .unwrap());
        });
        assert!(claim_notice(&db, "desktop", now() + 1).is_none());
    });
}

#[test]
fn an_old_home_context_cannot_register_after_stop_or_without_admission_generations() {
    for kind in [
        "global_stop",
        "home_resume",
        "missing_global",
        "missing_home",
    ] {
        isolated(|db, _| {
            configure(&db, super::super::policy::AssistantNoticeRoute::Desktop);
            let mut ctx = direct_home_context_fixture(&db);
            match kind {
                "global_stop" => {
                    db.conn.lock().unwrap().execute("UPDATE runtime_control_epochs SET epoch=epoch+1 WHERE key='global_stop'",[]).unwrap();
                }
                "home_resume" => {
                    db.conn.lock().unwrap().execute("INSERT INTO session_autonomy_pauses(id,session_id,created_at,resumed_at) VALUES('new-stop',?1,'now','now')",[ctx.session_id.as_ref().unwrap()]).unwrap();
                }
                "missing_global" => ctx.turn_admitted_global_stop_epoch = None,
                "missing_home" => ctx.turn_admitted_stop_epoch = None,
                _ => unreachable!(),
            }
            let id = uuid::Uuid::new_v4().to_string();
            assert!(
                !db.register_assistant_approval_handoff(
                    &id,
                    "home-stream",
                    Some(now() + 3600),
                    now(),
                    ctx.turn_admitted_global_stop_epoch
                        .zip(ctx.turn_admitted_stop_epoch)
                )
                .unwrap(),
                "{kind}: never rebind an old execution to a fresh Stop generation"
            );
            assert_eq!(
                db.stream_run_status("home-stream").unwrap().as_deref(),
                Some("running")
            );
            assert!(claim_notice(&db, "desktop", now() + 1).is_none());
        });
    }
}

#[test]
fn a_question_resolved_before_registration_returns_cannot_reactivate_or_emit() {
    for answered in [false, true] {
        isolated(|db, _| {
            configure(&db, super::super::policy::AssistantNoticeRoute::Desktop);
            let ctx = direct_home_context_fixture(&db);
            let id = uuid::Uuid::new_v4().to_string();
            let group: crate::ask_user::AskUserQuestionGroup = serde_json::from_value(serde_json::json!({
                "requestId":id,"sessionId":ctx.session_id,"source":"personal_assistant",
                "questions":[{"questionId":"decision","text":"Should Hope continue?","options":[]}]
            })).unwrap();
            runtime().block_on(async {
                let guard = crate::ask_user::ToolQuestionPersistenceGuard::new(
                    id.clone(), group.session_id.clone(), Some(db.clone()),
                );
                guard.persist(&group).await.unwrap();
                let (sender, receiver) = tokio::sync::oneshot::channel();
                crate::ask_user::register_tool_ask_user_question(
                    id.clone(), group.session_id.clone(), sender, guard.target(),
                ).await;
                // The DB part has committed, but the registration future has
                // not resumed to install its live marker yet.
                assert!(db.register_assistant_question_handoff(
                    &id, ctx.persistence_run_id.as_ref().unwrap(), Some(now()+3600), now(),
                    ctx.turn_admitted_global_stop_epoch.zip(ctx.turn_admitted_stop_epoch),
                ).unwrap());
                let held = db.conn.lock().unwrap();
                let request = id.clone();
                let terminal = tokio::spawn(async move {
                    if answered {
                        crate::ask_user::submit_ask_user_question_response(&request, vec![]).await.unwrap();
                    } else {
                        crate::ask_user::cancel_pending_ask_user_question(&request).await;
                    }
                });
                let received = tokio::time::timeout(std::time::Duration::from_secs(3), receiver)
                    .await.expect("the terminal decision must reach the receiver before DB cleanup");
                match received.unwrap() {
                    crate::ask_user::QuestionReply::Answered(answers) => assert!(answered && answers.is_empty()),
                    crate::ask_user::QuestionReply::Cancelled => assert!(!answered),
                }
                assert!(guard.is_closed());
                assert!(db.read_conn().unwrap().query_row(
                    "SELECT EXISTS(SELECT 1 FROM ask_user_questions WHERE request_id=?1 AND status='pending')",
                    [&id], |row| row.get::<_,bool>(0),
                ).unwrap(), "cleanup is still blocked, so only the live cancellation prevents a late claim");
                assert!(!signals::activate_live_handoff(&db, &id, Some(&guard.target())).unwrap());
                assert!(!signals::handoff_pending(&id));
                let mut emitted = false;
                assert!(!crate::ask_user::emit_live_tool_question(&id, &guard.target(), || emitted=true).await);
                assert!(!emitted, "a resolved question must not reappear in the UI");
                drop(held);
                terminal.await.unwrap();
                guard.finish().await.unwrap();
            });
            assert!(claim_notice(&db, "desktop", now() + 1).is_none());
        });
    }
}

fn seed_external_check(db: &SessionDB) -> AssistantItem {
    configure(db, super::super::policy::AssistantNoticeRoute::Desktop);
    seed_item(db);
    db.report_assistant_item_with_delay(
        "target",
        "worker-stream",
        "waiting",
        "Waiting for the review.",
        Some("Read the approval status."),
        Some(120),
    )
    .unwrap();
    finish_item_run(db, "worker-stream", "worker-turn");
    db.list_assistant_items().unwrap().pop().unwrap()
}

fn move_check(item: &AssistantItem, due_at: i64) -> AssistantCheckChange {
    AssistantCheckChange {
        item_revision: item.revision,
        check_version: item
            .next_check
            .as_ref()
            .unwrap()
            .check_version
            .clone()
            .unwrap(),
        when: AssistantCheckTime::At { due_at },
    }
}

fn share_check_source(db: &Arc<SessionDB>, root: &std::path::Path) -> AssistantSource {
    db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE sessions SET working_dir=?1 WHERE id='target'",
            [root.to_str().unwrap()],
        )
        .unwrap();
    std::fs::write(root.join("approval.md"), "Waiting for review").unwrap();
    let mut grant = input("approval.md");
    grant.session_id = "target".into();
    runtime()
        .block_on(create_source(db.clone(), grant))
        .unwrap()
}

fn edit_check_source(item: &AssistantItem, when: AssistantCheckTime) -> AssistantCheckChange {
    let mut change = move_check(item, item.next_check.as_ref().unwrap().due_at);
    change.when = when;
    change
}

fn link_check_source(db: &SessionDB, item: &AssistantItem, source: &AssistantSource) -> Result<()> {
    db.reschedule_assistant_check(
        &item.id,
        edit_check_source(
            item,
            AssistantCheckTime::OnSourceChange {
                source_id: source.id.clone(),
                source_revision: source.revision,
            },
        ),
    )
}

#[test]
fn check_source_baseline_survives_restart_and_enqueues_the_original_plan_once() {
    isolated(|db, root| {
        let item = seed_external_check(&db);
        let shared = share_check_source(&db, root);
        let unrelated = share(db.clone(), root, "unrelated.md");
        assert!(link_check_source(&db, &item, &unrelated).is_err());
        link_check_source(&db, &item, &shared).unwrap();
        assert!(link_check_source(&db, &item, &shared).is_err());
        runtime()
            .block_on(refresh_owner_sources(db.clone()))
            .unwrap();
        let initial = db.list_assistant_items().unwrap().pop().unwrap();
        let plan = initial.next_check.unwrap();
        assert_eq!(plan.linked_source_id.as_deref(), Some(shared.id.as_str()));
        assert_eq!(plan.source_options.len(), 1);
        assert_eq!(plan.due_at, item.next_check.unwrap().due_at);
        assert_eq!(db.queue_assistant_followups().unwrap(), 0);

        let path = root_path(&db);
        drop(db);
        std::fs::write(
            root.join("approval.md"),
            "Approval text must stay in its source.",
        )
        .unwrap();
        let reopened = Arc::new(SessionDB::open(&path).unwrap());
        assert_eq!(reopened.queue_assistant_followups().unwrap(), 0);
        runtime()
            .block_on(refresh_owner_sources(reopened.clone()))
            .unwrap();
        let policy = reopened.assistant_policy_status().unwrap();
        reopened
            .request_assistant_policy(policy.requested_revision, policy.settings)
            .unwrap();
        assert_eq!(reopened.queue_assistant_followups().unwrap(), 0);
        configure(
            &reopened,
            super::super::policy::AssistantNoticeRoute::Desktop,
        );
        let peer = SessionDB::open(&path).unwrap();
        let left = reopened.clone();
        let first = std::thread::spawn(move || left.queue_assistant_followups().unwrap());
        assert_eq!(
            peer.queue_assistant_followups().unwrap() + first.join().unwrap(),
            1
        );
        let (instruction, grants, links): (String, i64, i64) = reopened
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT r.instruction,(SELECT COUNT(*) FROM assistant_budget_grants),
                (SELECT COUNT(*) FROM assistant_check_sources)
             FROM assistant_followups f JOIN personal_assistant_requests r ON r.id=f.request_id
             WHERE f.state='queued'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert!(instruction.contains("Read the approval status."));
        assert!(!instruction.contains("Approval text must stay"));
        assert!(!instruction.contains("approval.md"));
        assert_eq!((grants, links), (0, 0));
        let restarted = SessionDB::open(&path).unwrap();
        let queued = restarted.list_assistant_items().unwrap().pop().unwrap();
        assert!(queued.next_check.is_none());
        let receipt = queued.last_check.unwrap();
        assert_eq!(receipt.trigger, Some(AssistantCheckTrigger::FileChange));
        assert!(receipt.queued_at >= now() - 60);
        assert!(!restarted
            .render_personal_assistant_receipts()
            .unwrap()
            .contains("lastCheck"));

        restarted
            .revoke_assistant_source(&shared.id, now())
            .unwrap();
        let hidden = restarted
            .list_assistant_items()
            .unwrap()
            .pop()
            .unwrap()
            .last_check
            .unwrap();
        assert_eq!(hidden.queued_at, receipt.queued_at);
        assert_eq!(hidden.trigger, None);
        assert!(claim_notice(&reopened, "desktop", now() + 61).is_none());
    });
}

#[test]
fn removing_or_revoking_a_check_source_preserves_the_scheduled_check() {
    isolated(|db, root| {
        let item = seed_external_check(&db);
        let shared = share_check_source(&db, root);
        link_check_source(&db, &item, &shared).unwrap();
        let linked = db.list_assistant_items().unwrap().pop().unwrap();
        db.reschedule_assistant_check(
            &item.id,
            edit_check_source(&linked, AssistantCheckTime::ClearSource {}),
        )
        .unwrap();
        std::fs::write(root.join("approval.md"), "First change").unwrap();
        runtime()
            .block_on(refresh_owner_sources(db.clone()))
            .unwrap();
        assert_eq!(db.queue_assistant_followups().unwrap(), 0);
        let cleared = db.list_assistant_items().unwrap().pop().unwrap();
        assert!(cleared
            .next_check
            .as_ref()
            .unwrap()
            .linked_source_id
            .is_none());
        link_check_source(&db, &cleared, &shared).unwrap();
        std::fs::write(root.join("approval.md"), "New change before revocation").unwrap();
        runtime()
            .block_on(refresh_owner_sources(db.clone()))
            .unwrap();
        db.revoke_assistant_source(&shared.id, now()).unwrap();
        assert_eq!(db.queue_assistant_followups().unwrap(), 0);
        let revoked = db.list_assistant_items().unwrap().pop().unwrap();
        let plan = revoked.next_check.as_ref().unwrap();
        assert!(plan.linked_source_id.is_none());
        assert!(plan.source_options.is_empty());
        assert_eq!(plan.due_at, item.next_check.unwrap().due_at);
        assert!(link_check_source(&db, &revoked, &shared).is_err());
        db.reschedule_assistant_check(
            &item.id,
            edit_check_source(&revoked, AssistantCheckTime::Now {}),
        )
        .unwrap();
        assert!(db.list_assistant_items().unwrap()[0].last_check.is_none());
        assert_eq!(db.queue_assistant_followups().unwrap(), 1);
        assert_eq!(db.queue_assistant_followups().unwrap(), 0);
        assert_eq!(
            db.list_assistant_items().unwrap()[0]
                .last_check
                .as_ref()
                .unwrap()
                .trigger,
            Some(AssistantCheckTrigger::Manual)
        );
    });
}

#[test]
fn editing_an_external_check_preserves_one_plan_and_the_original_authority_across_restart() {
    isolated(|db, _| {
        let initial = seed_external_check(&db);
        let id = &initial.id;
        let old_time = initial.next_check.as_ref().unwrap().due_at;
        let later = old_time + 7200;
        let path = root_path(&db);
        let peer = SessionDB::open(&path).unwrap();
        let stale = peer.list_assistant_items().unwrap().pop().unwrap();
        db.reschedule_assistant_check(id, move_check(&initial, later))
            .unwrap();
        assert!(peer
            .reschedule_assistant_check(id, move_check(&stale, old_time + 60))
            .is_err());
        drop(peer);
        drop(db);

        let reopened = SessionDB::open(&path).unwrap();
        let moved = reopened.list_assistant_items().unwrap().pop().unwrap();
        assert_eq!(moved.id, *id);
        assert_eq!(moved.waiting_for, initial.waiting_for);
        assert_eq!(moved.expires_at, initial.expires_at);
        assert_eq!(moved.turn_limit, initial.turn_limit);
        assert_eq!(moved.tool_limit, initial.tool_limit);
        assert_eq!(moved.active_seconds_limit, initial.active_seconds_limit);
        assert_eq!(moved.revision, initial.revision);
        let check = moved.next_check.as_ref().unwrap();
        assert_eq!(check.due_at, later);
        assert_eq!(
            check.instruction,
            initial.next_check.as_ref().unwrap().instruction
        );
        assert_ne!(
            check.check_version,
            initial.next_check.as_ref().unwrap().check_version
        );
        let receipts = reopened.render_personal_assistant_receipts().unwrap();
        assert!(receipts.contains("Read the approval status."));
        assert!(!receipts.contains("checkVersion"));
        assert_eq!(reopened.queue_assistant_followups().unwrap(), 0);
        assert!(claim_notice(&reopened, "desktop", now() + 61).is_none());
        let counts: (i64, i64, i64) = reopened.conn.lock().unwrap().query_row(
            "SELECT COUNT(*),SUM(due_at<=?2),(SELECT COUNT(*) FROM assistant_budget_grants WHERE item_id=?1)
             FROM assistant_followups WHERE item_id=?1 AND state='pending'",
            params![id,old_time], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        ).unwrap();
        assert_eq!(counts, (1, 0, 0));

        // Restore the original timestamp. A client still holding its initial
        // version must not be able to overwrite it (A -> B -> A).
        reopened
            .reschedule_assistant_check(id, move_check(&moved, old_time))
            .unwrap();
        assert!(reopened
            .reschedule_assistant_check(id, move_check(&stale, later))
            .is_err());
        assert_eq!(
            reopened.list_assistant_items().unwrap()[0]
                .next_check
                .as_ref()
                .unwrap()
                .due_at,
            old_time
        );
    });
}

#[test]
fn check_edits_require_the_current_waiting_item_and_a_time_inside_its_lifetime() {
    isolated(|db, _| {
        let item = seed_external_check(&db);
        let id = &item.id;
        for due_at in [0, now() - 1, item.expires_at, item.expires_at + 1, i64::MAX] {
            assert!(db
                .reschedule_assistant_check(id, move_check(&item, due_at))
                .is_err());
        }
        let edit = || move_check(&item, now() + 600);
        let mut wrong_revision = edit();
        wrong_revision.item_revision += 1;
        assert!(db.reschedule_assistant_check(id, wrong_revision).is_err());
        assert!(db
            .reschedule_assistant_check("another-item", edit())
            .is_err());
        assert_eq!(
            db.list_assistant_items().unwrap()[0].next_check,
            item.next_check
        );
        db.stop_assistant_item(id).unwrap();
        assert!(db.reschedule_assistant_check(id, edit()).is_err());
        assert!(db.list_assistant_items().unwrap()[0].next_check.is_none());
        assert_eq!(db.queue_assistant_followups().unwrap(), 0);
    });
}

#[test]
fn older_pending_checks_get_a_stable_version_without_changing_their_time() {
    isolated(|db, _| {
        let item = seed_external_check(&db);
        let path = root_path(&db);
        db.conn
            .lock()
            .unwrap()
            .execute(
                "ALTER TABLE assistant_followups DROP COLUMN check_version",
                [],
            )
            .unwrap();
        drop(db);
        let migrated = SessionDB::open(&path).unwrap();
        let updated = migrated.list_assistant_items().unwrap().pop().unwrap();
        let plan = updated.next_check.as_ref().unwrap();
        assert_eq!(plan.due_at, item.next_check.as_ref().unwrap().due_at);
        assert!(plan.check_version.is_some());
        drop(migrated);
        let reopened = SessionDB::open(&path).unwrap();
        assert_eq!(
            updated.next_check,
            reopened.list_assistant_items().unwrap()[0].next_check
        );
        reopened
            .reschedule_assistant_check(&item.id, move_check(&updated, now() + 300))
            .unwrap();
    });
}
