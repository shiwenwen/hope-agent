//! Local protocol peers exercise the socket loops and webhook listener.
//! Each test uses an ephemeral port or a bounded in-memory byte stream.
use super::*;
use crate::channel::{webhook_server::WebhookServer, ws::WsConnection};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_tungstenite::tungstenite::Message;

fn pairing(p: ImPlatform, root: &std::path::Path) -> (PrivateInbox, String) {
    let db = Arc::new(SessionDB::open(&root.join(format!("{}.db", p.key()))).unwrap());
    let bot = fixture(p).0;
    db.save_assistant_direct_connection(p, bot, &uuid::Uuid::new_v4().to_string(), None, now())
        .unwrap();
    let code = db.begin_assistant_im_pairing(now()).unwrap().code;
    let lease = db.assistant_im_runtime_snapshot().unwrap().unwrap();
    (
        PrivateInbox { db, lease },
        format!("{}/ha_pair {code}", private::prefix(p)),
    )
}

fn activation(inbox: &PrivateInbox) -> ha_core::personal_assistant_im::PollLease {
    let view = inbox.db.assistant_im_connection().unwrap().unwrap();
    assert_eq!(view.state, PairingState::AwaitingConfirmation);
    inbox
        .db
        .confirm_assistant_im_pairing(
            view.generation,
            view.user_id.unwrap(),
            view.chat_id.unwrap(),
            now(),
        )
        .unwrap()
        .lease
}

fn frame(data: Value) -> Message {
    Message::Text(data.to_string().into())
}

#[tokio::test]
async fn slack_and_discord_check_the_expected_bot_before_private_message_ingress() {
    let root = tempfile::tempdir().unwrap();
    for p in [ImPlatform::Slack, ImPlatform::Discord] {
        let (inbox, code) = pairing(p, root.path());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let api = MockServer::start().await;
        Mock::given(wiremock::matchers::path("/channels/300"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"type":1,"recipients":[{"id":"200"}],"id":"300"})),
            )
            .mount(&api)
            .await;
        let gateway = Gateway {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            base: api.uri(),
            token: FAKE.into(),
            slack: None,
        };
        let receive = async {
            let mut socket = WsConnection::connect_pinned(&format!("ws://{addr}/"), &[addr])
                .await
                .unwrap();
            if p == ImPlatform::Slack {
                gateway::slack_session(&mut socket, &inbox, "T123", "U789").await
            } else {
                gateway.discord_session(&mut socket, &inbox).await
            }
        };
        let remote = async {
            let mut socket = tokio_tungstenite::accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            if p == ImPlatform::Slack {
                socket
                    .send(frame(
                        json!({"type":"hello","connection_info":{"app_id":"A123"}}),
                    ))
                    .await
                    .unwrap();
                socket.send(frame(event(p, 1, &code))).await.unwrap();
                let ack = socket.next().await.unwrap().unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(ack.to_text().unwrap()).unwrap(),
                    json!({"envelope_id":"1"})
                );
            } else {
                socket
                    .send(frame(json!({"op":10,"d":{"heartbeat_interval":30000}})))
                    .await
                    .unwrap();
                let identify = socket.next().await.unwrap().unwrap();
                let identify: Value = serde_json::from_str(identify.to_text().unwrap()).unwrap();
                assert_eq!(identify["d"]["intents"], 4096);
                socket
                    .send(frame(
                        json!({"op":0,"t":"READY","s":1,"d":{"user":{"id":"100","bot":true}}}),
                    ))
                    .await
                    .unwrap();
                socket
                    .send(frame(
                        json!({"op":0,"t":"MESSAGE_CREATE","s":2,"d":event(p,1,&code)}),
                    ))
                    .await
                    .unwrap();
            }
            socket.close(None).await.unwrap();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(8), async {
            tokio::join!(receive, remote)
        })
        .await
        .unwrap();
        assert!(result.is_err());
        let route = activation(&inbox);
        assert_eq!(route.peer.unwrap().user, fixture(p).1);
    }
}

#[tokio::test]
async fn wecom_sends_only_to_bound_dm_and_waits_for_its_own_ack() {
    let root = tempfile::tempdir().unwrap();
    let (inbox, code) = pairing(ImPlatform::Wecom, root.path());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let receive = async {
        let (socket, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/"))
            .await
            .unwrap();
        live::wecom_session(socket, &inbox).await
    };
    let remote = async {
        let mut socket = tokio_tungstenite::accept_async(listener.accept().await.unwrap().0)
            .await
            .unwrap();
        socket
            .send(frame(event(ImPlatform::Wecom, 1, &code)))
            .await
            .unwrap();
        socket.send(Message::Ping(vec![1].into())).await.unwrap();
        assert!(matches!(
            socket.next().await.unwrap().unwrap(),
            Message::Pong(_)
        ));
        let lease = activation(&inbox);
        let source = DirectMessageSource::Pairing;
        let exchange = async {
            let msg = socket.next().await.unwrap().unwrap();
            let frame_out: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
            assert_eq!(frame_out["cmd"], "aibot_send_msg");
            assert_eq!(
                frame_out["body"]["chat_type"], 1,
                "must address a direct user"
            );
            assert_eq!(frame_out["body"]["chatid"], "alice");
            assert_eq!(frame_out["body"]["markdown"]["content"], "enable");
            socket
                .send(frame(json!({"headers":{"req_id":"wrong"},"errcode":0})))
                .await
                .unwrap();
            socket
                .send(frame(json!({"headers":frame_out["headers"],"errcode":0})))
                .await
                .unwrap();
            frame_out["headers"]["req_id"].as_str().unwrap().to_owned()
        };
        let (sent, ack) = tokio::join!(live::send(&lease, "enable", &source), exchange);
        assert_eq!(sent.unwrap(), ack);
        socket.close(None).await.unwrap();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(receive, remote)
    })
    .await
    .unwrap();
    assert!(result.is_err());
    assert!(!live::ready(&inbox.lease));
}

