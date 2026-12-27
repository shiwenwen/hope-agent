use super::*;

fn peer(platform: ImPlatform) -> DirectPeer {
    if platform == ImPlatform::Feishu {
        DirectPeer {
            user: "ou_person".into(),
            chat: "oc_direct".into(),
            tenant: Some("tenant_a".into()),
        }
    } else {
        DirectPeer {
            user: "person".into(),
            chat: "person".into(),
            tenant: None,
        }
    }
}

fn incoming(platform: ImPlatform, id: &str, text: &str) -> DirectInput {
    DirectInput {
        message_id: id.into(),
        peer: peer(platform),
        parent_id: None,
        sent_at: NOW,
        text: text.into(),
    }
}

fn pair(db: &SessionDB, platform: ImPlatform, subject: &str) -> PollLease {
    let code = db.begin_assistant_im_pairing(NOW).unwrap();
    let expected = db.assistant_im_poll_lease(NOW).unwrap().unwrap();
    assert_eq!(expected.subject, subject);
    assert_eq!(expected.platform, platform);
    assert!(db
        .receive_assistant_im_update(
            &expected,
            input(2, TelegramInputKind::PairCode(code.code.clone())),
            NOW
        )
        .is_err());
    let pair = format!("/ha_pair {}", code.code);
    assert_eq!(
        db.receive_assistant_direct_update(&expected, incoming(platform, "pair", &pair), NOW)
            .unwrap(),
        IngressOutcome::PairingCandidate
    );
    let candidate = db.assistant_im_connection().unwrap().unwrap();
    assert_eq!(candidate.peer, Some(peer(platform)));
    let chat = candidate.chat_id.unwrap();
    assert_eq!(candidate.user_id, Some(chat));
    assert!(chat >= (1_i64 << 52) && chat < (1_i64 << 53));
    assert!(db
        .confirm_assistant_im_pairing(expected.generation, chat + 1, chat, NOW)
        .is_err());
    let before_confirmation = || incoming(platform, "before-confirm", "too early");
    assert_eq!(
        db.receive_assistant_direct_update(&expected, before_confirmation(), NOW)
            .unwrap(),
        IngressOutcome::Ignored
    );
    let activation = db
        .confirm_assistant_im_pairing(expected.generation, chat, chat, NOW)
        .unwrap();
    if platform == ImPlatform::Qqbot {
        assert_eq!(
            db.assistant_qq_reply_id(&activation.lease, QqReplySource::Pairing, NOW)
                .unwrap()
                .as_deref(),
            Some("pair")
        );
    }
    let nonce = activation
        .callback_data
        .strip_prefix(ACTIVATE_PREFIX)
        .unwrap();
    let command = format!("/ha_activate {nonce}");
    let mut wrong = incoming(platform, "wrong", &command);
    wrong.peer.user = "ou_attacker".into();
    assert_eq!(
        db.receive_assistant_direct_update(&expected, wrong, NOW)
            .unwrap(),
        IngressOutcome::Ignored
    );
    assert_eq!(
        db.receive_assistant_direct_update(
            &expected,
            incoming(platform, "early", "untrusted"),
            NOW
        )
        .unwrap(),
        IngressOutcome::Ignored
    );
    assert_eq!(
        db.receive_assistant_direct_update(&expected, incoming(platform, "approve", &command), NOW)
            .unwrap(),
        IngressOutcome::Activated
    );
    assert!(
        db.assistant_im_connection()
            .unwrap()
            .unwrap()
            .notifications_paused
    );
    assert_eq!(
        db.receive_assistant_direct_update(&expected, before_confirmation(), NOW)
            .unwrap(),
        IngressOutcome::Duplicate
    );
    assert_eq!(
        db.receive_assistant_direct_update(
            &expected,
            incoming(platform, "pasted", &format!("copied {command}")),
            NOW
        )
        .unwrap(),
        IngressOutcome::Ignored
    );
    assert!(db.assistant_im_pending_commands().unwrap().is_empty());
    db.assistant_im_poll_lease(NOW).unwrap().unwrap()
}

