//! Dedicated 1:1 adapters. Native IDs never pass through a numeric parse or
//! truncating hash. The ledger allocates local handles only after checking the
//! full bot + peer + conversation identity and the current pairing generation.
use super::*;
use crate::session::SessionDB;
use anyhow::Result;
use rusqlite::{params, Connection as SqlConnection, OptionalExtension};

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ImPlatform {
    #[default]
    Telegram,
    Feishu,
    Lark,
    Wechat,
    Qqbot,
    Wecom,
    Discord,
    Slack,
    Whatsapp,
    Signal,
    Imessage,
    Line,
    Googlechat,
    Irc,
}

impl ImPlatform {
    pub fn label(self) -> &'static str {
        match self {
            Self::Telegram => "Telegram",
            Self::Feishu => "飞书",
            Self::Lark => "Lark",
            Self::Wechat => "微信",
            Self::Qqbot => "QQ",
            Self::Wecom => "企业微信",
            Self::Discord => "Discord",
            Self::Slack => "Slack",
            Self::Whatsapp => "WhatsApp",
            Self::Signal => "Signal",
            Self::Imessage => "iMessage",
            Self::Line => "LINE",
            Self::Googlechat => "Google Chat",
            Self::Irc => "IRC",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Telegram => "telegram",
            Self::Feishu => "feishu",
            Self::Lark => "lark",
            Self::Wechat => "wechat",
            Self::Qqbot => "qqbot",
            Self::Wecom => "wecom",
            Self::Discord => "discord",
            Self::Slack => "slack",
            Self::Whatsapp => "whatsapp",
            Self::Signal => "signal",
            Self::Imessage => "imessage",
            Self::Line => "line",
            Self::Googlechat => "googlechat",
            Self::Irc => "irc",
        }
    }

    // Feishu and Lark can be selected with either the domain or its alias.
    // Never let an alias acquire the same bot for a different purpose.
    fn purpose_key(self) -> &'static str {
        if self == Self::Lark {
            Self::Feishu.key()
        } else {
            self.key()
        }
    }

    pub fn valid_subject(self, id: &str) -> bool {
        match self {
            Self::Telegram => false,
            Self::Feishu | Self::Lark => id.starts_with("cli_") && safe_id(id),
            Self::Wechat | Self::Wecom => safe_id(id),
            Self::Qqbot | Self::Discord => decimal_id(id),
            Self::Slack => slack_id(id, &['A']),
            Self::Whatsapp | Self::Signal => phone(id),
            Self::Imessage => id == "macos",
            Self::Line => line_user(id),
            Self::Googlechat => safe_id(id) && !id.contains('@'),
            Self::Irc => id.split_once('@').is_some_and(|(nick, host)| {
                irc_name(nick)
                    && safe_id(host)
                    && !host.contains('@')
                    && id == id.to_ascii_lowercase()
            }),
        }
    }
}

fn decimal_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && !id.starts_with('0')
        && id.bytes().all(|b| b.is_ascii_digit())
}

fn phone(id: &str) -> bool {
    id.strip_prefix('+')
        .is_some_and(|n| decimal_id(n) && (6..=15).contains(&n.len()))
}