#[tokio::test]
async fn irc_requires_account_tags_whois_and_native_echo_before_acceptance() {
    for account in ["alice", "mallory"] {
        let root = tempfile::tempdir().unwrap();
        let (inbox, code) = pairing(ImPlatform::Irc, root.path());
        let (left, right) = tokio::io::duplex(8192);
        let receive = async {
            let mut session = private_irc::Session::register(left, "bot", FAKE)
                .await
                .unwrap();
            session.run("bot", &inbox).await
        };
        let remote = async {
            let (reader, mut tx) = tokio::io::split(right);
            let mut rx = BufReader::new(reader).lines();
            for start in ["CAP REQ", "NICK bot", "USER hope"] {
                assert!(rx.next_line().await.unwrap().unwrap().starts_with(start));
            }
            tx.write_all(
                b":s CAP bot ACK :sasl account-tag message-tags server-time echo-message\r\n",
            )
            .await
            .unwrap();
            assert_eq!(rx.next_line().await.unwrap().unwrap(), "AUTHENTICATE PLAIN");
            tx.write_all(b"AUTHENTICATE +\r\n").await.unwrap();
            assert!(rx
                .next_line()
                .await
                .unwrap()
                .unwrap()
                .starts_with("AUTHENTICATE "));
            tx.write_all(b":s 900 bot bot!a@b bot :ok\r\n:s 903 bot :ok\r\n")
                .await
                .unwrap();
            assert_eq!(rx.next_line().await.unwrap().unwrap(), "CAP END");
            let incoming = event(ImPlatform::Irc, 1, &code);
            tx.write_all(
                format!(
                    ":s 001 bot :ok\r\n{}\r\nPING :sync\r\n",
                    incoming.as_str().unwrap()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
            assert_eq!(rx.next_line().await.unwrap().unwrap(), "PONG :sync");
            let route = activation(&inbox);
            let source = DirectMessageSource::Pairing;
            let exchange = async {
                assert_eq!(rx.next_line().await.unwrap().unwrap(), "WHOIS alice");
                tx.write_all(
                    format!(":s 330 bot alice {account} :account\r\n:s 318 bot alice :done\r\n")
                        .as_bytes(),
                )
                .await
                .unwrap();
                if account == "alice" {
                    assert_eq!(
                        rx.next_line().await.unwrap().unwrap(),
                        "PRIVMSG alice :test  line"
                    );
                    tx.write_all(
                        b"@account=bot;msgid=echo1 :bot!id@host PRIVMSG alice :test  line\r\n",
                    )
                    .await
                    .unwrap();
                } else {
                    assert!(
                        rx.next_line().await.unwrap().is_none(),
                        "wrong account received private content"
                    );
                }
            };
            let (result, ()) = tokio::join!(live::send(&route, "test\r\nline", &source), exchange);
            if account == "alice" {
                assert_eq!(result.unwrap(), "echo1");
            } else {
                assert!(result.is_err());
            }
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(8), async {
            tokio::join!(receive, remote)
        })
        .await
        .unwrap();
        assert!(result.is_err());
    }
}

#[tokio::test]
async fn private_webhooks_reject_unsigned_events_and_retire_only_the_matching_registration() {
    use crate::channel::webhook_server::{WebhookHandlerFn, WebhookResponse};
    let root = tempfile::tempdir().unwrap();
    let server = WebhookServer::start(0).await.unwrap();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let ordinary: WebhookHandlerFn = Arc::new(|_| {
        Box::pin(async {
            WebhookResponse {
                status: 204,
                body: String::new(),
            }
        })
    });
    server
        .register_handler("line", "account", ordinary.clone())
        .await;
    for p in [ImPlatform::Googlechat, ImPlatform::Line] {
        let (inbox, code) = pairing(p, root.path());
        let name = format!("{}-{}", p.key(), inbox.lease.connection_id);
        let verification = if p == ImPlatform::Line {
            Verification::Line(FAKE.into())
        } else {
            Verification::Google("1234".into(), GoogleChatJwtVerifier::new())
        };
        let key = Arc::new(verification);
        let stale = callbacks::handler(key.clone(), inbox.clone());
        let current = callbacks::handler(key, inbox.clone());
        server.register_handler("pa", &name, stale.clone()).await;
        server.register_handler("pa", &name, current.clone()).await;
        server.unregister_if_current("pa", &name, &stale).await;
        let url = format!("{}/webhook/pa/{name}", server.local_url());
        let event = event(p, 1, &code);
        let data = if p == ImPlatform::Line {
            json!({"destination":LINE_BOT,"events":[event]})
        } else {
            event
        };
        assert_eq!(
            http.post(&url).json(&data).send().await.unwrap().status(),
            403
        );
        assert_eq!(
            inbox.db.assistant_im_connection().unwrap().unwrap().state,
            PairingState::AwaitingCode
        );
        if p == ImPlatform::Line {
            use base64::{engine::general_purpose::STANDARD, Engine as _};
            use hmac::{Hmac, Mac};
            let bytes = serde_json::to_vec(&data).unwrap();
            let mut mac = Hmac::<sha2::Sha256>::new_from_slice(FAKE.as_bytes()).unwrap();
            mac.update(&bytes);
            let signature = STANDARD.encode(mac.finalize().into_bytes());
            let ok = http
                .post(&url)
                .body(bytes)
                .header("x-line-signature", signature)
                .send()
                .await
                .unwrap();
            assert_eq!(ok.status(), 200);
            assert_eq!(activation(&inbox).peer.unwrap().user, LINE_USER);
        }
        server.unregister_if_current("pa", &name, &current).await;
        assert_eq!(
            http.post(&url).json(&data).send().await.unwrap().status(),
            404
        );
    }
    assert_eq!(
        http.post(format!("{}/webhook/line/account", server.local_url()))
            .send()
            .await
            .unwrap()
            .status(),
        204
    );
    server.stop().await;
}

#[tokio::test]
async fn signal_event_stream_scopes_the_account_and_rejects_a_changed_local_identity() {
    let root = tempfile::tempdir().unwrap();
    let (inbox, code) = pairing(ImPlatform::Signal, root.path());
    let server = MockServer::start().await;
    let owner = fixture(ImPlatform::Signal).0;
    let account_changes = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let changed = account_changes.clone();
    Mock::given(wiremock::matchers::path("/api/v1/rpc"))
        .respond_with(move |req: &wiremock::Request| {
            let value: Value = serde_json::from_slice(&req.body).unwrap();
            assert_eq!(value["method"], "listAccounts");
            let id = if changed.load(Ordering::SeqCst) {
                SIGNAL_USER
            } else {
                ACI
            };
            ResponseTemplate::new(200).set_body_json(json!({"jsonrpc":"2.0","id":value["id"],
                "result":[{"number":owner,"aci":id}]}))
        })
        .mount(&server)
        .await;
    let mut stranger = event(ImPlatform::Signal, 1, &code);
    stranger["account"] = json!("+12025550001");
    stranger["envelope"]["sourceUuid"] = json!("33333333-3333-4333-8333-333333333333");
    let right = event(ImPlatform::Signal, 2, &code);
    Mock::given(wiremock::matchers::path("/api/v1/events"))
        .and(wiremock::matchers::query_param("account", owner))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(format!(
                    "event: receive\ndata: {stranger}\n\nevent: receive\ndata: {right}\n\n"
                )),
        )
        .expect(1)
        .mount(&server)
        .await;
    let port = server.address().port();
    let (subject, binding) = bridge::signal_identity(owner, port).await.unwrap();
    let api = Bridge::connect(&PrivateSecret {
        subject,
        binding,
        login: PrivateLogin::Signal {
            account: owner.into(),
            port,
        },
    })
    .await
    .unwrap();
    assert!(api.receive(&inbox).await.is_err(), "EOF should disconnect");
    let route = activation(&inbox);
    let peer = route.peer.as_ref().unwrap();
    assert_eq!(peer.user, SIGNAL_USER);
    account_changes.store(true, Ordering::SeqCst);
    let target = private::Target {
        db: &inbox.db,
        lease: &route,
        peer,
        source: &DirectMessageSource::Pairing,
    };
    assert!(api.send(&target, "do not send").await.is_err());
}

#[tokio::test]
async fn stale_live_session_cannot_send_after_owner_revocation_or_erase_a_new_owner() {
    let root = tempfile::tempdir().unwrap();
    let (inbox, code) = pairing(ImPlatform::Wecom, root.path());
    ingest(&inbox, event(ImPlatform::Wecom, 1, &code)).await;
    let lease = activation(&inbox);
    let old = live::Live::attach(&inbox).unwrap();
    let mut current = live::Live::attach(&inbox).unwrap();
    drop(old);
    assert!(live::ready(&lease));
    let deliver = async {
        let job = current.jobs.recv().await.unwrap();
        inbox.db.revoke_assistant_im_pairing().unwrap();
        assert!(job.current(&inbox).await.is_err());
    };
    let source = DirectMessageSource::Pairing;
    let (out, ()) = tokio::join!(live::send(&lease, "do not send", &source), deliver);
    assert!(out.is_err());
    drop(current);
    assert!(!live::ready(&lease));
}
