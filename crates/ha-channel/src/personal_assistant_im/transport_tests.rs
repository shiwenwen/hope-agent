//! Synthetic platform responses on loopback only. The real adapters, ledger,
//! secure context store, owner confirmation and outbound HTTP paths are used.
use super::*;
use crate::channel::{
    feishu::{api::FeishuApi, auth::FeishuAuth},
    qqbot::{api::QqBotApi, auth::QqBotAuth},
    wechat::api::{WeChatApi, DEFAULT_WECHAT_BASE_URL},
};
use crate::personal_assistant_im::{credentials::DirectSecret, inbound, network};
use ha_core::personal_assistant_im::{DeliveryState, PairingState, SessionGrant};
use serde_json::{json, Value};
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, ResponseTemplate,
};

fn fixture(platform: ImPlatform) -> (&'static str, &'static str, &'static str) {
    match platform {
        ImPlatform::Feishu | ImPlatform::Lark => {
            ("cli_synthetic", "ou_owner", "/open-apis/im/v1/messages")
        }
        ImPlatform::Wechat => (
            "synthetic@im.bot",
            "owner@im.wechat",
            "/ilink/bot/sendmessage",
        ),
        ImPlatform::Qqbot => ("123456", "owner_1", "/v2/users/owner_1/messages"),
        _ => unreachable!(),
    }
}

fn event(platform: ImPlatform, id: i64, text: &str) -> Value {
    let (app, user, _) = fixture(platform);
    match platform {
        ImPlatform::Feishu | ImPlatform::Lark => {
            json!({"header":{"event_type":"im.message.receive_v1","app_id":app,"tenant_key":"tenant"},"event":{
            "sender":{"sender_type":"user","sender_id":{"open_id":user},"tenant_key":"tenant"},
            "message":{"chat_id":"oc_personal","chat_type":"p2p","message_id":format!("m_{id}"),"message_type":"text","create_time":(now()*1000).to_string(),"content":json!({"text":text}).to_string()}}})
        }
        ImPlatform::Qqbot => {
            json!({"op":0,"t":"C2C_MESSAGE_CREATE","d":{"id":format!("m_{id}"),"timestamp":chrono::Utc::now().to_rfc3339(),"author":{"user_openid":user},"content":text}})
        }
        ImPlatform::Wechat => {
            json!({"message_type":1,"message_state":2,"message_id":id,"from_user_id":user,"to_user_id":app,
            "create_time_ms":now()*1000,"item_list":[{"type":1,"text_item":{"text":text}}],"context_token":format!("ctx-{id}")})
        }
        _ => unreachable!(),
    }
}

#[test]
fn no_groups_other_apps_automated_senders_or_implicit_timestamps() {
    let platform = ImPlatform::Feishu;
    for (key, value) in [
        ("/header/app_id", json!("cli_wrong")),
        ("/header/event_type", json!("card.action.trigger")),
        ("/event/sender/sender_type", json!("app")),
        ("/event/message/chat_type", json!("group")),
        ("/event/message/message_type", json!("merge_forward")),
        ("/event/message/create_time", Value::Null),
        ("/event/sender/tenant_key", json!("other")),
    ] {
        let mut data = event(platform, 1, "do work");
        *data.pointer_mut(key).unwrap() = value;
        assert!(inbound::feishu(&data, fixture(platform).0).is_none());
    }
    for ty in [
        "GROUP_AT_MESSAGE_CREATE",
        "DIRECT_MESSAGE_CREATE",
        "MESSAGE_CREATE",
        "INTERACTION_CREATE",
    ] {
        let mut data = event(ImPlatform::Qqbot, 1, "do work");
        data["t"] = json!(ty);
        assert!(inbound::qq(&data).is_none());
    }
    let mut data = event(ImPlatform::Qqbot, 1, "do work");
    data["d"]["message_reference"] = json!({"message_id": "native-ack"});
    let quoted = inbound::qq(&data).unwrap();
    assert_eq!(quoted.parent_id.as_deref(), Some("native-ack"));
    assert_eq!(quoted.message_id, "m_1");
    data["d"]["message_reference"] = json!({});
    assert!(inbound::qq(&data).is_none());
    data["d"]["message_reference"] = Value::Null;
    data["d"]["author"]["bot"] = json!(true);
    assert!(inbound::qq(&data).is_none());
    let (bot, user, _) = fixture(ImPlatform::Wechat);
    for (key, value) in [
        ("group_id", json!("group")),
        ("message_type", json!(2)),
        ("from_user_id", json!("other")),
        ("to_user_id", json!("foreign")),
        ("context_token", Value::Null),
        ("create_time_ms", Value::Null),
    ] {
        let mut msg = event(ImPlatform::Wechat, 1, "do work");
        msg[key] = value;
        assert!(inbound::wechat(serde_json::from_value(msg).unwrap(), bot, user).is_none());
    }
    assert!(
        network::gateway_url("wss://msg-frontier.feishu.cn/ws?service_id=3", ".feishu.cn").is_ok()
    );
    assert!(network::gateway_url("wss://api.sgroup.qq.com/websocket/", ".qq.com").is_ok());
    for url in [
        "ws://x.qq.com",
        "wss://x.qq.com.example.invalid",
        "wss://x.qq.com@bad.example",
        "wss://api.qq.com:444/socket",
    ] {
        assert!(network::gateway_url(url, ".qq.com").is_err());
    }
    for url in [
        "http://ilinkai.weixin.qq.com",
        "https://127.0.0.1",
        "https://fake.weixin.qq.com.bad.example",
        "https://bad@ilinkai.weixin.qq.com",
        "https://ilinkai.weixin.qq.com:444/",
        "https://ilinkai.weixin.qq.com/path",
    ] {
        assert!(network::wechat_base(url).is_err());
    }
    assert_eq!(
        network::wechat_base(DEFAULT_WECHAT_BASE_URL).unwrap(),
        DEFAULT_WECHAT_BASE_URL
    );
}

