//! The same private identity fixtures exercise both inbound work and actual
//! attention claims. All names, addresses and accounts are synthetic.
use super::{DirectPeer, ImPlatform};

pub(crate) const PLATFORMS: [(ImPlatform, &str); 13] = [
    (ImPlatform::Feishu, "cli_private"),
    (ImPlatform::Lark, "cli_lark"),
    (ImPlatform::Qqbot, "123456"),
    (ImPlatform::Wechat, "a@im.bot"),
    (ImPlatform::Wecom, "bot_private"),
    (ImPlatform::Discord, "762354839021"),
    (ImPlatform::Slack, "A1234"),
    (ImPlatform::Whatsapp, "+12025550101"),
    (ImPlatform::Signal, "+12025550102"),
    (ImPlatform::Imessage, "macos"),
    (ImPlatform::Line, "U11111111111111111111111111111111"),
    (ImPlatform::Googlechat, "hope-project"),
    (ImPlatform::Irc, "bot@chat.example.org"),
];

pub(crate) fn peer(platform: ImPlatform) -> DirectPeer {
    person(platform, false)
}

pub(crate) fn person(platform: ImPlatform, other: bool) -> DirectPeer {
    let choose = |pair: [&'static str; 2]| pair[usize::from(other)];
    let (user, chat, tenant) = match platform {
        ImPlatform::Feishu | ImPlatform::Lark => (
            choose(["ou_person", "ou_other"]),
            Some(choose(["oc_direct", "oc_other"])),
            Some("tenant_a"),
        ),
        ImPlatform::Discord => (
            choose(["600000001", "600000002"]),
            Some(choose(["1111111", "2222222"])),
            None,
        ),
        ImPlatform::Slack => (choose(["U1", "U2"]), Some(choose(["D1", "D2"])), Some("T1")),
        ImPlatform::Whatsapp => (
            choose(["12025550103@s.whatsapp.net", "12025550104@s.whatsapp.net"]),
            None,
            None,
        ),
        ImPlatform::Signal => (
            choose([
                "11111111-1111-4111-9111-111111111111",
                "22222222-2222-4222-8222-222222222222",
            ]),
            None,
            None,
        ),
        ImPlatform::Imessage => (
            choose(["owner@example.org", "other@example.org"]),
            None,
            None,
        ),
        ImPlatform::Line => (
            choose([
                "U22222222222222222222222222222222",
                "U33333333333333333333333333333333",
            ]),
            None,
            None,
        ),
        ImPlatform::Googlechat => (
            choose(["users/123", "users/456"]),
            Some(choose(["spaces/dm", "spaces/other"])),
            None,
        ),
        ImPlatform::Wechat | ImPlatform::Qqbot | ImPlatform::Wecom | ImPlatform::Irc => {
            (choose(["person", "other"]), None, None)
        }
        ImPlatform::Telegram => unreachable!(),
    };
    let peer = DirectPeer {
        user: user.into(),
        chat: chat.unwrap_or(user).into(),
        tenant: tenant.map(String::from),
    };
    assert!(peer.valid_for(platform), "{platform:?}");
    peer
}
