//! Isolated direct transport fixtures. No credential verification against a
//! provider, system tools, model calls, real inboxes or outgoing messages.
use super::*;
use crate::channel::{
    googlechat::{auth::GoogleChatAuth, jwt::GoogleChatJwtVerifier},
    imessage::client::IMessageClient,
    irc::protocol::parse_irc_line,
    webhook_server::WebhookRequest,
};
use crate::personal_assistant_im::{
    bridge::{self, Bridge},
    callbacks::{self, Authorization, Verification, Webhook},
    gateway::{self, Gateway},
    live, network, ordinary,
    private::{self, PrivateClient, PrivateLogin, PrivateSecret},
    private_irc,
};
use ha_core::personal_assistant_im::{DirectInput, PairingState, SessionGrant};
use serde_json::{json, Value};
use std::sync::Mutex;
use wiremock::{matchers::any, Mock, MockServer, ResponseTemplate};

const ACI: &str = "11111111-3333-4555-8000-222222222222";
const SIGNAL_USER: &str = "22222222-3333-4555-8000-222222222222";
const LINE_BOT: &str = "U11111111111111111111111111111111";
const LINE_USER: &str = "U22222222222222222222222222222222";
const WA_USER: &str = "12025550112@s.whatsapp.net";
const FAKE: &str = "synthetic-only";

fn fixture(p: ImPlatform) -> (&'static str, &'static str, Value) {
    use ImPlatform::*;
    match p {
        Wecom => ("workbot", "alice", json!({"botId":"workbot","secret":FAKE})),
        Discord => ("100", "200", json!({"token":FAKE})),
        Slack => (
            "A123",
            "U123",
            json!({"botToken":"xoxb-synthetic-only","appToken":"xapp-1-A123-synthetic-only"}),
        ),
        Whatsapp => (
            "+12025550111",
            WA_USER,
            json!({"baseUrl":"http://127.0.0.1:3901","token":FAKE}),
        ),
        Signal => (
            "+12025550113",
            SIGNAL_USER,
            json!({"account":"+12025550113","port":18981}),
        ),
        Imessage => ("macos", "alice@example.org", json!({})),
        Googlechat => (
            "test-bot",
            "users/200",
            json!({"projectNumber":"1234","credentialsJson":json!({
            "project_id":"test-bot","type":"service_account","token_uri":"https://oauth2.googleapis.com/token",
            "client_email":"bot@test-bot.iam.gserviceaccount.com","private_key":FAKE}).to_string()}),
        ),
        Line => (
            LINE_BOT,
            LINE_USER,
            json!({"channelSecret":FAKE,"channelAccessToken":FAKE}),
        ),
        Irc => (
            "bot@irc.example.org",
            "alice",
            json!({"server":"irc.example.org","nick":"bot","password":FAKE}),
        ),
        _ => unreachable!(),
    }
}

const NEW: [ImPlatform; 9] = [
    ImPlatform::Wecom,
    ImPlatform::Discord,
    ImPlatform::Slack,
    ImPlatform::Line,
    ImPlatform::Googlechat,
    ImPlatform::Whatsapp,
    ImPlatform::Signal,
    ImPlatform::Imessage,
    ImPlatform::Irc,
];