async fn local_client(server: &MockServer, platform: ImPlatform) -> DirectClient {
    // Production clients accept only verified platform origins. Only this
    // fixture constructs an adapter with a synthetic loopback base URL.
    let http = reqwest::Client::builder()
        .no_proxy()
        .retry(reqwest::retry::never())
        .build()
        .unwrap();
    match platform {
        ImPlatform::Feishu | ImPlatform::Lark => {
            Mock::given(method("POST"))
                .and(path("/open-apis/auth/v3/tenant_access_token/internal"))
                .respond_with(ResponseTemplate::new(200).set_body_json(
                    json!({"code":0,"msg":"ok","tenant_access_token":"fake","expire":7200}),
                ))
                .mount(server)
                .await;
            let auth =
                FeishuAuth::with_client("cli_synthetic", "test", &server.uri(), http.clone());
            DirectClient::Feishu(FeishuApi::with_client(Arc::new(auth), http), ".feishu.cn")
        }
        ImPlatform::Qqbot => DirectClient::Qqbot(Box::new(QqBotApi::with_client(
            Arc::new(QqBotAuth::with_test_token()),
            server.uri(),
            http,
        ))),
        ImPlatform::Wechat => DirectClient::Wechat(
            WeChatApi::with_client(Some("synthetic".into()), server.uri(), http),
            fixture(platform).1.to_owned(),
        ),
        _ => unreachable!(),
    }
}

async fn ingest(
    server: &MockServer,
    cache: &Option<ClientCache>,
    inbox: &PrivateInbox,
    id: i64,
    text: &str,
) {
    let data = event(inbox.lease.platform, id, text);
    if let Transport::Direct(DirectClient::Wechat(api, owner)) = &cache.as_ref().unwrap().client {
        let _scope = Mock::given(method("POST"))
            .and(path("/ilink/bot/getupdates"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"ret":0,"msgs":[data],"get_updates_buf":format!("buf-{id}")}),
            ))
            .expect(1)
            .mount_as_scoped(server)
            .await;
        inbox.poll_wechat(api, owner).await.unwrap();
    } else {
        tokio::time::timeout(Duration::from_secs(10), gateway_event(inbox, data))
            .await
            .unwrap();
    }
}