#[test]
fn direct_channels_preserve_grants_and_identity_through_restart_and_cancel_on_switch() {
    for (platform, subject) in [
        (ImPlatform::Feishu, "cli_private"),
        (ImPlatform::Qqbot, "123456"),
        (ImPlatform::Wechat, "a@im.bot"),
    ] {
        let (_temp, path, db) = database();
        let reference = uuid::Uuid::new_v4().to_string();
        db.save_assistant_direct_connection(platform, subject, &reference, None, NOW)
            .unwrap();
        let lease = pair(&db, platform, subject);
        let grant = db
            .set_assistant_im_grant(
                SessionGrant {
                    session_id: "work".into(),
                    revision: 0,
                    query_status: true,
                    delegate: true,
                    stop: false,
                    completion_notice: true,
                    expires_at: NOW + 86400,
                },
                NOW,
            )
            .unwrap();
        let send = || incoming(platform, "native.123", "Prepare a release checklist");
        let mut foreign = send();
        if platform == ImPlatform::Feishu {
            foreign.peer.tenant = Some("other".into());
        } else {
            foreign.peer.user = "other".into();
            foreign.peer.chat = "other".into();
        }
        assert_eq!(
            db.receive_assistant_direct_update(&lease, foreign, NOW)
                .unwrap(),
            IngressOutcome::Ignored
        );
        assert_eq!(
            db.receive_assistant_direct_update(&lease, send(), NOW + 301)
                .unwrap(),
            IngressOutcome::Ignored
        );
        let mut quote = send();
        quote.message_id = "unknown-quote".into();
        quote.parent_id = Some("forged".into());
        assert_eq!(
            db.receive_assistant_direct_update(&lease, quote, NOW)
                .unwrap(),
            IngressOutcome::Ignored
        );
        assert_eq!(
            db.receive_assistant_direct_update(&lease, send(), NOW)
                .unwrap(),
            IngressOutcome::Queued
        );
        drop(db);
        let db = SessionDB::open(&path).unwrap();
        let current = db.assistant_im_poll_lease(NOW + 1).unwrap().unwrap();
        assert_eq!(lease.peer, current.peer);
        assert_eq!(current.generation, lease.generation);
        assert_eq!(
            db.receive_assistant_direct_update(&current, send(), NOW + 1)
                .unwrap(),
            IngressOutcome::Duplicate
        );
        let commands = db.assistant_im_pending_commands().unwrap();
        assert_eq!(commands.len(), 1);
        let command = &commands[0];
        assert_eq!(command.grant_revisions["work"], grant.revision);
        let ctx = db
            .prepare_assistant_im_context(&command.request_id, NOW + 1)
            .unwrap();
        assert_eq!(ctx.targets.len(), 1);
        assert!(ctx.targets[0].delegate);
        assert_eq!(ctx.text, "Prepare a release checklist");
        assert_ne!(ctx.view_session_id, ctx.home_session_id);
        let reply = db
            .enqueue_assistant_im_dialog_reply(&command.request_id, "Accepted", NOW + 1)
            .unwrap();
        let delivery = db.prepare_assistant_im_delivery(NOW + 1).unwrap().unwrap();
        assert_eq!(reply, delivery.id);
        assert_eq!(delivery.lease.platform, platform);
        assert_eq!(delivery.lease.peer, current.peer);
        if platform == ImPlatform::Qqbot {
            assert_eq!(
                db.assistant_qq_reply_id(&current, QqReplySource::Dialog(reply.clone()), NOW + 1)
                    .unwrap()
                    .as_deref(),
                Some("native.123")
            );
        }
        let receipt = db
            .record_assistant_direct_receipt(&current, "out.123", NOW + 1)
            .unwrap();
        db.finish_assistant_im_delivery(&reply, Some(receipt))
            .unwrap();
        let policy = NotificationPolicy::from_timezone(Some("UTC"));
        let visible = db
            .assistant_im_delivery_receipts_with_policy(NOW + 1, &policy)
            .unwrap();
        assert!(visible.iter().any(|r| r.id == reply
            && r.message_id.is_none()
            && r.state == DeliveryState::Accepted));
        db.set_assistant_im_notifications_paused(false).unwrap();
        let daytime = NOW / 86400 * 86400 + 12 * 3600;
        let notice_time = if daytime < NOW {
            daytime + 86400
        } else {
            daytime
        };
        let notice = enqueue_notice(&db, &current, &grant, "complete", notice_time);
        let sent = db
            .prepare_assistant_im_delivery_with_policy(notice_time, &policy)
            .unwrap()
            .unwrap();
        assert_eq!(sent.id, notice);
        assert_eq!(sent.lease.peer, current.peer);
        assert_eq!(sent.lease.platform, platform);
        if platform == ImPlatform::Qqbot {
            assert!(db
                .assistant_qq_reply_id(&current, QqReplySource::Dialog(notice.clone()), notice_time)
                .unwrap()
                .is_none());
        }
        db.finish_assistant_im_delivery(&notice, None).unwrap();
        assert!(db
            .prepare_assistant_im_delivery_with_policy(notice_time, &policy)
            .unwrap()
            .is_none());
        let pending = enqueue_notice(&db, &current, &grant, "other", notice_time);
        connected(&db);
        assert!(db.assistant_im_grants(notice_time).unwrap().is_empty());
        assert!(db
            .assistant_im_connection()
            .unwrap()
            .unwrap()
            .peer
            .is_none());
        assert!(db
            .receive_assistant_direct_update(&lease, send(), NOW)
            .is_err());
        assert!(db
            .assistant_im_delivery_receipts_with_policy(notice_time, &policy)
            .unwrap()
            .iter()
            .any(|row| row.id == pending && row.state == DeliveryState::Cancelled));
    }
}