fn event(p: ImPlatform, n: i64, text: &str) -> Value {
    use ImPlatform::*;
    let (bot, user, _) = fixture(p);
    let id = n.to_string();
    let ts = now() * 1000 + n;
    let time = chrono::Utc::now().to_rfc3339();
    match p {
        Wecom => {
            json!({"cmd":"aibot_msg_callback","headers":{"req_id":id},"body":{"msgid":id,"aibotid":bot,
          "chattype":"single","from":{"userid":user},"msgtype":"text","text":{"content":text},"create_time":ts}})
        }
        Discord => {
            json!({"type":0,"content":text,"author":{"id":user,"bot":false},"channel_id":"300","id":id,"timestamp":time})
        }
        Slack => {
            json!({"type":"events_api","envelope_id":id,"payload":{"type":"event_callback","api_app_id":bot,
          "team_id":"T123","authorizations":[{"team_id":"T123","user_id":"U789","is_bot":true}],
          "event":{"type":"message","channel_type":"im","channel":"D123","user":user,
          "ts":format!("{}.{n:06}",now()),"text":text}}})
        }
        Line => {
            json!({"type":"message","mode":"active","source":{"type":"user","userId":user},"timestamp":ts,
          "message":{"type":"text","id":id,"text":text}})
        }
        Googlechat => {
            json!({"type":"MESSAGE","space":{"spaceType":"DIRECT_MESSAGE","name":"spaces/test","singleUserBotDm":true},
           "user":{"name":user},"message":{"name":format!("spaces/test/messages/{id}"),"createTime":time,
           "sender":{"name":user,"type":"HUMAN"},"text":text}})
        }
        Signal => {
            json!({"account":bot,"envelope":{"sourceUuid":user,"dataMessage":{"message":text,"timestamp":ts}}})
        }
        Whatsapp => {
            json!({"id":id,"senderId":user,"chatId":user,"text":text,"timestamp":ts,"fromMe":false})
        }
        // imsg watch.subscribe carries chat_id and message identity. The
        // service belongs to chats.get, not to this message.
        Imessage => json!({
            "id": n, "guid": id, "sender": user, "chat_id": 42,
            "chat_guid": format!("iMessage;-;{user}"), "chat_identifier": user,
            "participants": [user], "is_group": false, "is_from_me": false,
            "attachments": [], "created_at": time, "text": text
        }),
        Irc => json!(format!(
            "@time={time};msgid={id};account=alice :alice!a@host PRIVMSG bot :{text}"
        )),
        _ => unreachable!(),
    }
}

fn imsg_chat() -> Value {
    let user = fixture(ImPlatform::Imessage).1;
    json!({"id":42, "service":"iMessage", "guid": format!("iMessage;-;{user}"),
        "identifier":user, "is_group": false, "participants":[user]})
}