async fn gateway_event(inbox: &PrivateInbox, data: Value) {
    use crate::channel::{
        feishu::{
            api::WsEndpointInfo,
            proto::{Frame, Header},
            ws_event,
        },
        qqbot::gateway,
        ws::WsConnection,
    };
    use futures_util::{SinkExt, StreamExt};
    use prost::Message as _;
    use tokio_tungstenite::tungstenite::Message;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let feishu = matches!(inbox.lease.platform, ImPlatform::Feishu | ImPlatform::Lark);
    let worker = async {
        let url = format!("ws://{addr}/?service_id=12");
        let mut socket = WsConnection::connect_pinned(&url, &[addr]).await.unwrap();
        if feishu {
            let endpoint = WsEndpointInfo {
                url,
                ping_interval: Duration::from_secs(120),
            };
            ws_event::receive_private(&mut socket, &endpoint, inbox).await
        } else {
            gateway::receive_private(&mut socket, "fake", 0, 1, inbox).await
        }
    };
    let gateway = async {
        let stream = listener.accept().await.unwrap().0;
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        if feishu {
            let frame = Frame {
                method: 1,
                seq_id: 54,
                service: 12,
                headers: vec![Header {
                    key: "type".into(),
                    value: "event".into(),
                }],
                payload: serde_json::to_vec(&data).unwrap(),
                ..Default::default()
            };
            socket
                .send(Message::Binary(frame.encode_to_vec().into()))
                .await
                .unwrap();
            let ack = socket.next().await.unwrap().unwrap().into_data();
            let decoded = Frame::decode(&ack[..]).unwrap();
            assert_eq!(decoded.seq_id, 54);
            assert_eq!(
                serde_json::from_slice::<Value>(&decoded.payload).unwrap()["code"],
                200
            );
        } else {
            let json_msg = |data: Value| Message::Text(data.to_string().into());
            socket
                .send(json_msg(json!({"op":10,"d":{"heartbeat_interval":30000}})))
                .await
                .unwrap();
            let identify = socket.next().await.unwrap().unwrap().into_text().unwrap();
            let identify: Value = serde_json::from_str(&identify).unwrap();
            assert_eq!(identify["op"], 2);
            assert_eq!(identify["d"]["intents"], 1_u64 << 25);
            assert_eq!(identify["d"]["shard"], json!([0, 1]));
            let heartbeat = socket.next().await.unwrap().unwrap().into_text().unwrap();
            assert_eq!(serde_json::from_str::<Value>(&heartbeat).unwrap()["op"], 1);
            socket.send(json_msg(json!({"op":11}))).await.unwrap();
            socket.send(json_msg(data)).await.unwrap();
        }
        socket.close(None).await.unwrap();
    };
    let (exit, ()) = tokio::join!(worker, gateway);
    assert!(exit.unwrap_err().to_string().contains("gateway closed"));
}

async fn sent(server: &MockServer, platform: ImPlatform) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.url.path() == fixture(platform).2)
        .map(|request| serde_json::from_slice(&request.body).unwrap())
        .collect()
}

fn body(platform: ImPlatform, request: &Value) -> String {
    match platform {
        ImPlatform::Qqbot => request["content"].as_str().unwrap().into(),
        ImPlatform::Feishu | ImPlatform::Lark => {
            assert_eq!(request["receive_id"], "oc_personal");
            serde_json::from_str::<Value>(request["content"].as_str().unwrap()).unwrap()["text"]
                .as_str()
                .unwrap()
                .into()
        }
        ImPlatform::Wechat => {
            assert_eq!(request["msg"]["to_user_id"], fixture(platform).1);
            request["msg"]["item_list"][0]["text_item"]["text"]
                .as_str()
                .unwrap()
                .into()
        }
        _ => unreachable!(),
    }
}