#[test]
fn ordinary_and_private_identities_are_disjoint_even_after_removal() {
    let (_dir, _, db) = database();
    let reference = uuid::Uuid::new_v4().to_string();
    db.claim_ordinary_direct_bot(ImPlatform::Feishu, "cli_work")
        .unwrap();
    assert!(db
        .save_assistant_direct_connection(ImPlatform::Feishu, "cli_work", &reference, None, NOW)
        .is_err());
    db.save_assistant_direct_connection(ImPlatform::Feishu, "cli_private", &reference, None, NOW)
        .unwrap();
    assert!(db
        .check_ordinary_direct_bot(ImPlatform::Feishu, Some("cli_private"))
        .is_err());
    let original = db.assistant_im_connection().unwrap();
    db.begin_assistant_im_pairing(NOW).unwrap();
    assert!(db
        .save_assistant_direct_connection(
            ImPlatform::Wechat,
            "new@im.bot",
            &reference,
            original.as_ref(),
            NOW
        )
        .is_err());
    assert_eq!(
        db.assistant_im_connection().unwrap().unwrap().state,
        PairingState::AwaitingCode
    );
    db.remove_assistant_im_connection().unwrap();
    assert!(db
        .claim_ordinary_direct_bot(ImPlatform::Feishu, "cli_private")
        .is_err());
    db.claim_ordinary_direct_bot(ImPlatform::Wechat, "cli_private")
        .unwrap();
    db.check_ordinary_direct_bot(ImPlatform::Feishu, Some("cli_other"))
        .unwrap();
    assert!(db
        .check_ordinary_direct_bot(ImPlatform::Feishu, None)
        .is_err());
}

#[test]
fn unavailable_wechat_context_rolls_back_command_and_dedup_together() {
    let (_dir, _, db) = database();
    let reference = uuid::Uuid::new_v4().to_string();
    let platform = ImPlatform::Wechat;
    db.save_assistant_direct_connection(platform, "a@im.bot", &reference, None, NOW)
        .unwrap();
    let lease = pair(&db, platform, "a@im.bot");
    let input = || incoming(platform, "work", "Prepare a report");
    assert!(db
        .receive_assistant_wechat_update(&lease, input(), NOW, || anyhow::bail!("disk unavailable"))
        .is_err());
    assert!(db.assistant_im_pending_commands().unwrap().is_empty());
    assert_eq!(
        db.receive_assistant_wechat_update(&lease, input(), NOW, || Ok(()))
            .unwrap(),
        IngressOutcome::Queued
    );
    assert_eq!(
        db.receive_assistant_wechat_update(&lease, input(), NOW, || panic!("duplicate context"))
            .unwrap(),
        IngressOutcome::Duplicate
    );
    assert_eq!(db.assistant_im_pending_commands().unwrap().len(), 1);
}

#[test]
fn legacy_json_is_telegram_and_non_telegram_inputs_are_rejected() {
    let (_dir, _, db) = database();
    connected(&db);
    db.with_conn_for_test(|conn|{
        conn.execute("UPDATE assistant_im_connection SET state_json=json_remove(state_json,'$.view.platform','$.view.peer','$.activatedAt')",[])?;
        Ok(())
    }).unwrap();
    let lease = db.assistant_im_runtime_snapshot().unwrap().unwrap();
    assert_eq!(lease.platform, ImPlatform::Telegram);
    assert!(db
        .receive_assistant_direct_update(&lease, incoming(ImPlatform::Wechat, "x", "hi"), NOW)
        .is_err());
}