async fn parse(p: ImPlatform, v: Value) -> Option<DirectInput> {
    use ImPlatform::*;
    let bot = fixture(p).0;
    match p {
        Wecom => live::wecom_input(&v, bot),
        Discord => gateway::discord_input(&v, bot),
        Slack => gateway::slack_input(&v, bot, "T123", "U789"),
        Line => callbacks::line_input(&v, bot),
        Googlechat => callbacks::google_input(&v),
        Whatsapp => bridge::whatsapp_input(serde_json::from_value(v).ok()?, bot),
        Signal => bridge::signal_input(&v, bot, ACI),
        Imessage => {
            let msg = IMessageClient::parse_notification(&v, "im")?;
            live::imessage_input(&msg, |method, params| {
                assert_eq!(method, "chats.get");
                assert_eq!(params, json!({"chat_id":42}));
                std::future::ready(Ok::<_, ()>(imsg_chat()))
            })
            .await
        }
        Irc => private_irc::incoming(&parse_irc_line(v.as_str()?)?, "bot"),
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn imsg_private_watch_has_no_message_service_field() {
    let message = event(ImPlatform::Imessage, 12, "/ha_pair synthetic");
    assert!(message.get("service").is_none());
    assert!(parse(ImPlatform::Imessage, message).await.is_some());
}

#[tokio::test]
async fn imsg_requires_exact_chat_metadata_before_admitting_a_watch_event() {
    let event = event(ImPlatform::Imessage, 1, "Make a checklist");
    let wrapped = json!({"subscription": 1, "message": event});
    let msg = IMessageClient::parse_notification(&wrapped, "im").unwrap();
    for (field, invalid) in [
        ("service", json!("SMS")),
        ("service", Value::Null),
        ("id", json!(43)),
        ("is_group", json!(true)),
        ("guid", json!("iMessage;-;someone-else")),
        ("identifier", json!("someone-else")),
        ("participants", json!(["someone-else"])),
        (
            "participants",
            json!(["alice@example.org", "eve@example.org"]),
        ),
        ("participants", Value::Null),
    ] {
        let mut chat = imsg_chat();
        chat[field] = invalid;
        let parsed = live::imessage_input(&msg, |_, _| std::future::ready(Ok::<_, ()>(chat))).await;
        assert!(parsed.is_none(), "{field}");
    }
    assert!(
        live::imessage_input(&msg, |_, _| std::future::ready(Err(())))
            .await
            .is_none()
    );
    let mut sms = wrapped.clone();
    sms["message"]["service"] = json!("SMS");
    assert!(parse(ImPlatform::Imessage, sms).await.is_none());
    let mut missing = wrapped.clone();
    missing["message"]
        .as_object_mut()
        .unwrap()
        .remove("chat_id");
    assert!(parse(ImPlatform::Imessage, missing).await.is_none());
    let parsed = parse(ImPlatform::Imessage, wrapped).await.unwrap();
    assert_eq!(parsed.peer.user, "alice@example.org");
    assert_eq!(parsed.text, "Make a checklist");
}

#[tokio::test]
async fn reject_group_bot_forwarded_and_mismatched_native_events() {
    use ImPlatform::*;
    for (platform, path, value) in [
        (Wecom, "/body/chattype", json!("group")),
        (Wecom, "/body/aibotid", json!("unrelated")),
        (Discord, "/author/bot", json!(true)),
        (Discord, "/type", json!(19)),
        (Slack, "/payload/event/channel_type", json!("mpim")),
        (Slack, "/payload/team_id", json!("T0")),
        (Slack, "/payload/authorizations/0/user_id", json!("U999")),
        (Googlechat, "/space/spaceType", json!("GROUP_CHAT")),
        (Googlechat, "/message/name", json!("spaces/else/messages/1")),
        (Googlechat, "/user/name", json!("users/321")),
        (Line, "/source/type", json!("group")),
        (Whatsapp, "/senderId", json!("12025550123@g.us")),
        (Whatsapp, "/fromMe", json!(true)),
        (Signal, "/account", json!("+12025550145")),
        (Signal, "/envelope/sourceUuid", json!(ACI)),
        (Imessage, "/is_group", json!(true)),
        (Imessage, "/chat_id", json!(0)),
        (Imessage, "/is_from_me", json!(true)),
    ] {
        let mut msg = event(platform, 7, "test");
        assert!(parse(platform, msg.clone()).await.is_some(), "{platform:?}");
        *msg.pointer_mut(path).unwrap() = value;
        assert!(parse(platform, msg).await.is_none(), "{platform:?} {path}");
    }
    // Never treat the caption of an unsupported message as a complete instruction.
    for (platform, path, extra) in [
        (Wecom, "/body", "quote"),
        (Discord, "", "attachments"),
        (Discord, "", "message_snapshots"),
        (Slack, "/payload/event", "files"),
        (Slack, "/payload/event", "attachments"),
        (Googlechat, "/message", "attachment"),
        (Googlechat, "/message", "cardsV2"),
        (Googlechat, "/message", "quotedMessageMetadata"),
        (Imessage, "", "attachments"),
    ] {
        let mut msg = event(platform, 7, "test");
        msg.pointer_mut(path).unwrap()[extra] = json!([{"id":"other"}]);
        assert!(parse(platform, msg).await.is_none(), "{platform:?} {extra}");
    }
    let mut msg = event(Signal, 7, "test");
    msg["envelope"]["dataMessage"]["groupInfo"] = json!({"groupId":"a"});
    assert!(parse(Signal, msg).await.is_none());
    let mut msg = event(Discord, 7, "test");
    msg["guild_id"] = json!("123");
    assert!(parse(Discord, msg).await.is_none());
    let mut msg = event(Slack, 7, "test");
    msg["payload"]["event"]["subtype"] = json!("message_changed");
    assert!(parse(Slack, msg).await.is_none());
    for change in ["account=mallory", "foo=alice"] {
        assert!(parse(
            Irc,
            json!(event(Irc, 7, "test")
                .as_str()
                .unwrap()
                .replace("account=alice", change))
        )
        .await
        .is_none());
    }
    assert!(parse(
        Irc,
        json!(event(Irc, 7, "test")
            .as_str()
            .unwrap()
            .replace("PRIVMSG bot", "PRIVMSG #team"))
    )
    .await
    .is_none());
}

#[test]
fn dedicated_logins_require_exact_kinds_and_no_extra_parameters() {
    for p in NEW {
        let (bot, _, mut credentials) = fixture(p);
        if !matches!(
            p,
            ImPlatform::Line | ImPlatform::Whatsapp | ImPlatform::Discord
        ) {
            assert_eq!(
                ordinary::local_subject(p, &credentials).as_deref(),
                Some(bot)
            );
        }
        credentials["kind"] = p.key().into();
        let login: PrivateLogin = serde_json::from_value(credentials.clone()).unwrap();
        assert_eq!(login.platform(), p);
        credentials["destination"] = "untrusted".into();
        assert!(serde_json::from_value::<PrivateLogin>(credentials).is_err());
    }
    for invalid in [
        "http://example.org",
        "http://127.0.0.1:80",
        "https://a:b@example.org",
        "https://example.org/?key=abc",
        "file:///tmp/test",
    ] {
        assert!(bridge::whatsapp_root(invalid).is_err());
    }
    assert!(network::gateway_url("wss://ws.larksuite.com/ws", ".larksuite.com").is_ok());
    assert!(
        network::gateway_url("wss://ws.larksuite.com.evil.invalid/ws", ".larksuite.com").is_err()
    );
    assert!(live::irc_identity("host.example.org", "bot\r\nJOIN #team").is_none());
    assert!(live::imessage_receipt(&json!({"ok":false,"guid":"failed"})).is_err());
    let mut creds: Value = serde_json::from_str(
        fixture(ImPlatform::Googlechat).2["credentialsJson"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    creds["token_uri"] = "https://example.org".into();
    assert!(callbacks::google_project(&creds.to_string()).is_none());
}

type Sent = Arc<Mutex<Vec<String>>>;

async fn client(
    p: ImPlatform,
    server: &MockServer,
    secret: PrivateSecret,
    sent: Sent,
) -> Transport {
    use ImPlatform::*;
    let (bot, user, _) = fixture(p);
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = server.uri();
    let handler = move |req: &wiremock::Request| {
        let v: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let path = req.url.path();
        let out = |body: &Value| {
            let mut items = sent.lock().unwrap();
            items.push(body.as_str().unwrap().to_owned());
            format!("sent-{}", items.len())
        };
        let data = match (p, path) {
            (Discord, "/channels/300") => json!({"id":"300","type":1,"recipients":[{"id":user}]}),
            (Discord, "/channels/300/messages") => {
                assert_eq!(v["allowed_mentions"]["parse"], json!([]));
                json!({"channel_id":"300","id":out(&v["content"])})
            }
            (Slack, "/chat.postMessage") => {
                assert_eq!(v["channel"], "D123");
                assert_eq!(v["unfurl_links"], false);
                json!({"ok":true,"channel":"D123","ts":out(&v["text"])})
            }
            (Line, "/message/push") => {
                assert_eq!(v["to"], user);
                json!({"sentMessages":[{"id":out(&v["messages"][0]["text"])}]})
            }
            (Googlechat, "/spaces/test") => {
                json!({"name":"spaces/test","spaceType":"DIRECT_MESSAGE","singleUserBotDm":true})
            }
            (Googlechat, "/spaces/test/messages") => {
                json!({"name":format!("spaces/test/messages/{}",out(&v["text"]))})
            }
            (Whatsapp, "/api/health") => json!({"connected":true,"phone":bot}),
            (Whatsapp, "/api/send") => {
                assert_eq!(v["chatId"], user);
                json!({"success":true,"messageId":out(&v["text"])})
            }
            (Signal, "/api/v1/rpc") => {
                let result = match v["method"].as_str().unwrap() {
                    "listAccounts" => json!([{"number":bot,"aci":ACI}]),
                    "send" => {
                        assert_eq!(v["params"]["account"], bot);
                        assert_eq!(v["params"]["recipient"], json!([user]));
                        let id = out(&v["params"]["message"]);
                        json!({"timestamp":1700000000000_i64+id[5..].parse::<i64>().unwrap(),"results":[{"type":"SUCCESS"}]})
                    }
                    _ => unreachable!(),
                };
                json!({"jsonrpc":"2.0","id":v["id"],"result":result})
            }
            _ => return ResponseTemplate::new(404),
        };
        ResponseTemplate::new(200).set_body_json(data)
    };
    Mock::given(any()).respond_with(handler).mount(server).await;
    let transport = match p {
        Discord | Slack => private::Transport::Gateway(Gateway {
            http,
            base,
            token: FAKE.into(),
            slack: (p == Slack).then(|| ("app".into(), "T123".into(), "U789".into())),
        }),
        Line | Googlechat => {
            let (key, auth) = if p == Line {
                (
                    Verification::Line(FAKE.into()),
                    Authorization::Line(FAKE.into()),
                )
            } else {
                (
                    Verification::Google("1234".into(), GoogleChatJwtVerifier::new()),
                    Authorization::Google(GoogleChatAuth::for_test()),
                )
            };
            private::Transport::Webhook(Box::new(Webhook {
                base,
                http,
                verification: Arc::new(key),
                auth,
            }))
        }
        Whatsapp => private::Transport::Bridge(Bridge::Whatsapp {
            http,
            base,
            token: FAKE.into(),
        }),
        Signal => private::Transport::Bridge(Bridge::Signal {
            http,
            base,
            aci: ACI.into(),
        }),
        _ => private::Transport::Live,
    };
    Transport::Direct(DirectClient::Private(Box::new(PrivateClient {
        secret,
        transport,
    })))
}

async fn ingest(inbox: &PrivateInbox, v: Value) {
    let p = inbox.lease.platform;
    if p == ImPlatform::Line {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        use hmac::{Hmac, Mac};
        let handler = callbacks::handler(Arc::new(Verification::Line(FAKE.into())), inbox.clone());
        let body = serde_json::to_vec(&json!({"destination":LINE_BOT,"events":[v]})).unwrap();
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(FAKE.as_bytes()).unwrap();
        mac.update(&body);
        let signature = STANDARD.encode(mac.finalize().into_bytes());
        for (key, status) in [("wrong".to_owned(), 403), (signature, 200)] {
            let req = WebhookRequest {
                body: body.clone(),
                headers: std::collections::HashMap::from([("x-line-signature".to_owned(), key)]),
                path_params: ("pa".to_owned(), "test".to_owned()),
            };
            assert_eq!(handler(req).await.status, status);
        }
    } else {
        let input = parse(p, v)
            .await
            .unwrap_or_else(|| panic!("parse failed for {p:?}"));
        inbox.consume(input).await.unwrap();
    }
}

async fn send(inbox: &PrivateInbox, cache: &mut Option<ClientCache>, sent: &Sent) {
    let p = inbox.lease.platform;
    if !matches!(
        p,
        ImPlatform::Wecom | ImPlatform::Imessage | ImPlatform::Irc
    ) {
        deliver_once(&inbox.db, cache).await.unwrap();
        return;
    }
    let mut route = live::Live::attach(inbox).unwrap();
    let answer = async {
        let job = route.jobs.recv().await.unwrap();
        job.current(inbox).await.unwrap();
        assert_eq!(job.recipient().unwrap(), fixture(p).1);
        let mut rows = sent.lock().unwrap();
        rows.push(job.body);
        let id = format!("sent-{}", rows.len());
        let result = if p == ImPlatform::Imessage {
            live::imessage_receipt(&json!({"ok":true,"guid":id}))
        } else {
            Ok(id)
        };
        assert!(job.result.send(result).is_ok());
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(deliver_once(&inbox.db, cache), answer)
    })
    .await
    .unwrap();
    result.unwrap();
}

async fn round_trip(p: ImPlatform, root: &std::path::Path) {
    let (bot, user, mut raw) = fixture(p);
    raw["kind"] = p.key().into();
    let secret = PrivateSecret {
        login: serde_json::from_value(raw).unwrap(),
        subject: bot.into(),
        binding: None,
    };
    let db_path = root.join(format!("{}.db", p.key()));
    let db = Arc::new(ha_core::test_support::create_im_test_database(&db_path));
    let reference = credentials::publish_private(&secret).unwrap();
    db.save_assistant_direct_connection(p, bot, &reference, None, now())
        .unwrap();
    let inbox = PrivateInbox {
        db: db.clone(),
        lease: db.assistant_im_runtime_snapshot().unwrap().unwrap(),
    };
    let server = MockServer::start().await;
    let sent = Sent::default();
    let mut cache = Some(ClientCache {
        credential_ref: reference.clone(),
        platform: p,
        bot_id: inbox.lease.bot_id,
        client: client(p, &server, secret, sent.clone()).await,
    });
    let code = db.begin_assistant_im_pairing(now()).unwrap();
    let command = format!("{}/ha_pair {}", private::prefix(p), code.code);
    ingest(&inbox, event(p, 1, &command)).await;
    let view = db.assistant_im_connection().unwrap().unwrap();
    assert_eq!(view.state, PairingState::AwaitingConfirmation, "{p:?}");
    assert_eq!(view.peer.as_ref().unwrap().user, user);
    assert!(sent.lock().unwrap().is_empty());
    db.confirm_assistant_im_pairing(
        view.generation,
        view.user_id.unwrap(),
        view.chat_id.unwrap(),
        now(),
    )
    .unwrap();
    if matches!(
        p,
        ImPlatform::Wecom | ImPlatform::Irc | ImPlatform::Imessage
    ) {
        deliver_once(&db, &mut cache).await.unwrap();
        assert!(sent.lock().unwrap().is_empty());
    }
    send(&inbox, &mut cache, &sent).await;
    let activation = sent.lock().unwrap()[0].lines().last().unwrap().to_owned();
    assert!(activation.starts_with(&format!("{}/ha_activate ", private::prefix(p))));
    ingest(&inbox, event(p, 2, &activation)).await;
    assert_eq!(
        db.assistant_im_connection().unwrap().unwrap().state,
        PairingState::Active
    );
    let work = db.create_session("ha-main").unwrap();
    let grant = db
        .set_assistant_im_grant(
            SessionGrant {
                session_id: work.id,
                revision: 0,
                query_status: true,
                delegate: true,
                stop: false,
                completion_notice: true,
                expires_at: now() + 3600,
            },
            now(),
        )
        .unwrap();
    db.set_assistant_im_notifications_paused(false).unwrap();
    let input = event(p, 3, "Prepare release notes");
    ingest(&inbox, input.clone()).await;
    drop(inbox);
    drop(db);

    let db = Arc::new(SessionDB::open(&db_path).unwrap());
    let route = db.assistant_im_runtime_snapshot().unwrap().unwrap();
    assert_eq!(credentials::read_private(&route).unwrap().subject, bot);
    let inbox = PrivateInbox {
        db: db.clone(),
        lease: route.clone(),
    };
    ingest(&inbox, input).await;
    let pending = db.assistant_im_pending_commands().unwrap();
    assert_eq!(pending.len(), 1, "{p:?}");
    let id = &pending[0].request_id;
    let context = db.prepare_assistant_im_context(id, now()).unwrap();
    assert_eq!(context.text, "Prepare release notes");
    assert!(context.targets[0].delegate);
    db.enqueue_assistant_im_dialog_reply(id, "Accepted", now())
        .unwrap();
    send(&inbox, &mut cache, &sent).await;
    let notice = || {
        db.enqueue_assistant_im_reply(
            &route,
            "finish",
            &grant.session_id,
            grant.revision,
            true,
            "Notes ready",
            now(),
        )
        .unwrap()
    };
    let notice_id = notice();
    send(&inbox, &mut cache, &sent).await;
    assert_eq!(notice(), notice_id);
    assert_eq!(sent.lock().unwrap()[1..], ["Accepted", "Notes ready"]);
    let status = crate::personal_assistant_im::status(db.clone())
        .await
        .unwrap();
    assert!(status
        .deliveries
        .iter()
        .any(|r| r.id == notice_id
            && r.state == ha_core::personal_assistant_im::DeliveryState::Accepted));
    let encoded = serde_json::to_string(&status).unwrap();
    for secret in [FAKE, &reference, &code.code, &activation] {
        assert!(!encoded.contains(secret));
    }
    db.revoke_assistant_im_pairing().unwrap();
    assert!(
        inbox
            .consume(parse(p, event(p, 4, "do not accept")).await.unwrap())
            .await
            .is_err()
            || db.assistant_im_pending_commands().unwrap().is_empty()
    );
    assert!(cache
        .as_ref()
        .unwrap()
        .client
        .submit(
            &db,
            &route,
            view.chat_id.unwrap(),
            "old",
            Submission::Reply(id)
        )
        .await
        .is_err());
    assert_eq!(sent.lock().unwrap().len(), 3);
    credentials::remove(&reference).unwrap();
    assert!(credentials::read_private(&route).is_err());
}

#[tokio::test]
async fn all_additional_private_routes_pair_delegate_reopen_reply_and_send_one_authorized_reminder()
{
    let root = tempfile::tempdir().unwrap();
    ha_core::test_support::with_env_vars_async(&[("HA_DATA_DIR", root.path())], || async {
        assert_eq!(root.path(), ha_core::paths::root_dir().unwrap());
        std::fs::create_dir_all(ha_core::paths::credentials_dir().unwrap()).unwrap();
        for p in NEW {
            round_trip(p, root.path()).await;
        }
    })
    .await;
}

#[path = "private_sessions.rs"]
mod sessions;