async fn exercise(platform: ImPlatform, root: &std::path::Path) {
    let server = MockServer::start().await;
    let (app, user, endpoint) = fixture(platform);
    let count = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .and(path(endpoint))
        .respond_with(move |_: &wiremock::Request| {
            let index = count.fetch_add(1, Ordering::SeqCst);
            let id = format!("sent-{index}");
            let response = match (platform, index < 3) {
                (ImPlatform::Feishu | ImPlatform::Lark, true) => {
                    json!({"code":0,"msg":"ok","data":{"message_id":id}})
                }
                (ImPlatform::Qqbot, true) => json!({"id":id}),
                (ImPlatform::Wechat, true) => json!({"ret":0}),
                (_, false) => json!({"ret":-1,"errcode":42,"code":42,"msg":"rejected"}),
                _ => unreachable!(),
            };
            ResponseTemplate::new(200).set_body_json(response)
        })
        .expect(4)
        .mount(&server)
        .await;
    let path = root.join(format!("{}.db", platform.key()));
    let db = Arc::new(ha_core::test_support::create_im_test_database(&path));
    let secret = DirectSecret {
        platform,
        subject: app.into(),
        token: "fake-secret".into(),
        wechat_owner: (platform == ImPlatform::Wechat).then(|| user.into()),
        wechat_base: (platform == ImPlatform::Wechat).then(|| DEFAULT_WECHAT_BASE_URL.into()),
    };
    let reference = credentials::publish_direct(&secret).unwrap();
    db.save_assistant_direct_connection(platform, app, &reference, None, now())
        .unwrap();
    let subscribed = db.assistant_im_runtime_snapshot().unwrap().unwrap();
    let code = db.begin_assistant_im_pairing(now()).unwrap();
    let inbox = PrivateInbox {
        db: db.clone(),
        lease: if platform == ImPlatform::Wechat {
            db.assistant_im_runtime_snapshot().unwrap().unwrap()
        } else {
            // QR polling restarts per generation. A long-lived authenticated
            // socket must accept the new pair code without a reconnect gap.
            assert_ne!(subscribed.generation, code.generation);
            subscribed
        },
    };
    let mut cache = Some(ClientCache {
        credential_ref: reference.clone(),
        platform,
        bot_id: inbox.lease.bot_id,
        client: Transport::Direct(local_client(&server, platform).await),
    });
    ingest(
        &server,
        &cache,
        &inbox,
        1,
        &format!("/ha_pair {}", code.code),
    )
    .await;
    let view = db.assistant_im_connection().unwrap().unwrap();
    assert_eq!(view.state, PairingState::AwaitingConfirmation);
    assert_eq!(view.peer.unwrap().user, user);
    assert!(sent(&server, platform).await.is_empty());
    db.confirm_assistant_im_pairing(
        view.generation,
        view.user_id.unwrap(),
        view.chat_id.unwrap(),
        now(),
    )
    .unwrap();
    deliver_once(&db, &mut cache).await.unwrap();
    let activation = sent(&server, platform).await;
    let line = body(platform, &activation[0])
        .lines()
        .last()
        .unwrap()
        .to_string();
    assert!(line.starts_with("/ha_activate "));
    if platform == ImPlatform::Qqbot {
        assert_eq!(activation[0]["msg_id"], "m_1");
    }
    ingest(&server, &cache, &inbox, 2, &body(platform, &activation[0])).await;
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
    ingest(&server, &cache, &inbox, 3, "Prepare release notes").await;
    ingest(&server, &cache, &inbox, 3, "Prepare release notes").await;
    drop(inbox);
    drop(db);
    let db = Arc::new(SessionDB::open(&path).unwrap());
    let route = db.assistant_im_runtime_snapshot().unwrap().unwrap();
    assert_eq!(credentials::read_direct(&route).unwrap().subject, app);
    let pending = db.assistant_im_pending_commands().unwrap();
    assert_eq!(pending.len(), 1);
    let command = &pending[0];
    let context = db
        .prepare_assistant_im_context(&command.request_id, now())
        .unwrap();
    assert!(context.targets[0].delegate);
    assert_eq!(context.text, "Prepare release notes");
    db.enqueue_assistant_im_dialog_reply(&command.request_id, "Accepted", now())
        .unwrap();
    deliver_once(&db, &mut cache).await.unwrap();
    db.enqueue_assistant_im_reply(
        &route,
        "synthetic-complete",
        &grant.session_id,
        grant.revision,
        true,
        "Release notes ready",
        now(),
    )
    .unwrap();
    deliver_once(&db, &mut cache).await.unwrap();
    let client = &cache.as_ref().unwrap().client;
    let chat = view.chat_id.unwrap();
    let payloads = sent(&server, platform).await;
    assert_eq!(payloads.len(), 3);
    assert_eq!(body(platform, &payloads[1]), "Accepted");
    assert_eq!(body(platform, &payloads[2]), "Release notes ready");
    if platform == ImPlatform::Qqbot {
        assert_eq!(payloads[1]["msg_id"], "m_3");
        assert!(payloads[2].get("msg_id").is_none());
    }
    if platform == ImPlatform::Wechat {
        assert_eq!(payloads[1]["msg"]["context_token"], "ctx-3");
        assert_eq!(payloads[2]["msg"]["context_token"], "ctx-3");
    }
    let visible = serde_json::to_string(
        &crate::personal_assistant_im::status(db.clone())
            .await
            .unwrap(),
    )
    .unwrap();
    for forbidden in ["ctx-3", "fake-secret", &reference, &line] {
        assert!(!visible.contains(forbidden));
    }
    assert!(db
        .assistant_im_delivery_receipts()
        .unwrap()
        .iter()
        .any(|r| r.state == DeliveryState::Accepted));
    assert!(client
        .submit(
            &db,
            &route,
            chat,
            "Rejected",
            Submission::Attention("synthetic-notice")
        )
        .await
        .is_err());
    db.revoke_assistant_im_pairing().unwrap();
    assert!(client
        .submit(
            &db,
            &route,
            chat,
            "Revoked",
            Submission::Attention("synthetic-notice")
        )
        .await
        .is_err());
    assert_eq!(sent(&server, platform).await.len(), 4);
    credentials::remove(&reference).unwrap();
    assert!(credentials::read_direct(&route).is_err());
    assert!(credentials::WechatState::read(&reference)
        .unwrap()
        .context_token
        .is_empty());
}

use std::sync::atomic::AtomicUsize;

#[tokio::test]
async fn app_and_qr_routes_pair_receive_delegate_reply_and_notify_the_same_private_recipient() {
    let temp = tempfile::tempdir().unwrap();
    ha_core::test_support::with_env_vars_async(&[("HA_DATA_DIR", temp.path())], || async {
        assert_eq!(ha_core::paths::root_dir().unwrap(), temp.path());
        std::fs::create_dir_all(ha_core::paths::credentials_dir().unwrap()).unwrap();
        for platform in [
            ImPlatform::Feishu,
            ImPlatform::Lark,
            ImPlatform::Wechat,
            ImPlatform::Qqbot,
        ] {
            exercise(platform, temp.path()).await;
        }
    })
    .await;
}