fn slack_id(id: &str, prefixes: &[char]) -> bool {
    id.starts_with(prefixes)
        && (2..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn line_user(id: &str) -> bool {
    id.strip_prefix('U')
        .is_some_and(|digits| digits.len() == 32 && digits.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn irc_name(id: &str) -> bool {
    (1..=48).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphabetic()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn whatsapp_user(id: &str) -> bool {
    let local = match id.split_once('@') {
        Some((value, "s.whatsapp.net" | "lid" | "c.us")) => value,
        Some(_) => return false,
        None => id.strip_prefix('+').unwrap_or(id),
    };
    decimal_id(local) && (6..=24).contains(&local.len())
}

fn imessage_user(id: &str) -> bool {
    phone(id)
        || (id.len() <= 254
            && id.split_once('@').is_some_and(|(local, host)| {
                !local.is_empty()
                    && local
                        .bytes()
                        .all(|v| v.is_ascii_alphanumeric() || b"._+-".contains(&v))
                    && host.contains('.')
                    && host
                        .bytes()
                        .all(|v| v.is_ascii_alphanumeric() || b".-".contains(&v))
            }))
}

/// Only the owner sees these identifiers. Credentials, QR handles and iLink
/// context tokens are never part of this serializable value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectPeer {
    pub user: String,
    pub chat: String,
    pub tenant: Option<String>,
}

/// The host selects the kind of delivery. Native message IDs come from the ledger.
#[derive(Clone)]
pub enum DirectMessageSource {
    Pairing,
    Dialog(String),
    Attention(String),
}

pub struct DirectInput {
    pub peer: DirectPeer,
    pub message_id: String,
    pub parent_id: Option<String>,
    pub sent_at: i64,
    pub text: String,
}

fn safe_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-@.".contains(&b))
        && !matches!(value, "." | "..")
}

fn valid_message_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 512 && value.bytes().all(|b| b.is_ascii_graphic())
}

impl DirectPeer {
    pub fn valid_for(&self, platform: ImPlatform) -> bool {
        let direct = self.user == self.chat && self.tenant.is_none();
        match platform {
            ImPlatform::Telegram => false,
            ImPlatform::Feishu | ImPlatform::Lark => {
                self.chat.starts_with("oc_")
                    && safe_id(&self.chat)
                    && self.user.starts_with("ou_")
                    && safe_id(&self.user)
                    && self.tenant.as_deref().is_some_and(safe_id)
            }
            ImPlatform::Wechat | ImPlatform::Qqbot | ImPlatform::Wecom => {
                direct && safe_id(&self.user)
            }
            ImPlatform::Discord => {
                self.tenant.is_none()
                    && decimal_id(&self.user)
                    && decimal_id(&self.chat)
                    && self.user != self.chat
            }
            ImPlatform::Slack => {
                slack_id(&self.user, &['U', 'W'])
                    && slack_id(&self.chat, &['D'])
                    && self
                        .tenant
                        .as_deref()
                        .is_some_and(|team| slack_id(team, &['T']))
            }
            ImPlatform::Whatsapp => direct && whatsapp_user(&self.user),
            ImPlatform::Signal => {
                direct
                    && uuid::Uuid::parse_str(&self.user)
                        .is_ok_and(|id| !id.is_nil() && id.to_string() == self.user)
            }
            ImPlatform::Imessage => direct && imessage_user(&self.user),
            ImPlatform::Line => direct && line_user(&self.user),
            ImPlatform::Googlechat => {
                self.tenant.is_none()
                    && self.user.strip_prefix("users/").is_some_and(decimal_id)
                    && self
                        .chat
                        .strip_prefix("spaces/")
                        .is_some_and(|s| safe_id(s) && !s.contains(['.', '@']))
            }
            ImPlatform::Irc => {
                direct && irc_name(&self.user) && self.user == self.user.to_ascii_lowercase()
            }
        }
    }
}

// Above Telegram's 52 significant bits, still exactly representable by JS.
// A local handle is never displayed as a platform receipt or used for routing.
pub(super) const HANDLE_BASE: i64 = 1_i64 << 52;

fn handle(row: i64) -> Result<i64> {
    if !(1..HANDLE_BASE).contains(&row) {
        return Err(AssistantImError::Unavailable.into());
    }
    Ok(HANDLE_BASE + row)
}

pub(super) fn migrate(conn: &SqlConnection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS assistant_im_direct_bots (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            platform TEXT NOT NULL,
            subject TEXT NOT NULL,
            purpose TEXT NOT NULL,
            UNIQUE(platform, subject)
        );
        CREATE TABLE IF NOT EXISTS assistant_im_direct_messages (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            bot_id INTEGER NOT NULL,
            peer_key TEXT NOT NULL,
            direction TEXT NOT NULL,
            native_id TEXT NOT NULL,
            connection_id TEXT NOT NULL,
            generation INTEGER NOT NULL,
            request_id TEXT,
            observed_at INTEGER NOT NULL,
            UNIQUE(bot_id, peer_key, direction, native_id)
        );
        CREATE INDEX IF NOT EXISTS assistant_im_direct_request ON assistant_im_direct_messages(request_id);
        CREATE INDEX IF NOT EXISTS assistant_im_direct_age ON assistant_im_direct_messages(observed_at);"
    )?;
    Ok(())
}

/// Both roles are sticky even after an account is removed. There is no
/// ordinary account id here: ordinary account lifecycle stays with channels.
pub(super) fn claim(
    conn: &SqlConnection,
    platform: ImPlatform,
    subject: &str,
    purpose: BotPurpose,
) -> Result<i64> {
    if !platform.valid_subject(subject) {
        return Err(AssistantImError::InvalidInput.into());
    }
    let key = platform.purpose_key();
    conn.execute(
        "INSERT INTO assistant_im_direct_bots(platform,subject,purpose) VALUES(?1,?2,?3)
         ON CONFLICT(platform,subject) DO NOTHING",
        params![key, subject, purpose.as_str()],
    )?;
    let (id, existing): (i64, String) = conn.query_row(
        "SELECT id,purpose FROM assistant_im_direct_bots WHERE platform=?1 AND subject=?2",
        params![key, subject],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if existing != purpose.as_str() {
        return Err(AssistantImError::IdentityInUse.into());
    }
    handle(id)
}

pub(super) enum Normalized {
    Input(TelegramInput, DirectPeer),
    Skip(IngressOutcome),
}

pub(super) fn normalize(
    conn: &SqlConnection,
    state: &Connection,
    input: DirectInput,
    request_id: &str,
    now: i64,
) -> Result<Normalized> {
    let ignored = Normalized::Skip(IngressOutcome::Ignored);
    let view = &state.view;
    let text = input.text.trim();
    if !input.peer.valid_for(view.platform)
        || !valid_message_id(&input.message_id)
        || input
            .parent_id
            .as_deref()
            .is_some_and(|id| !valid_message_id(id))
        || text.is_empty()
        || input.text.len() > MAX_MESSAGE_BYTES
        || input.sent_at < now.saturating_sub(300)
        || input.sent_at > now.saturating_add(30)
    {
        return Ok(ignored);
    }
    let pairing = view.state == PairingState::AwaitingCode;
    if pairing {
        if !text.starts_with(PAIR_COMMAND) || input.parent_id.is_some() {
            return Ok(ignored);
        }
    } else if view.peer.as_ref() != Some(&input.peer)
        || !matches!(
            view.state,
            PairingState::AwaitingConfirmation
                | PairingState::AwaitingActivation
                | PairingState::Active
        )
    {
        return Ok(ignored);
    }
    let key = store::hash(&serde_json::to_string(&input.peer)?);
    // Keep native IDs for quote lookup and QQ passive replies. A redelivery
    // across a re-pair cannot become a new command even under a new grant.
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO assistant_im_direct_messages
         (bot_id,peer_key,direction,native_id,connection_id,generation,request_id,observed_at)
         VALUES(?1,?2,'in',?3,?4,?5,?6,?7)",
        params![
            view.bot_id,
            key,
            input.message_id,
            view.connection_id,
            view.generation,
            request_id,
            input.sent_at
        ],
    )?;
    if inserted == 0 {
        return Ok(Normalized::Skip(IngressOutcome::Duplicate));
    }
    let update_id = handle(conn.last_insert_rowid())?;
    let chat = if pairing {
        update_id
    } else {
        view.chat_id.ok_or(AssistantImError::StaleGeneration)?
    };
    // Phone clients may copy the whole activation bubble. Accept exactly
    // our hint and command, and never pass a pasted pairing code to a model.
    let activation = text
        .strip_prefix(DIRECT_ACTIVATION_HINT)
        .map(str::trim_start)
        .unwrap_or(text);
    let kind = if let Some(code) = text.strip_prefix(PAIR_COMMAND) {
        TelegramInputKind::PairCode(code.to_owned())
    } else if let Some(code) = activation.strip_prefix(DIRECT_ACTIVATE_COMMAND) {
        if input.parent_id.is_some() {
            TelegramInputKind::Ignore
        } else {
            TelegramInputKind::Activate(code.to_owned())
        }
    } else if input.sent_at < state.activated_at
        || text.contains(PAIR_COMMAND.trim_end())
        || text.contains(DIRECT_ACTIVATE_COMMAND.trim_end())
        || text.contains(ACTIVATE_PREFIX)
    {
        TelegramInputKind::Ignore
    } else if let Some(parent) = input.parent_id {
        let row: Option<i64> = conn.query_row(
            "SELECT id FROM assistant_im_direct_messages WHERE bot_id=?1 AND peer_key=?2 AND direction='out'
             AND native_id=?3 AND connection_id=?4 AND generation=?5",
            params![view.bot_id,key,parent,view.connection_id,view.generation], |r| r.get(0),
        ).optional()?;
        match row {
            Some(row) => TelegramInputKind::Reply {
                message_id: update_id,
                reply_to_message_id: handle(row)?,
                text: text.to_owned(),
            },
            None => TelegramInputKind::Ignore,
        }
    } else {
        TelegramInputKind::Message(text.to_owned())
    };
    Ok(Normalized::Input(
        TelegramInput {
            update_id,
            sent_at: Some(input.sent_at),
            user_id: chat,
            chat_id: chat,
            kind,
        },
        input.peer,
    ))
}

impl SessionDB {
    /// Configuration publication holds the process-shared purpose lock.
    /// Missing legacy identities may operate only when this platform has
    /// never been assigned to a private assistant.
    pub fn check_ordinary_direct_bot(
        &self,
        platform: ImPlatform,
        subject: Option<&str>,
    ) -> Result<()> {
        let conn = self.read_conn()?;
        let conflict: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM assistant_im_direct_bots WHERE platform=?1
             AND purpose='personal_assistant' AND (?2 IS NULL OR subject=?2))",
            params![platform.purpose_key(), subject],
            |r| r.get(0),
        )?;
        if conflict {
            return Err(AssistantImError::IdentityInUse.into());
        }
        Ok(())
    }

    /// Check an exclusive consumer before authenticating a socket that
    /// would evict the ordinary worker, without claiming an unverified id.
    pub fn check_assistant_direct_bot(&self, platform: ImPlatform, subject: &str) -> Result<()> {
        if !platform.valid_subject(subject) {
            return Err(AssistantImError::InvalidInput.into());
        }
        let conflict:bool=self.read_conn()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM assistant_im_direct_bots WHERE platform=?1 AND subject=?2 AND purpose='ordinary')",
            params![platform.purpose_key(),subject],|r|r.get(0))?;
        if conflict {
            return Err(AssistantImError::IdentityInUse.into());
        }
        Ok(())
    }

    pub fn claim_ordinary_direct_bot(&self, platform: ImPlatform, subject: &str) -> Result<()> {
        self.with_conn_internal(|conn| {
            claim(conn, platform, subject, BotPurpose::Ordinary).map(|_| ())
        })
    }

    /// The HTTP client calls this only after a platform success response.
    /// iLink acknowledges a client id, not a quotable server message id.
    pub fn record_assistant_direct_receipt(
        &self,
        expected: &PollLease,
        native: &str,
        now: i64,
    ) -> Result<i64> {
        let peer = expected
            .peer
            .as_ref()
            .filter(|peer| peer.valid_for(expected.platform))
            .ok_or(AssistantImError::InvalidInput)?;
        if !valid_message_id(native) {
            return Err(AssistantImError::InvalidInput.into());
        }
        let key = store::hash(&serde_json::to_string(peer)?);
        self.with_conn_internal(|conn| {
            let direction = if matches!(expected.platform, ImPlatform::Wechat | ImPlatform::Wecom | ImPlatform::Imessage) {"ack"} else {"out"};
            conn.execute(
                "INSERT INTO assistant_im_direct_messages(bot_id,peer_key,direction,native_id,connection_id,generation,observed_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![expected.bot_id,key,direction,native,expected.connection_id,expected.generation,now],
            )?;
            handle(conn.last_insert_rowid())
        })
    }

    /// Resolve a passive C2C source by the exact pairing or delivery. Only
    /// interactive attention items have im_reply_id. A scheduled notice cannot
    /// borrow the ID of a recent command, even in the same private chat.
    pub fn assistant_qq_reply_id(
        &self,
        expected: &PollLease,
        source: DirectMessageSource,
        now: i64,
    ) -> Result<Option<String>> {
        let conn = self.read_conn()?;
        let state = store::load(&conn)?.ok_or(AssistantImError::Unavailable)?;
        store::check_lease(&state, expected)?;
        if expected.platform != ImPlatform::Qqbot || state.view.peer != expected.peer {
            return Err(AssistantImError::StaleGeneration.into());
        }
        let chat = state.view.chat_id.ok_or(AssistantImError::Unavailable)?;
        let peer = expected
            .peer
            .as_ref()
            .ok_or(AssistantImError::Unavailable)?;
        let key = store::hash(&serde_json::to_string(peer)?);
        let row: Option<i64> = match source {
            DirectMessageSource::Pairing => Some(chat - HANDLE_BASE),
            DirectMessageSource::Dialog(id) => conn.query_row(
                "SELECT m.id FROM assistant_im_deliveries d
                 JOIN assistant_im_direct_messages m ON m.request_id=d.request_id
                 WHERE d.id=?1 AND d.state='submitting' AND d.completion_notice=0
                   AND d.connection_id=?2 AND d.generation=?3 AND d.expires_at>?4 AND m.direction='in'",
                params![id, expected.connection_id, expected.generation, now], |r| r.get(0)
            ).optional()?,
            DirectMessageSource::Attention(id) => conn.query_row(
                "SELECT i.update_id-?1 FROM assistant_attention_deliveries d
                 JOIN assistant_attention_delivery_items item ON item.delivery_id=d.id AND item.ordinal=1
                 JOIN assistant_attention_inbounds i ON i.id=item.im_reply_id
                 WHERE d.id=?2 AND d.route='im' AND d.state='submitting' AND d.expires_at>?3
                   AND d.connection_id=?4 AND d.generation=?5 AND d.chat_id=?6
                   AND i.connection_id=d.connection_id AND i.generation=d.generation
                   AND i.chat_id=d.chat_id AND i.user_id=d.chat_id AND i.cursor_epoch=?7
                   AND i.expires_at>?3 AND i.state IN ('active','selection_required')
                   AND NOT EXISTS(SELECT 1 FROM assistant_attention_delivery_items other
                                  WHERE other.delivery_id=d.id AND other.ordinal<>1)",
                params![HANDLE_BASE,id,now,expected.connection_id,expected.generation,chat,expected.cursor_epoch],
                |r| r.get(0)
            ).optional()?,
        };
        let Some(row) = row else { return Ok(None) };
        conn.query_row(
            "SELECT native_id FROM assistant_im_direct_messages
             WHERE id=?1 AND bot_id=?2 AND connection_id=?3 AND generation=?4
               AND direction='in' AND peer_key=?6 AND observed_at>?5",
            params![
                row,
                expected.bot_id,
                expected.connection_id,
                expected.generation,
                now.saturating_sub(3300),
                key
            ],
            |r| r.get(0),
        )
        .optional()
        .map_err(Into::into)
    }
}
