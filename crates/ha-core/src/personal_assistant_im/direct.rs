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
    Wechat,
    Qqbot,
}

impl ImPlatform {
    pub fn label(self) -> &'static str {
        match self {
            Self::Telegram => "Telegram",
            Self::Feishu => "飞书",
            Self::Wechat => "微信",
            Self::Qqbot => "QQ",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Telegram => "telegram",
            Self::Feishu => "feishu",
            Self::Wechat => "wechat",
            Self::Qqbot => "qqbot",
        }
    }

    pub fn valid_subject(self, id: &str) -> bool {
        match self {
            Self::Telegram => false,
            Self::Feishu => id.starts_with("cli_") && safe_id(id),
            Self::Wechat => safe_id(id),
            Self::Qqbot => {
                !id.is_empty()
                    && id.len() <= 32
                    && !id.starts_with('0')
                    && id.bytes().all(|b| b.is_ascii_digit())
            }
        }
    }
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
        safe_id(&self.user)
            && safe_id(&self.chat)
            && match platform {
                ImPlatform::Telegram => false,
                ImPlatform::Feishu => {
                    self.chat.starts_with("oc_")
                        && self.user.starts_with("ou_")
                        && self.tenant.as_deref().is_some_and(safe_id)
                }
                ImPlatform::Wechat | ImPlatform::Qqbot => {
                    self.user == self.chat && self.tenant.is_none()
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
    let key = platform.key();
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
    } else if let Some(code) = activation.strip_prefix("/ha_activate ") {
        if input.parent_id.is_some() {
            TelegramInputKind::Ignore
        } else {
            TelegramInputKind::Activate(code.to_owned())
        }
    } else if input.sent_at < state.activated_at
        || text.contains("/ha_pair")
        || text.contains("/ha_activate")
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
            params![platform.key(), subject],
            |r| r.get(0),
        )?;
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
            let direction = if expected.platform == ImPlatform::Wechat {"ack"} else {"out"};
            conn.execute(
                "INSERT INTO assistant_im_direct_messages(bot_id,peer_key,direction,native_id,connection_id,generation,observed_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![expected.bot_id,key,direction,native,expected.connection_id,expected.generation,now],
            )?;
            handle(conn.last_insert_rowid())
        })
    }

    /// Anchor activation to its pair message and ordinary replies to their
    /// exact command. A scheduled notice never borrows a recent incoming ID.
    pub fn assistant_qq_reply_id(
        &self,
        expected: &PollLease,
        delivery: Option<&str>,
        now: i64,
    ) -> Result<Option<String>> {
        let conn = self.read_conn()?;
        let state = store::load(&conn)?.ok_or(AssistantImError::Unavailable)?;
        store::check_lease(&state, expected)?;
        if expected.platform != ImPlatform::Qqbot || state.view.peer != expected.peer {
            return Err(AssistantImError::StaleGeneration.into());
        }
        let chat = state.view.chat_id.ok_or(AssistantImError::Unavailable)?;
        Ok(conn.query_row(
            "SELECT m.native_id FROM assistant_im_direct_messages m WHERE m.connection_id=?1 AND m.generation=?2
             AND m.direction='in' AND m.observed_at>?3 AND ((?4 IS NULL AND m.id=?5)
             OR EXISTS(SELECT 1 FROM assistant_im_deliveries d WHERE d.id=?4 AND d.state='submitting'
             AND d.completion_notice=0 AND d.request_id=m.request_id))",
            params![expected.connection_id,expected.generation,now.saturating_sub(3300),delivery,chat-HANDLE_BASE],
            |r| r.get(0),
        ).optional()?)
    }
}
