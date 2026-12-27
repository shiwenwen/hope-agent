use anyhow::Result;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::Mutex;

use super::types::{
    ChannelSessionInfo, MessageRole, NewMessage, SessionKind, SessionMemoryPolicy,
    SessionMemoryPolicyValue, SessionMessage, SessionMeta, UnreadSessionTarget,
};

/// Token snapshot for the latest persisted assistant row of a session.
/// Powers `/status`'s Context usage + Cache info panels in a single read.
#[derive(Debug, Clone, Default)]
pub struct LastAssistantTokens {
    /// Cumulative input tokens for the turn (legacy fallback for context fill).
    pub tokens_in: Option<i64>,
    /// Last-round input tokens — preferred for context-window fill.
    pub tokens_in_last: Option<i64>,
    /// Cache-write tokens for the most recent API round in the turn.
    pub tokens_cache_creation: Option<i64>,
    /// Cache-read tokens for the most recent API round in the turn.
    pub tokens_cache_read: Option<i64>,
    /// Model id stamped on the row (for context-window lookup when the
    /// active selection has changed mid-session).
    pub model: Option<String>,
}

// ── Database Manager ─────────────────────────────────────────────

/// Number of read-only connections in the pool (mirrors the memory backend).
const READ_POOL_SIZE: usize = 4;

#[derive(Clone, Copy)]
enum SessionDbOpenMode {
    Durable,
    #[cfg(any(test, feature = "test-support"))]
    EphemeralTest,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ForkMode {
    FirstClass,
    SideChat,
}

impl SessionDbOpenMode {
    fn configure_writer(self, conn: &Connection) -> Result<()> {
        match self {
            Self::Durable => {
                // Stream journals acknowledge user-visible deltas only after
                // SQLite reports a durable commit. FULL is required here:
                // NORMAL may lose the newest WAL frames after an OS/power
                // failure even though COMMIT returned successfully.
                conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")?;
            }
            #[cfg(any(test, feature = "test-support"))]
            Self::EphemeralTest => {
                // These databases still use a real file so the read-only pool
                // observes the writer, but their contents are disposable. Keep
                // journals and temporary tables in memory and skip fsyncs;
                // persistence/reopen/locking tests deliberately use `open()`.
                conn.execute_batch(
                    "PRAGMA journal_mode=MEMORY;
                     PRAGMA synchronous=OFF;
                     PRAGMA temp_store=MEMORY;",
                )?;
            }
        }
        Ok(())
    }
}

pub struct SessionDB {
    /// Exclusive write connection — also the *only* connection used by every
    /// write path, read-write transaction, and external module that touches
    /// `.conn` directly (channel/db.rs, session/tasks.rs, session_title.rs,
    /// agent/migration.rs). Migrations run here at open().
    pub(crate) conn: Mutex<Connection>,
    /// Pool of READ_ONLY connections for the hottest pure-read methods
    /// (message loads, FTS search, sidebar list). With WAL these run
    /// concurrently with the writer instead of serializing on one mutex, so a
    /// streaming write no longer blocks the UI's sidebar/message reads.
    readers: Vec<Mutex<Connection>>,
    /// Round-robin cursor into `readers`.
    reader_idx: AtomicUsize,
    pub(super) direct_turn_locks_dir: PathBuf,
}

/// Log at `app_info!` when `align_window_to_user_boundary` extends a page by
/// more than this many rows. Signals that a single user turn spans far more
/// DB rows than the requested page size — useful for tuning PAGE_SIZE and
/// deciding when virtual scrolling becomes necessary.
const LARGE_TURN_EXTENSION_LOG_THRESHOLD: usize = 200;

fn provider_history_item_is_user(value: &serde_json::Value) -> bool {
    value.get("role").and_then(serde_json::Value::as_str) == Some("user")
}

fn provider_history_contains_text(value: &serde_json::Value, expected: &str) -> bool {
    match value {
        serde_json::Value::String(text) => text == expected,
        serde_json::Value::Array(items) => items
            .iter()
            .any(|item| provider_history_contains_text(item, expected)),
        serde_json::Value::Object(fields) => fields
            .values()
            .any(|item| provider_history_contains_text(item, expected)),
        _ => false,
    }
}

/// Remove only the edited prompt suffix from provider-native history. Some
/// adapters merge consecutive user prompts into a single top-level user item;
/// in that case preserve the earlier prefix instead of truncating the whole
/// item. Ambiguous legacy shapes fail closed.
fn rewind_provider_context_before_user(
    context_json: &str,
    expected_content: &str,
    require_user_at_end: bool,
) -> Result<String> {
    let mut history: Vec<serde_json::Value> =
        serde_json::from_str(context_json).map_err(|error| {
            anyhow::anyhow!("cannot parse provider context for message edit: {error}")
        })?;
    let Some(user_index) = history.iter().rposition(provider_history_item_is_user) else {
        anyhow::bail!("provider context has no user boundary for message edit");
    };
    if require_user_at_end && user_index + 1 != history.len() {
        anyhow::bail!("provider context checkpoint is not positioned at the edited user prompt");
    }
    let expected = expected_content.trim();
    if expected.is_empty() {
        anyhow::bail!("provider context cannot safely rewind an empty edited message");
    }
    let user_item = &mut history[user_index];
    let content = user_item
        .get_mut("content")
        .ok_or_else(|| anyhow::anyhow!("provider context user item has no content"))?;
    let remove_whole_item = match content {
        serde_json::Value::String(text) => {
            let exact = text == expected_content || text == expected;
            if exact {
                true
            } else {
                let raw_suffix = format!("\n\n{expected_content}");
                let trimmed_suffix = format!("\n\n{expected}");
                let prefix_len = text
                    .strip_suffix(&raw_suffix)
                    .or_else(|| text.strip_suffix(&trimmed_suffix))
                    .map(str::len)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "provider context user boundary does not match the edited message"
                        )
                    })?;
                text.truncate(prefix_len);
                false
            }
        }
        serde_json::Value::Array(items) => {
            if items.len() == 1
                && (provider_history_contains_text(&items[0], expected_content)
                    || provider_history_contains_text(&items[0], expected))
            {
                true
            } else {
                anyhow::bail!(
                    "provider context has an ambiguous multi-part user boundary for message edit"
                );
            }
        }
        _ => anyhow::bail!("provider context user content has an unsupported shape"),
    };
    history.truncate(if remove_whole_item {
        user_index
    } else {
        user_index + 1
    });
    serde_json::to_string(&history)
        .map_err(|error| anyhow::anyhow!("cannot serialize rewound provider context: {error}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnreadDomain {
    Regular,
    PersonalAssistant,
    Channel,
    Cron,
}

impl UnreadDomain {
    fn as_str(self) -> &'static str {
        match self {
            Self::Regular => "regular",
            Self::PersonalAssistant => "personal_assistant",
            Self::Channel => "channel",
            Self::Cron => "cron",
        }
    }
}

fn unread_domain_for_session(conn: &Connection, session_id: &str) -> Result<Option<UnreadDomain>> {
    let session = conn
        .query_row(
            "SELECT is_cron, parent_session_id, incognito, kind
               FROM sessions WHERE id = ?1",
            params![session_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)? != 0,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, i64>(2)? != 0,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((is_cron, parent_session_id, incognito, kind)) = session else {
        return Ok(None);
    };
    if is_cron {
        return Ok(Some(UnreadDomain::Cron));
    }
    if parent_session_id.is_none() && !incognito && kind == SessionKind::PersonalAssistant.as_str()
    {
        return Ok(Some(UnreadDomain::PersonalAssistant));
    }
    if parent_session_id.is_some() || incognito || kind != SessionKind::Regular.as_str() {
        return Ok(None);
    }

    // ChannelDB owns this table and a few isolated SessionDB tests do not
    // migrate it. In that narrow case the session is safely treated as regular.
    let is_channel = conn
        .query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM channel_conversations WHERE session_id = ?1
             )",
            params![session_id],
            |row| row.get::<_, i64>(0),
        )
        .map(|value| value != 0)
        .unwrap_or(false);
    Ok(Some(if is_channel {
        UnreadDomain::Channel
    } else {
        UnreadDomain::Regular
    }))
}

pub(super) fn insert_message_row(
    conn: &Connection,
    session_id: &str,
    msg: &NewMessage,
    timestamp: &str,
) -> Result<i64> {
    conn.execute(
        "INSERT INTO messages (session_id, role, content, timestamp,
            attachments_meta, model, tokens_in, tokens_out, reasoning_effort,
            tool_call_id, tool_name, tool_arguments, tool_result,
            tool_duration_ms, is_error, thinking, ttft_ms, tokens_in_last,
            tokens_cache_creation, tokens_cache_read, tool_metadata, stream_status, source,
            queue_request_id, persistence_run_id, logical_block_seq)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)",
        params![
            session_id,
            msg.role.as_str(),
            msg.content,
            timestamp,
            msg.attachments_meta,
            msg.model,
            msg.tokens_in,
            msg.tokens_out,
            msg.reasoning_effort,
            msg.tool_call_id,
            msg.tool_name,
            msg.tool_arguments,
            msg.tool_result,
            msg.tool_duration_ms,
            msg.is_error.map(|value| if value { 1i64 } else { 0i64 }),
            msg.thinking,
            msg.ttft_ms,
            msg.tokens_in_last,
            msg.tokens_cache_creation,
            msg.tokens_cache_read,
            msg.tool_metadata,
            msg.stream_status,
            msg.source,
            msg.queue_request_id,
            msg.persistence_run_id,
            msg.logical_block_seq,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

fn injection_user_msg_exists(conn: &Connection, session_id: &str, run_id: &str) -> Result<bool> {
    Ok(injection_user_msg_id(conn, session_id, run_id)?.is_some())
}

fn injection_user_msg_id(conn: &Connection, session_id: &str, run_id: &str) -> Result<Option<i64>> {
    let mut stmt = conn.prepare(
        "SELECT id FROM messages
         WHERE session_id = ?1
           AND role = 'user'
           AND attachments_meta LIKE ?2
         ORDER BY id DESC
         LIMIT 1",
    )?;
    // The attachments_meta JSON always renders run_id as a bare string
    // key-value pair. Matching the quoted form avoids false positives from
    // tokens that happen to contain the id as a substring.
    let pattern = format!("%\"run_id\":\"{}\"%", run_id);
    stmt.query_row(params![session_id, pattern], |row| row.get(0))
        .optional()
        .map_err(Into::into)
}

/// Notify every connected UI that the durable read state may have changed.
/// `domain` is an invalidation hint only; consumers still re-query their own
/// authoritative aggregate instead of trusting an event count.
fn emit_unread_changed(session_id: Option<&str>, domain: Option<UnreadDomain>) {
    if let Some(bus) = crate::get_event_bus() {
        // The private Home is a singleton. Only its owner projection needs an
        // invalidation, never a session identifier in the broadcast.
        let session_id = session_id.filter(|_| domain != Some(UnreadDomain::PersonalAssistant));
        bus.emit(
            "session:unread_changed",
            serde_json::json!({
                "sessionId": session_id,
                "domain": domain.map(UnreadDomain::as_str),
            }),
        );
    }
}

impl SessionDB {
    /// 锁内闭包连接访问——**crate 内部专用**（design_threads 等 kernel
    /// 模块的类型化方法实现体）。不对特征 crate 暴露：核心库 schema 不做
    /// 跨 crate 隐式 API，特征侧一律走类型化方法。
    pub(crate) fn with_conn_internal<R>(
        &self,
        f: impl FnOnce(&Connection) -> anyhow::Result<R>,
    ) -> anyhow::Result<R> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        f(&conn)
    }

    /// Emit the usual unread invalidation after an assistant row was committed
    /// by a transaction implemented outside `append_message`.
    pub(crate) fn notify_assistant_persisted(&self, session_id: &str) {
        let domain = self
            .conn
            .lock()
            .ok()
            .and_then(|conn| unread_domain_for_session(&conn, session_id).ok().flatten());
        if let Some(domain) = domain {
            emit_unread_changed(Some(session_id), Some(domain));
        }
    }
}

/// Strict SQL whitelist for one user-facing regular conversation. Every
/// aggregate, list flag, project rollup, reveal target, and bulk-read mutation
/// must compose this helper rather than spelling the scope again.
pub(crate) fn regular_session_scope_sql(session_alias: &str) -> String {
    format!(
        "{session_alias}.is_cron = 0
         AND {session_alias}.parent_session_id IS NULL
         AND {session_alias}.incognito = 0
         AND {session_alias}.archived_at IS NULL
         AND {session_alias}.kind = 'regular'
         AND NOT EXISTS (
             SELECT 1 FROM channel_conversations cc_regular_scope
              WHERE cc_regular_scope.session_id = {session_alias}.id
         )"
    )
}

/// Session-level unread flag: one or many unread assistant rows both yield 1.
pub(crate) fn regular_unread_exists_sql(session_alias: &str) -> String {
    format!(
        "EXISTS (
             SELECT 1 FROM messages m_regular_unread
              WHERE m_regular_unread.session_id = {session_alias}.id
                AND m_regular_unread.id > COALESCE({session_alias}.last_read_message_id, 0)
                AND m_regular_unread.role = 'assistant'
                AND COALESCE(m_regular_unread.source, 'desktop') != 'channel'
         )"
    )
}

pub(crate) fn regular_unread_predicate_sql(session_alias: &str) -> String {
    format!(
        "{} AND {}",
        regular_session_scope_sql(session_alias),
        regular_unread_exists_sql(session_alias)
    )
}

/// Scheduled is a filtered projection over two generations of the same
/// Session read watermark: hidden legacy `is_cron` rows and ordinary
/// conversations whose display-only origin is `cron`.
fn scheduled_session_scope_sql(session_alias: &str) -> String {
    let valid_origin = format!(
        "CASE WHEN json_valid({session_alias}.origin_json) \
              THEN {session_alias}.origin_json ELSE NULL END"
    );
    format!(
        "{session_alias}.archived_at IS NULL
         AND (
             {session_alias}.is_cron = 1
             OR (
                 {}
                 AND json_extract({valid_origin}, '$.kind') = 'cron'
             )
         )",
        regular_session_scope_sql(session_alias)
    )
}

fn scheduled_unread_exists_sql(session_alias: &str) -> String {
    format!(
        "EXISTS (
             SELECT 1 FROM messages m_scheduled_unread
              WHERE m_scheduled_unread.session_id = {session_alias}.id
                AND m_scheduled_unread.id > COALESCE({session_alias}.last_read_message_id, 0)
                AND m_scheduled_unread.role = 'assistant'
                AND (
                    {session_alias}.is_cron = 1
                    OR COALESCE(m_scheduled_unread.source, 'desktop') != 'channel'
                )
         )"
    )
}

/// Shared SELECT for every query that hydrates a full `SessionMeta`. Column
/// positions are locked to the parser in `SessionDB::row_to_session_meta`;
/// when adding a column, append it and update both the mapper and tests.
fn session_meta_select() -> String {
    let regular_scope = regular_session_scope_sql("s");
    let regular_unread = regular_unread_exists_sql("s");
    format!(
        "SELECT s.id, s.title, s.agent_id, s.provider_id, s.provider_name, s.model_id,
           s.created_at, s.updated_at,
           (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id) as msg_count,
           CASE WHEN {regular_scope} THEN {regular_unread} ELSE 0 END as unread_count,
           EXISTS(
             SELECT 1 FROM messages m
             WHERE m.session_id = s.id
               AND m.id = (SELECT MAX(m2.id) FROM messages m2 WHERE m2.session_id = s.id)
               AND m.is_error = 1
           ) as has_error,
           s.is_cron, s.parent_session_id, s.plan_mode, s.project_id, s.permission_mode, s.incognito,
           cc.channel_id, cc.account_id, cc.chat_id, cc.chat_type, cc.sender_name,
           s.working_dir, s.title_source, s.reasoning_effort, s.pinned_at, s.kind,
           CASE WHEN s.is_cron = 0
                  AND s.parent_session_id IS NULL
                  AND s.incognito = 0
                  AND s.archived_at IS NULL
                  AND s.kind = 'regular'
                  AND EXISTS (SELECT 1 FROM channel_conversations cc_unread WHERE cc_unread.session_id = s.id)
                THEN EXISTS(
                  SELECT 1 FROM messages m
                   WHERE m.session_id = s.id
                     AND m.id > COALESCE(s.last_read_message_id, 0)
                     AND m.role = 'assistant'
                     AND COALESCE(m.source, 'desktop') = 'channel'
                ) ELSE 0 END as channel_unread_count,
           s.sandbox_mode, s.temperature, s.runtime_defaults_initialized,
           s.execution_mode, s.workflow_mode,
           s.forked_from_session_id, s.forked_from_message_id,
           (SELECT p.title FROM sessions p WHERE p.id = s.forked_from_session_id) as forked_from_session_title,
           s.archived_at,
           EXISTS(
             SELECT 1 FROM session_autonomy_pauses sap
              WHERE sap.session_id = s.id AND sap.resumed_at IS NULL
           ) as autonomy_paused,
           s.origin_json
     FROM sessions s
     LEFT JOIN channel_conversations cc ON cc.session_id = s.id"
    )
}

impl SessionDB {
    /// Open (or create) the database at the given path, enable WAL mode,
    /// and ensure tables exist.
    pub fn open(db_path: &PathBuf) -> Result<Self> {
        Self::open_with_mode(db_path, SessionDbOpenMode::Durable)
    }

    /// Open a disposable, file-backed database without durability barriers.
    ///
    /// Kept test-only so production call sites cannot accidentally opt out of
    /// WAL + FULL. Tests that exercise reopen, crash recovery, journal mode,
    /// locking, or durability must continue to call [`Self::open`].
    ///
    /// 门控是 `cfg(any(test, feature = "test-support"))` 而不是裸 `cfg(test)`：
    /// 已迁出的特征 crate（ha-dash 的大盘查询测试）要建同构的 fixture 库，而
    /// `cfg(test)` 只在 ha-core 自己编测试时成立。**「生产调用点碰不到它」这条
    /// 意图没有削弱**——`test-support` 与 `crate::test_support` 模块同一档门控，
    /// 生产构建不开启，开了也只有 dev-dependencies 能看见。
    #[cfg(any(test, feature = "test-support"))]
    pub fn open_ephemeral_for_test(db_path: &PathBuf) -> Result<Self> {
        Self::open_with_mode(db_path, SessionDbOpenMode::EphemeralTest)
    }

    /// 测试专用的锁内连接访问——**生产契约未松动**。
    ///
    /// [`Self::with_conn_internal`] 仍是 `pub(crate)`：特征 crate 的生产代码
    /// 一律走类型化方法，核心库 schema 不做跨 crate 隐式 API。但已迁出的特征
    /// crate 要给自己的表造 fixture / 断言行数时，除了原始 SQL 没有别的办法
    /// （ha-eval-runtime 的评测断言、context_retrieval 的 fixture 建表）。
    ///
    /// 门控与 [`Self::open_ephemeral_for_test`] 同档（`test-support` 只出现在
    /// dev-dependencies），因此**生产构建里这个方法根本不存在**——它不能被拿来
    /// 当「绕过类型化方法」的后门。
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_conn_for_test<R>(
        &self,
        f: impl FnOnce(&Connection) -> anyhow::Result<R>,
    ) -> anyhow::Result<R> {
        self.with_conn_internal(f)
    }

    fn open_with_mode(db_path: &PathBuf, mode: SessionDbOpenMode) -> Result<Self> {
        // Ensure parent directory exists
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let conn = Connection::open(db_path)?;

        mode.configure_writer(&conn)?;
        conn.execute_batch("PRAGMA foreign_keys=ON;")?;
        // Wait up to 5s on a busy lock instead of returning SQLITE_BUSY
        // immediately — removes spurious write failures under WAL contention.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;

        // Create tables
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                title TEXT,
                agent_id TEXT NOT NULL DEFAULT 'ha-main',
                provider_id TEXT,
                provider_name TEXT,
                model_id TEXT,
                temperature REAL,
                runtime_defaults_initialized INTEGER NOT NULL DEFAULT 0,
                reasoning_effort TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                context_json TEXT,
                side_snapshot_context_version INTEGER NOT NULL DEFAULT 0,
                context_revision INTEGER NOT NULL DEFAULT 0,
                context_run_id TEXT,
                last_read_message_id INTEGER DEFAULT 0,
                is_cron INTEGER NOT NULL DEFAULT 0,
                parent_session_id TEXT,
                incognito INTEGER NOT NULL DEFAULT 0,
                title_source TEXT NOT NULL DEFAULT 'manual',
                pinned_at TEXT,
                archived_at TEXT,
                origin_json TEXT,
                kind TEXT NOT NULL DEFAULT 'regular',
                execution_mode TEXT NOT NULL DEFAULT 'off',
                workflow_mode TEXT NOT NULL DEFAULT 'off',
                forked_from_session_id TEXT,
                forked_from_message_id INTEGER
            );

            -- Design-space per-project chat threads. Binds a `kind='design'`
            -- session to the design project it iterates on. Truth source in
            -- sessions.db (JOINs sessions/messages for the history picker);
            -- cascades on session delete. `project_id` is a plain column (the
            -- design project row lives in the separate design.db, so no FK) —
            -- design-project deletion tears these sessions down explicitly.
            CREATE TABLE IF NOT EXISTS design_chat_threads (
                session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
                project_id TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_design_chat_threads_project
                ON design_chat_threads(project_id, created_at DESC);

            CREATE TABLE IF NOT EXISTS messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                role TEXT NOT NULL,
                content TEXT NOT NULL DEFAULT '',
                timestamp TEXT NOT NULL,
                attachments_meta TEXT,
                model TEXT,
                tokens_in INTEGER,
                tokens_out INTEGER,
                reasoning_effort TEXT,
                tool_call_id TEXT,
                tool_name TEXT,
                tool_arguments TEXT,
                tool_result TEXT,
                tool_duration_ms INTEGER,
                is_error INTEGER DEFAULT 0,
                ttft_ms INTEGER,
                tokens_in_last INTEGER,
                tokens_cache_creation INTEGER,
                tokens_cache_read INTEGER,
                tool_metadata TEXT,
                source TEXT,
                is_side_snapshot INTEGER NOT NULL DEFAULT 0,
                queue_request_id TEXT,
                persistence_run_id TEXT,
                logical_block_seq INTEGER,
                FOREIGN KEY (session_id) REFERENCES sessions(id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_messages_session_id ON messages(session_id);
            -- Composite index for role-filtered scans within a session
            -- (last assistant token row, future last-user-message lookups).
            CREATE INDEX IF NOT EXISTS idx_messages_session_role ON messages(session_id, role);
            CREATE INDEX IF NOT EXISTS idx_sessions_agent_id ON sessions(agent_id);
            CREATE INDEX IF NOT EXISTS idx_sessions_updated_at ON sessions(updated_at DESC);

            -- Stop is a durable, explicitly resumable pause of session-owned
            -- autonomous controllers. Captured ids ensure Continue cannot
            -- revive work the user paused independently before Stop.
            CREATE TABLE IF NOT EXISTS session_autonomy_pauses (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                goal_id TEXT,
                workflow_run_ids_json TEXT NOT NULL DEFAULT '[]',
                subagent_run_ids_json TEXT NOT NULL DEFAULT '[]',
                created_at TEXT NOT NULL,
                resumed_at TEXT,
                resume_requested_at TEXT,
                resume_global_stop_epoch INTEGER,
                resume_replayed_at TEXT,
                resume_replay_error TEXT,
                global_stop_epoch INTEGER
            );
            CREATE UNIQUE INDEX IF NOT EXISTS idx_session_autonomy_pause_active
                ON session_autonomy_pauses(session_id) WHERE resumed_at IS NULL;
            CREATE INDEX IF NOT EXISTS idx_session_autonomy_pause_session
                ON session_autonomy_pauses(session_id);

            -- Cross-process emergency Stop visibility. This single counter
            -- intentionally carries no session identity, so incognito turns
            -- remain absent from durable stream/journal tables.
            CREATE TABLE IF NOT EXISTS runtime_control_epochs (
                key TEXT PRIMARY KEY,
                epoch INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL
            );
            INSERT OR IGNORE INTO runtime_control_epochs (key, epoch, updated_at)
            VALUES ('global_stop', 0, '1970-01-01T00:00:00Z');

            -- Sub-agent runs
            CREATE TABLE IF NOT EXISTS subagent_runs (
                run_id TEXT PRIMARY KEY,
                parent_session_id TEXT NOT NULL,
                parent_agent_id TEXT NOT NULL,
                child_agent_id TEXT NOT NULL,
                child_session_id TEXT NOT NULL,
                task TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'spawning',
                result TEXT,
                error TEXT,
                depth INTEGER NOT NULL DEFAULT 1,
                model_used TEXT,
                started_at TEXT NOT NULL,
                finished_at TEXT,
                duration_ms INTEGER,
                label TEXT,
                attachment_count INTEGER DEFAULT 0,
                input_tokens INTEGER,
                output_tokens INTEGER,
                continuation_of_run_id TEXT,
                trigger_kind TEXT NOT NULL DEFAULT 'spawn',
                terminal_reason TEXT,
                runner_owner TEXT,
                lease_epoch INTEGER NOT NULL DEFAULT 0,
                last_heartbeat_at TEXT,
                delivery_kind TEXT NOT NULL DEFAULT 'parent',
                launch_spec_json TEXT,
                owner_kind TEXT NOT NULL DEFAULT 'parent_session',
                owner_id TEXT NOT NULL DEFAULT ''
            );
            CREATE INDEX IF NOT EXISTS idx_subagent_parent ON subagent_runs(parent_session_id, started_at DESC);
            CREATE INDEX IF NOT EXISTS idx_subagent_status ON subagent_runs(status);
            CREATE INDEX IF NOT EXISTS idx_subagent_label ON subagent_runs(label);

            -- Live outer provider-recovery state. The immutable run remains
            -- `running`; this side table makes bounded retry/backoff visible to
            -- the parent without rewriting attempt history.
            CREATE TABLE IF NOT EXISTS subagent_provider_recovery (
                run_id TEXT PRIMARY KEY REFERENCES subagent_runs(run_id) ON DELETE CASCADE,
                attempt INTEGER NOT NULL,
                max_attempts INTEGER NOT NULL,
                next_attempt_at TEXT NOT NULL,
                last_error TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            -- Stable child-conversation identity and control-plane ownership.
            -- `subagent_runs` remains the attempt truth source; this table only
            -- owns serialization, fencing, and lifecycle state for the thread.
            CREATE TABLE IF NOT EXISTS subagent_threads (
                thread_id TEXT PRIMARY KEY,
                parent_session_id TEXT NOT NULL,
                parent_agent_id TEXT NOT NULL,
                child_agent_id TEXT NOT NULL,
                depth INTEGER NOT NULL,
                owner_kind TEXT NOT NULL,
                owner_id TEXT NOT NULL,
                lifecycle_state TEXT NOT NULL DEFAULT 'open',
                current_run_id TEXT,
                lease_epoch INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_subagent_threads_parent
                ON subagent_threads(parent_session_id, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_subagent_threads_owner
                ON subagent_threads(owner_kind, owner_id, updated_at DESC);

            -- Durable parent/workflow dispatch provenance. A replay reuses the
            -- dispatch id rather than delivering the same child message twice.
            CREATE TABLE IF NOT EXISTS subagent_dispatches (
                id TEXT PRIMARY KEY,
                thread_id TEXT NOT NULL,
                source_run_id TEXT NOT NULL,
                target_run_id TEXT,
                dispatch_kind TEXT NOT NULL,
                owner_kind TEXT NOT NULL,
                owner_id TEXT NOT NULL,
                message TEXT NOT NULL,
                state TEXT NOT NULL,
                created_at TEXT NOT NULL,
                delivered_at TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_subagent_dispatches_thread
                ON subagent_dispatches(thread_id, created_at DESC);

            -- Durable ordinary-parent result delivery. Workflow and Group
            -- children use their own aggregation/checkpoint paths.
            CREATE TABLE IF NOT EXISTS subagent_result_deliveries (
                run_id TEXT PRIMARY KEY,
                parent_session_id TEXT NOT NULL,
                state TEXT NOT NULL,
                suppress_reason TEXT,
                attempt_count INTEGER NOT NULL DEFAULT 0,
                requested_at TEXT NOT NULL,
                delivered_at TEXT,
                last_error TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_subagent_result_deliveries_pending
                ON subagent_result_deliveries(state, requested_at);

            -- Unified model usage ledger. Dashboard token/cost totals read this
            -- table so non-chat model calls (side_query / embedding / STT /
            -- judge / maintenance) are counted alongside normal chat turns.
            CREATE TABLE IF NOT EXISTS model_usage_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                request_key TEXT UNIQUE,
                timestamp TEXT NOT NULL,
                kind TEXT NOT NULL,
                operation TEXT,
                source TEXT,
                provider_id TEXT,
                provider_name TEXT,
                model_id TEXT,
                session_id TEXT,
                agent_id TEXT,
                input_tokens INTEGER,
                output_tokens INTEGER,
                cache_creation_input_tokens INTEGER,
                cache_read_input_tokens INTEGER,
                duration_ms INTEGER,
                ttft_ms INTEGER,
                success INTEGER NOT NULL DEFAULT 1,
                error TEXT,
                metadata TEXT,
                FOREIGN KEY (session_id) REFERENCES sessions(id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_model_usage_timestamp ON model_usage_events(timestamp);
            CREATE INDEX IF NOT EXISTS idx_model_usage_kind_timestamp ON model_usage_events(kind, timestamp);
            CREATE INDEX IF NOT EXISTS idx_model_usage_session ON model_usage_events(session_id);
            CREATE INDEX IF NOT EXISTS idx_model_usage_provider_model ON model_usage_events(provider_id, model_id);

            -- FTS5 full-text search for message history
            CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
                content,
                content='messages',
                content_rowid='id',
                tokenize='unicode61'
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS messages_trigram_fts USING fts5(
                content,
                content='messages',
                content_rowid='id',
                tokenize='trigram'
            );

            -- Triggers for automatic FTS sync (only user/assistant messages)
            CREATE TRIGGER IF NOT EXISTS messages_fts_ai AFTER INSERT ON messages
            WHEN new.role IN ('user', 'assistant') AND length(new.content) > 0
            BEGIN
                INSERT INTO messages_fts(rowid, content) VALUES (new.id, new.content);
            END;

            CREATE TRIGGER IF NOT EXISTS messages_fts_ad AFTER DELETE ON messages
            WHEN old.role IN ('user', 'assistant') AND length(old.content) > 0
            BEGIN
                INSERT INTO messages_fts(messages_fts, rowid, content) VALUES('delete', old.id, old.content);
            END;

            CREATE TRIGGER IF NOT EXISTS messages_fts_au AFTER UPDATE OF content, role ON messages
            BEGIN
                INSERT INTO messages_fts(messages_fts, rowid, content)
                    SELECT 'delete', old.id, old.content
                    WHERE old.role IN ('user', 'assistant') AND length(old.content) > 0;
                INSERT INTO messages_fts(rowid, content)
                    SELECT new.id, new.content
                    WHERE new.role IN ('user', 'assistant') AND length(new.content) > 0;
            END;

            CREATE TRIGGER IF NOT EXISTS messages_trigram_fts_ai AFTER INSERT ON messages
            WHEN new.role IN ('user', 'assistant') AND length(new.content) > 0
            BEGIN
                INSERT INTO messages_trigram_fts(rowid, content) VALUES (new.id, new.content);
            END;

            CREATE TRIGGER IF NOT EXISTS messages_trigram_fts_ad AFTER DELETE ON messages
            WHEN old.role IN ('user', 'assistant') AND length(old.content) > 0
            BEGIN
                INSERT INTO messages_trigram_fts(messages_trigram_fts, rowid, content) VALUES('delete', old.id, old.content);
            END;

            CREATE TRIGGER IF NOT EXISTS messages_trigram_fts_au AFTER UPDATE OF content, role ON messages
            BEGIN
                INSERT INTO messages_trigram_fts(messages_trigram_fts, rowid, content)
                    SELECT 'delete', old.id, old.content
                    WHERE old.role IN ('user', 'assistant') AND length(old.content) > 0;
                INSERT INTO messages_trigram_fts(rowid, content)
                    SELECT new.id, new.content
                    WHERE new.role IN ('user', 'assistant') AND length(new.content) > 0;
            END;"
        )?;

        // Stop/Continue shipped from development builds before the durable
        // Secondary->Primary resume handoff was added. Keep these probes so a
        // database opened by one of those builds remains recoverable.
        let autonomy_pause_columns = [
            (
                "resume_requested_at",
                "ALTER TABLE session_autonomy_pauses ADD COLUMN resume_requested_at TEXT;",
            ),
            (
                "resume_global_stop_epoch",
                "ALTER TABLE session_autonomy_pauses ADD COLUMN resume_global_stop_epoch INTEGER;",
            ),
            (
                "resume_replayed_at",
                "ALTER TABLE session_autonomy_pauses ADD COLUMN resume_replayed_at TEXT;",
            ),
            (
                "resume_replay_error",
                "ALTER TABLE session_autonomy_pauses ADD COLUMN resume_replay_error TEXT;",
            ),
            (
                "global_stop_epoch",
                "ALTER TABLE session_autonomy_pauses ADD COLUMN global_stop_epoch INTEGER;",
            ),
        ];
        for (column, migration) in autonomy_pause_columns {
            let probe = format!("SELECT {column} FROM session_autonomy_pauses LIMIT 1");
            if conn.prepare(&probe).is_err() {
                conn.execute_batch(migration)?;
            }
        }

        // Sub-agent Thread/Attempt migration. Keep every addition probe-based:
        // users can open databases produced by any earlier minor without a
        // version-table dependency or a destructive rebuild.
        let subagent_run_columns = [
            (
                "continuation_of_run_id",
                "ALTER TABLE subagent_runs ADD COLUMN continuation_of_run_id TEXT;",
            ),
            (
                "trigger_kind",
                "ALTER TABLE subagent_runs ADD COLUMN trigger_kind TEXT NOT NULL DEFAULT 'spawn';",
            ),
            (
                "terminal_reason",
                "ALTER TABLE subagent_runs ADD COLUMN terminal_reason TEXT;",
            ),
            (
                "runner_owner",
                "ALTER TABLE subagent_runs ADD COLUMN runner_owner TEXT;",
            ),
            (
                "lease_epoch",
                "ALTER TABLE subagent_runs ADD COLUMN lease_epoch INTEGER NOT NULL DEFAULT 0;",
            ),
            (
                "last_heartbeat_at",
                "ALTER TABLE subagent_runs ADD COLUMN last_heartbeat_at TEXT;",
            ),
            (
                "delivery_kind",
                "ALTER TABLE subagent_runs ADD COLUMN delivery_kind TEXT NOT NULL DEFAULT 'parent';",
            ),
            (
                "launch_spec_json",
                "ALTER TABLE subagent_runs ADD COLUMN launch_spec_json TEXT;",
            ),
            (
                "owner_kind",
                "ALTER TABLE subagent_runs ADD COLUMN owner_kind TEXT NOT NULL DEFAULT 'parent_session';",
            ),
            (
                "owner_id",
                "ALTER TABLE subagent_runs ADD COLUMN owner_id TEXT NOT NULL DEFAULT '';",
            ),
        ];
        for (column, migration) in subagent_run_columns {
            let probe = format!("SELECT {column} FROM subagent_runs LIMIT 1");
            if conn.prepare(&probe).is_err() {
                conn.execute_batch(migration)?;
            }
        }
        // Historical ordinary subagents were owned by their parent session.
        // Workflow/Team ownership is reconciled after those subsystem tables
        // have been created below.
        conn.execute(
            "UPDATE subagent_runs
                SET owner_id = parent_session_id
              WHERE owner_id = ''",
            [],
        )?;
        // Older schemas relied only on application-level serialization. If a
        // crash/race left duplicate live attempts, settle every non-newest row
        // before installing the database-level invariant; silently refusing to
        // open the user's database would make recovery strictly worse.
        let migration_now = chrono::Utc::now().to_rfc3339();
        conn.execute(
            "WITH ranked AS (
                SELECT run_id,
                       ROW_NUMBER() OVER (
                           PARTITION BY child_session_id
                           ORDER BY started_at DESC, run_id DESC
                       ) AS position
                  FROM subagent_runs
                 WHERE status IN ('queued', 'spawning', 'running')
             )
             UPDATE subagent_runs
                SET status = 'interrupted',
                    terminal_reason = 'process_interrupted',
                    error = COALESCE(error, 'Interrupted while repairing duplicate active attempts'),
                    finished_at = COALESCE(finished_at, ?1)
              WHERE run_id IN (SELECT run_id FROM ranked WHERE position > 1)",
            params![migration_now],
        )?;
        conn.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_subagent_one_active_run_per_thread
                ON subagent_runs(child_session_id)
                WHERE status IN ('queued', 'spawning', 'running');",
        )?;

        // Migration: add is_cron column if missing
        let has_is_cron = conn.prepare("SELECT is_cron FROM sessions LIMIT 1").is_ok();
        if !has_is_cron {
            conn.execute_batch(
                "ALTER TABLE sessions ADD COLUMN is_cron INTEGER NOT NULL DEFAULT 0;",
            )?;
        }

        // Migration: add thinking column to messages if missing
        let has_thinking = conn
            .prepare("SELECT thinking FROM messages LIMIT 1")
            .is_ok();
        if !has_thinking {
            conn.execute_batch("ALTER TABLE messages ADD COLUMN thinking TEXT;")?;
        }

        // Migration: create acp_runs table if missing
        let has_acp_runs = conn.prepare("SELECT run_id FROM acp_runs LIMIT 1").is_ok();
        if !has_acp_runs {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS acp_runs (
                    run_id TEXT PRIMARY KEY,
                    parent_session_id TEXT NOT NULL,
                    backend_id TEXT NOT NULL,
                    external_session_id TEXT,
                    task TEXT NOT NULL,
                    status TEXT NOT NULL DEFAULT 'starting',
                    result TEXT,
                    error TEXT,
                    model_used TEXT,
                    started_at TEXT NOT NULL DEFAULT (datetime('now')),
                    finished_at TEXT,
                    duration_ms INTEGER,
                    input_tokens INTEGER,
                    output_tokens INTEGER,
                    label TEXT,
                    pid INTEGER
                );
                CREATE INDEX IF NOT EXISTS idx_acp_runs_parent ON acp_runs(parent_session_id);
                CREATE INDEX IF NOT EXISTS idx_acp_runs_status ON acp_runs(status);",
            )?;
        }

        // Migration: add ttft_ms column to messages if missing
        let has_ttft_ms = conn.prepare("SELECT ttft_ms FROM messages LIMIT 1").is_ok();
        if !has_ttft_ms {
            conn.execute_batch("ALTER TABLE messages ADD COLUMN ttft_ms INTEGER;")?;
        }

        // Migration: add tokens_in_last column if missing. See
        // ChatUsage::last_input_tokens for the billing-vs-UI split.
        let has_tokens_in_last = conn
            .prepare("SELECT tokens_in_last FROM messages LIMIT 1")
            .is_ok();
        if !has_tokens_in_last {
            conn.execute_batch("ALTER TABLE messages ADD COLUMN tokens_in_last INTEGER;")?;
        }

        // Migration: persist cache-token counts so they survive session reload.
        let has_tokens_cache_creation = conn
            .prepare("SELECT tokens_cache_creation FROM messages LIMIT 1")
            .is_ok();
        if !has_tokens_cache_creation {
            conn.execute_batch("ALTER TABLE messages ADD COLUMN tokens_cache_creation INTEGER;")?;
        }
        let has_tokens_cache_read = conn
            .prepare("SELECT tokens_cache_read FROM messages LIMIT 1")
            .is_ok();
        if !has_tokens_cache_read {
            conn.execute_batch("ALTER TABLE messages ADD COLUMN tokens_cache_read INTEGER;")?;
        }

        // Migration: structured tool side-output metadata (file change diffs,
        // line deltas, etc.) consumed by the right-side diff panel and the
        // tool-call header `+N -M` summary. Older rows stay NULL and the
        // frontend falls back to its pre-diff-panel rendering.
        let has_tool_metadata = conn
            .prepare("SELECT tool_metadata FROM messages LIMIT 1")
            .is_ok();
        if !has_tool_metadata {
            conn.execute_batch("ALTER TABLE messages ADD COLUMN tool_metadata TEXT;")?;
        }

        // Migration: streaming-state column for crash-resilient placeholder
        // rows. `streaming` = being written by an active turn; `completed` =
        // finalized cleanly; `orphaned` = startup sweep saw a leftover
        // streaming row from a previous (crashed) run and has not finalized it
        // yet; `recovered` = startup finalize already preserved that partial.
        // NULL is the legacy value for rows written before this column existed
        // and is treated as `completed` by all readers.
        let has_stream_status = conn
            .prepare("SELECT stream_status FROM messages LIMIT 1")
            .is_ok();
        if !has_stream_status {
            conn.execute_batch(
                "ALTER TABLE messages ADD COLUMN stream_status TEXT;
                 CREATE INDEX IF NOT EXISTS idx_messages_stream_active
                   ON messages(session_id, stream_status)
                   WHERE stream_status = 'streaming';",
            )?;
        }

        // Migration: lowercase `ChatSource` of the caller that drove this turn
        // (`desktop` / `http` / `channel` / `subagent` / `parent_injection` /
        // `cron`). Drives the IM-vs-desktop unread-badge split in `unread_count`
        // and the GUI→IM mirror's user-quote prefix. Legacy rows stay NULL and
        // are treated as `desktop` by readers (`COALESCE(source, 'desktop')`),
        // preserving any existing unread badges. NOTE: cron-session unread is
        // suppressed by `s.is_cron = 0` in the unread subquery, NOT by the source
        // string — don't rely on `source != 'channel'` to hide cron rows.
        let has_source = conn.prepare("SELECT source FROM messages LIMIT 1").is_ok();
        if !has_source {
            conn.execute_batch("ALTER TABLE messages ADD COLUMN source TEXT;")?;
        }

        // Migration: side chats copy the settled transcript as model context,
        // but those rows are not new user/model activity. Keep the provenance
        // on the message so every Dashboard message query can exclude only the
        // copied prefix while still counting turns created inside the side chat.
        let has_is_side_snapshot = conn
            .prepare("SELECT is_side_snapshot FROM messages LIMIT 1")
            .is_ok();
        if !has_is_side_snapshot {
            conn.execute_batch(
                "ALTER TABLE messages ADD COLUMN is_side_snapshot INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        if conn
            .prepare("SELECT side_snapshot_context_version FROM sessions LIMIT 1")
            .is_err()
        {
            conn.execute_batch("ALTER TABLE sessions ADD COLUMN side_snapshot_context_version INTEGER NOT NULL DEFAULT 0;")?;
        }

        // Migration: user-facing session forks. Deliberately separate from
        // `parent_session_id`, which marks hidden sub-agent child sessions.
        let has_forked_from_session_id = conn
            .prepare("SELECT forked_from_session_id FROM sessions LIMIT 1")
            .is_ok();
        if !has_forked_from_session_id {
            conn.execute_batch("ALTER TABLE sessions ADD COLUMN forked_from_session_id TEXT;")?;
        }
        let has_forked_from_message_id = conn
            .prepare("SELECT forked_from_message_id FROM sessions LIMIT 1")
            .is_ok();
        if !has_forked_from_message_id {
            conn.execute_batch("ALTER TABLE sessions ADD COLUMN forked_from_message_id INTEGER;")?;
        }
        // Keep this index after both ALTER migrations. `CREATE TABLE IF NOT
        // EXISTS` does not add columns to an existing database, so creating the
        // index in the bootstrap batch would make old databases fail before
        // they can reach these migrations.
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_sessions_forked_from ON sessions(forked_from_session_id);",
        )?;

        // Migration: reversible conversation archive. NULL means active; a
        // timestamp retains when the user archived the conversation and powers
        // the Settings archive manager's recency ordering.
        let has_archived_at = conn
            .prepare("SELECT archived_at FROM sessions LIMIT 1")
            .is_ok();
        if !has_archived_at {
            conn.execute_batch("ALTER TABLE sessions ADD COLUMN archived_at TEXT;")?;
        }
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_sessions_archived_at
               ON sessions(archived_at DESC)
             WHERE archived_at IS NOT NULL;",
        )?;

        let has_origin_json = conn
            .prepare("SELECT origin_json FROM sessions LIMIT 1")
            .is_ok();
        if !has_origin_json {
            conn.execute_batch("ALTER TABLE sessions ADD COLUMN origin_json TEXT;")?;
        }
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS session_import_sources (
                provider TEXT NOT NULL,
                source_id TEXT NOT NULL,
                session_id TEXT NOT NULL UNIQUE REFERENCES sessions(id) ON DELETE CASCADE,
                content_hash TEXT NOT NULL,
                imported_at TEXT NOT NULL,
                PRIMARY KEY (provider, source_id)
            );
            CREATE TRIGGER IF NOT EXISTS block_imported_session_message_insert
            BEFORE INSERT ON messages
            WHEN EXISTS (SELECT 1 FROM session_import_sources
                         WHERE session_id = NEW.session_id)
                 AND COALESCE(NEW.source, '') != 'codex_import'
            BEGIN
                SELECT RAISE(ABORT, 'imported session is read-only');
            END;",
        )?;

        Self::ensure_model_usage_table(&conn)?;
        const SCHEMA_FLAG_MODEL_USAGE_BACKFILLED: i64 = 0x4;
        let schema_flags: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if schema_flags & SCHEMA_FLAG_MODEL_USAGE_BACKFILLED == 0 {
            Self::backfill_model_usage_from_messages(&conn)?;
            conn.execute_batch(&format!(
                "PRAGMA user_version = {};",
                schema_flags | SCHEMA_FLAG_MODEL_USAGE_BACKFILLED
            ))?;
        }
        Self::ensure_chat_turns_table(&conn)?;
        let has_queue_request_id = conn
            .prepare("SELECT queue_request_id FROM messages LIMIT 1")
            .is_ok();
        if !has_queue_request_id {
            conn.execute_batch("ALTER TABLE messages ADD COLUMN queue_request_id TEXT;")?;
        }
        conn.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_messages_queue_request_id
             ON messages(queue_request_id) WHERE queue_request_id IS NOT NULL;",
        )?;
        let has_persistence_run_id = conn
            .prepare("SELECT persistence_run_id FROM messages LIMIT 1")
            .is_ok();
        if !has_persistence_run_id {
            conn.execute_batch("ALTER TABLE messages ADD COLUMN persistence_run_id TEXT;")?;
        }
        let has_logical_block_seq = conn
            .prepare("SELECT logical_block_seq FROM messages LIMIT 1")
            .is_ok();
        if !has_logical_block_seq {
            conn.execute_batch("ALTER TABLE messages ADD COLUMN logical_block_seq INTEGER;")?;
        }
        let has_context_revision = conn
            .prepare("SELECT context_revision FROM sessions LIMIT 1")
            .is_ok();
        if !has_context_revision {
            conn.execute_batch(
                "ALTER TABLE sessions ADD COLUMN context_revision INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        let has_context_run_id = conn
            .prepare("SELECT context_run_id FROM sessions LIMIT 1")
            .is_ok();
        if !has_context_run_id {
            conn.execute_batch("ALTER TABLE sessions ADD COLUMN context_run_id TEXT;")?;
        }
        conn.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_messages_persistence_block
             ON messages(persistence_run_id, logical_block_seq)
             WHERE persistence_run_id IS NOT NULL AND logical_block_seq IS NOT NULL;",
        )?;
        Self::ensure_stream_persistence_tables(&conn)?;
        let direct_turn_locks_dir = db_path.with_extension("turn-locks");
        std::fs::create_dir_all(&direct_turn_locks_dir)?;
        Self::ensure_turn_message_queue_table(&conn)?;
        // Result/payload/projection rows and guards are all scoped by
        // `sessions.incognito`.
        // Legacy databases do not have that column, so install it at this
        // dependency boundary before any of those schemas read `sessions`.
        let has_incognito = conn
            .prepare("SELECT incognito FROM sessions LIMIT 1")
            .is_ok();
        if !has_incognito {
            conn.execute_batch(
                "ALTER TABLE sessions ADD COLUMN incognito INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        Self::ensure_result_store_tables(&conn)?;
        Self::ensure_request_payload_store_tables(&conn)?;
        Self::ensure_context_projection_tables(&conn)?;
        Self::ensure_context_compaction_recovery_table(&conn)?;
        Self::recover_turn_message_queue(&conn, &direct_turn_locks_dir)?;
        crate::goal::ensure_tables(&conn)?;
        crate::worktree::ensure_tables(&conn)?;
        crate::project_bootstrap::ensure_tables(&conn)?;
        crate::git_control::ensure_tables(&conn)?;
        crate::workflow::ensure_tables(&conn)?;
        crate::review::ensure_tables(&conn)?;
        crate::verification::ensure_tables(&conn)?;
        crate::loop_control::ensure_tables(&conn)?;
        crate::coding_improvement::ensure_tables(&conn)?;
        crate::domain_workflow::ensure_tables(&conn)?;
        crate::domain_quality::ensure_tables(&conn)?;
        crate::domain_eval::ensure_tables(&conn)?;

        // Migration: fix FTS delete trigger — must match INSERT trigger's WHEN clause
        // to avoid "database disk image is malformed" errors during CASCADE delete.
        // The old trigger fired for ALL messages but only user/assistant were indexed.
        conn.execute_batch(
            "DROP TRIGGER IF EXISTS messages_fts_ad;
             CREATE TRIGGER messages_fts_ad AFTER DELETE ON messages
             WHEN old.role IN ('user', 'assistant') AND length(old.content) > 0
             BEGIN
                 INSERT INTO messages_fts(messages_fts, rowid, content) VALUES('delete', old.id, old.content);
             END;
             DROP TRIGGER IF EXISTS messages_fts_au;
             CREATE TRIGGER messages_fts_au AFTER UPDATE OF content, role ON messages
             BEGIN
                 INSERT INTO messages_fts(messages_fts, rowid, content)
                     SELECT 'delete', old.id, old.content
                     WHERE old.role IN ('user', 'assistant') AND length(old.content) > 0;
                 INSERT INTO messages_fts(rowid, content)
                     SELECT new.id, new.content
                     WHERE new.role IN ('user', 'assistant') AND length(new.content) > 0;
             END;
             CREATE VIRTUAL TABLE IF NOT EXISTS messages_trigram_fts USING fts5(
                 content,
                 content='messages',
                 content_rowid='id',
                 tokenize='trigram'
             );
             DROP TRIGGER IF EXISTS messages_trigram_fts_ai;
             CREATE TRIGGER messages_trigram_fts_ai AFTER INSERT ON messages
             WHEN new.role IN ('user', 'assistant') AND length(new.content) > 0
             BEGIN
                 INSERT INTO messages_trigram_fts(rowid, content) VALUES (new.id, new.content);
             END;
             DROP TRIGGER IF EXISTS messages_trigram_fts_ad;
             CREATE TRIGGER messages_trigram_fts_ad AFTER DELETE ON messages
             WHEN old.role IN ('user', 'assistant') AND length(old.content) > 0
             BEGIN
                 INSERT INTO messages_trigram_fts(messages_trigram_fts, rowid, content) VALUES('delete', old.id, old.content);
             END;
             DROP TRIGGER IF EXISTS messages_trigram_fts_au;
             CREATE TRIGGER messages_trigram_fts_au AFTER UPDATE OF content, role ON messages
             BEGIN
                 INSERT INTO messages_trigram_fts(messages_trigram_fts, rowid, content)
                     SELECT 'delete', old.id, old.content
                     WHERE old.role IN ('user', 'assistant') AND length(old.content) > 0;
                 INSERT INTO messages_trigram_fts(rowid, content)
                     SELECT new.id, new.content
                     WHERE new.role IN ('user', 'assistant') AND length(new.content) > 0;
             END;"
        )?;

        // One-time FTS rebuild gate. The original unconditional rebuild fixed a
        // historical "database disk image is malformed" corruption, but it
        // re-scanned every `messages.content` row on *every* open — hundreds of
        // ms to seconds for heavy users, on the synchronous pre-window path.
        //
        // `PRAGMA user_version` is unused elsewhere here (all other migrations
        // are probe-based `SELECT col ... is_ok()`), so we claim it as a bitflag
        // sentinel: bit 0 = "FTS rebuild already run"; bit 1 = "trigram FTS
        // rebuild already run"; bit 2 = "model usage message backfill already
        // run". Future schema versioning can use the remaining bits. The
        // corruption-recovery rebuild in
        // `delete_session` (the only other rebuild caller) is unaffected — it
        // fires on a caught error, not on open.
        const SCHEMA_FLAG_FTS_REBUILT: i64 = 0x1;
        const SCHEMA_FLAG_TRIGRAM_FTS_REBUILT: i64 = 0x2;
        let schema_flags: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let mut next_schema_flags = schema_flags;
        if next_schema_flags & SCHEMA_FLAG_FTS_REBUILT == 0 {
            // Stamp the sentinel ONLY when the rebuild actually succeeded — if a
            // first post-upgrade open hits the very corruption this is meant to
            // heal and the rebuild errors, we must retry on the next open rather
            // than permanently skip it. PRAGMA values can't be parameterized
            // (integer literal in SQL text); the value is a private const.
            if conn
                .execute_batch("INSERT INTO messages_fts(messages_fts) VALUES('rebuild');")
                .is_ok()
            {
                next_schema_flags |= SCHEMA_FLAG_FTS_REBUILT;
            }
        }
        if next_schema_flags & SCHEMA_FLAG_TRIGRAM_FTS_REBUILT == 0 {
            if conn
                .execute_batch(
                    "INSERT INTO messages_trigram_fts(messages_trigram_fts) VALUES('rebuild');",
                )
                .is_ok()
            {
                next_schema_flags |= SCHEMA_FLAG_TRIGRAM_FTS_REBUILT;
            }
        }
        if next_schema_flags != schema_flags {
            conn.execute_batch(&format!("PRAGMA user_version = {};", next_schema_flags))?;
        }

        // Migration: add plan_mode column to sessions if missing
        let has_plan_mode = conn
            .prepare("SELECT plan_mode FROM sessions LIMIT 1")
            .is_ok();
        if !has_plan_mode {
            conn.execute_batch("ALTER TABLE sessions ADD COLUMN plan_mode TEXT DEFAULT 'off';")?;
        }

        // Migration: add plan_steps column for step progress persistence (crash recovery)
        let has_plan_steps = conn
            .prepare("SELECT plan_steps FROM sessions LIMIT 1")
            .is_ok();
        if !has_plan_steps {
            conn.execute_batch("ALTER TABLE sessions ADD COLUMN plan_steps TEXT;")?;
        }

        // Migration: persist `executing_started_at` so `maybe_complete_plan`
        // can scope tasks correctly across session-switch / app-restart. Plain
        // in-memory PlanMeta lost this stamp on `restore_from_db`, falling
        // back to the whole-session task view and letting pre-plan pending
        // tasks deadlock auto-complete.
        let has_plan_exec_started = conn
            .prepare("SELECT plan_executing_started_at FROM sessions LIMIT 1")
            .is_ok();
        if !has_plan_exec_started {
            conn.execute_batch("ALTER TABLE sessions ADD COLUMN plan_executing_started_at TEXT;")?;
        }

        // Migration: exact Plan completion timestamp for Dashboard duration
        // metrics. Existing rows intentionally stay NULL: deriving historical
        // completion from sessions.updated_at would turn an activity proxy into
        // fake precision.
        let has_plan_completed_at = conn
            .prepare("SELECT plan_completed_at FROM sessions LIMIT 1")
            .is_ok();
        if !has_plan_completed_at {
            conn.execute_batch("ALTER TABLE sessions ADD COLUMN plan_completed_at TEXT;")?;
        }

        // Migration: per-session tool_permission_mode so the chat input's
        // toggle (auto / ask_every_time / full_approve) is restored when the
        // user switches back to a historical session. See `SessionMeta`.
        let has_tool_perm_mode = conn
            .prepare("SELECT tool_permission_mode FROM sessions LIMIT 1")
            .is_ok();
        if !has_tool_perm_mode {
            conn.execute_batch(
                "ALTER TABLE sessions ADD COLUMN tool_permission_mode TEXT NOT NULL DEFAULT 'auto';",
            )?;
        }

        // Migration: add project_id column for Project feature.
        let has_project_id = conn
            .prepare("SELECT project_id FROM sessions LIMIT 1")
            .is_ok();
        if !has_project_id {
            conn.execute_batch(
                "ALTER TABLE sessions ADD COLUMN project_id TEXT;
                 CREATE INDEX IF NOT EXISTS idx_sessions_project_id ON sessions(project_id);",
            )?;
        }

        // Migration: add awareness_config_json column for per-session
        // override of the behavior awareness feature.
        let has_awareness_cfg = conn
            .prepare("SELECT awareness_config_json FROM sessions LIMIT 1")
            .is_ok();
        if !has_awareness_cfg {
            conn.execute_batch("ALTER TABLE sessions ADD COLUMN awareness_config_json TEXT;")?;
        }

        // Migration: per-session working directory for directing the model's
        // file operations. On server mode the path lives on the server's FS.
        let has_working_dir = conn
            .prepare("SELECT working_dir FROM sessions LIMIT 1")
            .is_ok();
        if !has_working_dir {
            conn.execute_batch("ALTER TABLE sessions ADD COLUMN working_dir TEXT;")?;
        }

        // Migration: per-session Think / reasoning effort override so the
        // chat input restores the user's choice after switching sessions.
        let has_reasoning_effort = conn
            .prepare("SELECT reasoning_effort FROM sessions LIMIT 1")
            .is_ok();
        if !has_reasoning_effort {
            conn.execute_batch("ALTER TABLE sessions ADD COLUMN reasoning_effort TEXT;")?;
        }

        // NULL temperature is a valid fixed provider-native default, so a
        // separate marker distinguishes it from an old row awaiting snapshot.
        let has_temperature = conn
            .prepare("SELECT temperature FROM sessions LIMIT 1")
            .is_ok();
        if !has_temperature {
            conn.execute_batch("ALTER TABLE sessions ADD COLUMN temperature REAL;")?;
        }
        let has_runtime_defaults_initialized = conn
            .prepare("SELECT runtime_defaults_initialized FROM sessions LIMIT 1")
            .is_ok();
        if !has_runtime_defaults_initialized {
            conn.execute_batch(
                "ALTER TABLE sessions ADD COLUMN runtime_defaults_initialized INTEGER NOT NULL DEFAULT 0;",
            )?;
        }

        // Migration: track who last set the session title so automatic LLM
        // naming never overwrites user/manual titles.
        let has_title_source = conn
            .prepare("SELECT title_source FROM sessions LIMIT 1")
            .is_ok();
        if !has_title_source {
            conn.execute_batch(
                "ALTER TABLE sessions ADD COLUMN title_source TEXT NOT NULL DEFAULT 'manual';",
            )?;
        }

        // Migration: permission system v2 — per-session permission mode
        // (default | smart | yolo) replacing the old `tool_permission_mode`
        // (auto | ask_every_time | full_approve). Clean break — old column
        // stays for forward-compat reads but is no longer the source of truth.
        let has_permission_mode = conn
            .prepare("SELECT permission_mode FROM sessions LIMIT 1")
            .is_ok();
        if !has_permission_mode {
            conn.execute_batch(
                "ALTER TABLE sessions ADD COLUMN permission_mode TEXT NOT NULL DEFAULT 'default';",
            )?;
        }

        // Migration: per-session sandbox mode
        // (off | standard | isolated | workspace | trusted). Existing rows
        // default to `off`, then legacy agents whose default sandbox setting is
        // enabled are backfilled to that effective default so upgrades preserve
        // the old `capabilities.sandbox=true` behavior.
        let has_sandbox_mode = conn
            .prepare("SELECT sandbox_mode FROM sessions LIMIT 1")
            .is_ok();
        if !has_sandbox_mode {
            conn.execute_batch(
                "ALTER TABLE sessions ADD COLUMN sandbox_mode TEXT NOT NULL DEFAULT 'off';",
            )?;
            let mut stmt = conn.prepare("SELECT DISTINCT agent_id FROM sessions")?;
            let agent_ids = stmt
                .query_map([], |row| row.get::<_, String>(0))?
                .filter_map(std::result::Result::ok)
                .collect::<Vec<_>>();
            drop(stmt);
            for agent_id in agent_ids {
                let mode = crate::agent_loader::load_agent(&agent_id)
                    .ok()
                    .map(|def| def.config.capabilities.effective_default_sandbox_mode())
                    .unwrap_or_default();
                if mode.enabled() {
                    conn.execute(
                        "UPDATE sessions SET sandbox_mode = ?1 WHERE agent_id = ?2",
                        params![mode.as_str(), agent_id],
                    )?;
                }
            }
        }

        // Migration: persistent per-session execution mode policy
        // (off | guarded | deep | autonomous). `/mode` writes this value and
        // the system prompt reads it on every chat entry point.
        let has_execution_mode = conn
            .prepare("SELECT execution_mode FROM sessions LIMIT 1")
            .is_ok();
        if !has_execution_mode {
            conn.execute_batch(
                "ALTER TABLE sessions ADD COLUMN execution_mode TEXT NOT NULL DEFAULT 'off';",
            )?;
        }

        // Migration: persistent per-session Workflow Mode policy
        // (off | on | ultracode). `/workflow on` writes this value and the
        // system prompt/tool schema read it on every chat entry point.
        let has_workflow_mode = conn
            .prepare("SELECT workflow_mode FROM sessions LIMIT 1")
            .is_ok();
        if !has_workflow_mode {
            conn.execute_batch(
                "ALTER TABLE sessions ADD COLUMN workflow_mode TEXT NOT NULL DEFAULT 'off';",
            )?;
        }

        // Migration: optional sidebar pin timestamp. NULL means unpinned;
        // non-NULL sorts above normal sessions without changing updated_at.
        let has_pinned_at = conn
            .prepare("SELECT pinned_at FROM sessions LIMIT 1")
            .is_ok();
        if !has_pinned_at {
            conn.execute_batch("ALTER TABLE sessions ADD COLUMN pinned_at TEXT;")?;
        }
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_sessions_pinned_at ON sessions(pinned_at DESC);",
        )?;

        // Migration: session classification (regular | knowledge). Knowledge
        // sessions are the knowledge-space sidebar conversations — persisted but
        // hidden from the main session list / picker. Probe-then-ALTER; fresh
        // DBs already have the column from CREATE TABLE above.
        let has_kind = conn.prepare("SELECT kind FROM sessions LIMIT 1").is_ok();
        if !has_kind {
            conn.execute_batch(
                "ALTER TABLE sessions ADD COLUMN kind TEXT NOT NULL DEFAULT 'regular';",
            )?;
        }

        // Migration: pending ask_user_question groups for resume-after-restart.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS ask_user_questions (
                request_id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                payload TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending',
                timeout_at INTEGER,
                created_at TEXT NOT NULL DEFAULT (datetime('now')),
                answered_at TEXT,
                FOREIGN KEY (session_id) REFERENCES sessions(id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_ask_user_session ON ask_user_questions(session_id);
            CREATE INDEX IF NOT EXISTS idx_ask_user_status ON ask_user_questions(status);",
        )?;

        // Migration: session-scoped task management (TaskV2-style)
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS tasks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                content TEXT NOT NULL,
                active_form TEXT,
                batch_id TEXT,
                status TEXT NOT NULL DEFAULT 'pending',
                created_at TEXT NOT NULL DEFAULT (datetime('now')),
                updated_at TEXT NOT NULL DEFAULT (datetime('now')),
                FOREIGN KEY (session_id) REFERENCES sessions(id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_tasks_session_id ON tasks(session_id);",
        )?;
        let has_active_form = conn
            .prepare("SELECT active_form FROM tasks LIMIT 1")
            .is_ok();
        if !has_active_form {
            conn.execute_batch("ALTER TABLE tasks ADD COLUMN active_form TEXT;")?;
        }
        let has_batch_id = conn.prepare("SELECT batch_id FROM tasks LIMIT 1").is_ok();
        if !has_batch_id {
            conn.execute_batch("ALTER TABLE tasks ADD COLUMN batch_id TEXT;")?;
        }
        // Exact Task completion time. Do not backfill old completed rows from
        // updated_at; coverage is reported separately by the control-plane
        // dashboard so legacy data cannot masquerade as exact history.
        let has_task_completed_at = conn
            .prepare("SELECT completed_at FROM tasks LIMIT 1")
            .is_ok();
        if !has_task_completed_at {
            conn.execute_batch("ALTER TABLE tasks ADD COLUMN completed_at TEXT;")?;
        }

        // Migration: latest IDE / ACP context envelope for a session. This is
        // owner-plane state only: Review Engine and Context Retrieval may read
        // it, but it is never injected as a system instruction.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS session_ide_context (
                session_id TEXT PRIMARY KEY,
                context_json TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                FOREIGN KEY (session_id) REFERENCES sessions(id) ON DELETE CASCADE
            );",
        )?;

        // Migration: Agent Team tables
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS teams (
                team_id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                description TEXT,
                lead_session_id TEXT NOT NULL,
                lead_agent_id TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'active',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                template_id TEXT,
                config_json TEXT DEFAULT '{}'
            );

            CREATE TABLE IF NOT EXISTS team_members (
                member_id TEXT PRIMARY KEY,
                team_id TEXT NOT NULL,
                name TEXT NOT NULL,
                agent_id TEXT NOT NULL DEFAULT 'ha-main',
                role TEXT NOT NULL DEFAULT 'worker',
                status TEXT NOT NULL DEFAULT 'idle',
                run_id TEXT,
                session_id TEXT,
                color TEXT NOT NULL DEFAULT '#3B82F6',
                current_task_id INTEGER,
                model_override TEXT,
                role_description TEXT,
                joined_at TEXT NOT NULL,
                last_active_at TEXT,
                input_tokens INTEGER DEFAULT 0,
                output_tokens INTEGER DEFAULT 0,
                FOREIGN KEY (team_id) REFERENCES teams(team_id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_team_members_team ON team_members(team_id);

            CREATE TABLE IF NOT EXISTS team_messages (
                message_id TEXT PRIMARY KEY,
                team_id TEXT NOT NULL,
                from_member_id TEXT NOT NULL,
                to_member_id TEXT,
                content TEXT NOT NULL,
                message_type TEXT NOT NULL DEFAULT 'chat',
                timestamp TEXT NOT NULL,
                FOREIGN KEY (team_id) REFERENCES teams(team_id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_team_messages_team ON team_messages(team_id, timestamp DESC);

            CREATE TABLE IF NOT EXISTS team_tasks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                team_id TEXT NOT NULL,
                content TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending',
                owner_member_id TEXT,
                priority INTEGER NOT NULL DEFAULT 100,
                blocked_by TEXT DEFAULT '[]',
                blocks TEXT DEFAULT '[]',
                column_name TEXT NOT NULL DEFAULT 'todo',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                FOREIGN KEY (team_id) REFERENCES teams(team_id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_team_tasks_team ON team_tasks(team_id);

            CREATE TABLE IF NOT EXISTS team_templates (
                template_id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                members_json TEXT NOT NULL DEFAULT '[]',
                builtin INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL DEFAULT ''
            );

            -- Phase B'4: Learning event stream. Feeds the Dashboard
            -- Learning tab (skill lifecycle + recall effectiveness) and
            -- the Insights engine. Rows are opaque JSON + a discrete
            -- `kind` so new event types can be added without migrating.
            CREATE TABLE IF NOT EXISTS learning_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                ts INTEGER NOT NULL,
                kind TEXT NOT NULL,
                session_id TEXT,
                ref_id TEXT,
                meta_json TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_learning_events_ts
                ON learning_events(ts);
            CREATE INDEX IF NOT EXISTS idx_learning_events_kind_ts
                ON learning_events(kind, ts);

            -- Persists the per-session set of conditional skills
            -- (SKILL.md `paths:` frontmatter) that have been activated by
            -- the user or model touching a matching file. Survives App restart
            -- so `build_skills_prompt` can keep the skill visible.
            CREATE TABLE IF NOT EXISTS session_skill_activation (
                session_id TEXT NOT NULL,
                skill_name TEXT NOT NULL,
                activated_at TEXT NOT NULL,
                PRIMARY KEY (session_id, skill_name)
            );
            CREATE INDEX IF NOT EXISTS idx_session_skill_activation_session
                ON session_skill_activation(session_id);

            -- Deferred-tool V2: tools loaded through tool_search remain
            -- callable on later turns and after an app restart. Incognito
            -- sessions deliberately never write this table.
            CREATE TABLE IF NOT EXISTS session_tool_activation (
                session_id TEXT NOT NULL,
                tool_name TEXT NOT NULL,
                activated_at TEXT NOT NULL,
                PRIMARY KEY (session_id, tool_name)
            );
            CREATE INDEX IF NOT EXISTS idx_session_tool_activation_session
                ON session_tool_activation(session_id);

            CREATE TABLE IF NOT EXISTS session_memory_policy (
                session_id TEXT PRIMARY KEY,
                use_memories TEXT NOT NULL DEFAULT 'inherit'
                    CHECK (use_memories IN ('inherit', 'allow', 'deny')),
                contribute_to_memories TEXT NOT NULL DEFAULT 'inherit'
                    CHECK (contribute_to_memories IN ('inherit', 'allow', 'deny')),
                updated_at TEXT NOT NULL,
                FOREIGN KEY (session_id) REFERENCES sessions(id) ON DELETE CASCADE
            );",
        )?;

        // ── Idempotent migrations for team_* tables ─────────────────
        // team_members.role_description (nullable role identity prompt snippet)
        let has_role_description = conn
            .prepare("SELECT role_description FROM team_members LIMIT 1")
            .is_ok();
        if !has_role_description {
            conn.execute_batch("ALTER TABLE team_members ADD COLUMN role_description TEXT;")?;
        }

        // team_templates.updated_at (for ORDER BY)
        let has_template_updated_at = conn
            .prepare("SELECT updated_at FROM team_templates LIMIT 1")
            .is_ok();
        if !has_template_updated_at {
            conn.execute_batch(
                "ALTER TABLE team_templates ADD COLUMN updated_at TEXT NOT NULL DEFAULT '';",
            )?;
        }

        // Reconstruct control-plane ownership for historical durable children.
        // Workflow and Team evidence is authoritative; all remaining legacy
        // rows retain the historical parent-session ownership default.
        conn.execute_batch(
            "UPDATE subagent_runs
                SET owner_kind = 'workflow',
                    owner_id = (
                        SELECT wo.run_id
                          FROM workflow_ops wo
                         WHERE wo.child_handle = subagent_runs.run_id
                           AND wo.op_type IN ('spawnAgent','resumeAgent')
                         ORDER BY wo.started_at ASC, wo.id ASC
                         LIMIT 1
                    ),
                    delivery_kind = 'workflow'
              WHERE EXISTS (
                    SELECT 1 FROM workflow_ops wo
                     WHERE wo.child_handle = subagent_runs.run_id
                       AND wo.op_type IN ('spawnAgent','resumeAgent')
              );

             UPDATE subagent_runs
                SET owner_kind = 'team',
                    owner_id = (
                        SELECT tm.team_id
                          FROM team_members tm
                         WHERE tm.run_id = subagent_runs.run_id
                         LIMIT 1
                    ),
                    delivery_kind = 'group'
              WHERE EXISTS (
                    SELECT 1 FROM team_members tm
                     WHERE tm.run_id = subagent_runs.run_id
              );

             INSERT OR IGNORE INTO subagent_threads (
                 thread_id, parent_session_id, parent_agent_id, child_agent_id,
                 depth, owner_kind, owner_id, lifecycle_state, current_run_id,
                 lease_epoch, created_at, updated_at
             )
             SELECT latest.child_session_id,
                    latest.parent_session_id,
                    latest.parent_agent_id,
                    latest.child_agent_id,
                    latest.depth,
                    latest.owner_kind,
                    latest.owner_id,
                    'open',
                    latest.run_id,
                    latest.lease_epoch,
                    first_seen.created_at,
                    COALESCE(latest.finished_at, latest.started_at)
               FROM subagent_runs latest
               JOIN (
                    SELECT child_session_id, MIN(started_at) AS created_at
                      FROM subagent_runs
                     GROUP BY child_session_id
               ) first_seen
                 ON first_seen.child_session_id = latest.child_session_id
              WHERE latest.run_id = (
                    SELECT candidate.run_id
                      FROM subagent_runs candidate
                     WHERE candidate.child_session_id = latest.child_session_id
                     ORDER BY candidate.started_at DESC, candidate.run_id DESC
                     LIMIT 1
              );",
        )?;

        // One-time cleanup: drop legacy builtin templates (design moved to user-managed
        // presets via Settings → Teams panel; see AGENTS.md Team 系统 section).
        let _ = conn.execute("DELETE FROM team_templates WHERE builtin = 1", []);

        crate::personal_assistant::ensure_tables(&conn)?;
        crate::personal_assistant_continue::migrate(&conn)?;
        crate::personal_assistant_im::migrate(&conn)?;
        crate::personal_assistant::items::migrate(&conn)?;
        crate::personal_assistant::policy::migrate(&conn)?;
        crate::personal_assistant::research::migrate(&conn)?;
        crate::personal_assistant::attention::migrate(&conn)?;

        // Read-only connection pool. WAL lets these run concurrently with the
        // writer; opened AFTER all migrations above so they observe the final
        // schema. busy_timeout is connection-level, so each reader sets its own.
        let mut readers = Vec::with_capacity(READ_POOL_SIZE);
        for _ in 0..READ_POOL_SIZE {
            let r = Connection::open_with_flags(
                db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX
                    | OpenFlags::SQLITE_OPEN_URI,
            )?;
            r.busy_timeout(std::time::Duration::from_secs(5))?;
            readers.push(Mutex::new(r));
        }

        Ok(Self {
            conn: Mutex::new(conn),
            readers,
            reader_idx: AtomicUsize::new(0),
            direct_turn_locks_dir,
        })
    }

    /// Run a synchronous DB operation on tokio's blocking pool.
    ///
    /// Every `SessionDB` method is synchronous rusqlite serialized by the
    /// write-connection `Mutex` (or the reader pool). Calling them directly
    /// from an async fn pins a tokio runtime worker for the full lock-wait +
    /// IO duration; when the underlying file IO stalls (antivirus, cloud-
    /// synced home dir), workers get consumed one by one until the entire
    /// runtime starves. **Async contexts must route SessionDB access through
    /// this method** so a stalled database only ever ties up expendable
    /// blocking-pool threads (see `crate::blocking`).
    pub async fn run<T, F>(self: &std::sync::Arc<Self>, f: F) -> T
    where
        F: FnOnce(&SessionDB) -> T + Send + 'static,
        T: Send + 'static,
    {
        let db = std::sync::Arc::clone(self);
        // Label with the caller's closure type, not the `move || f(&db)` wrapper
        // below — otherwise every SessionDB slow-op logs the same useless label.
        let label = std::any::type_name::<F>();
        crate::blocking::run_blocking_labeled(label, move || f(&db)).await
    }

    /// Get a read-only connection from the pool (round-robin `try_lock` first,
    /// then block on the round-robin target). NEVER returns the writer — read
    /// methods must not observe uncommitted writer state mid-transaction; WAL
    /// gives readers a consistent committed snapshot anyway.
    pub(crate) fn read_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        let idx = self
            .reader_idx
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            % self.readers.len();
        for i in 0..self.readers.len() {
            let t = (idx + i) % self.readers.len();
            if let Ok(g) = self.readers[t].try_lock() {
                return Ok(g);
            }
        }
        self.readers[idx]
            .lock()
            .map_err(|e| anyhow::anyhow!("Session read pool lock poisoned: {e}"))
    }

    /// Insert a learning event row. Best-effort — errors are logged but
    /// never bubbled up; emitters treat this like a metric, not like a
    /// transactional write.
    pub fn record_learning_event(
        &self,
        kind: &str,
        session_id: Option<&str>,
        ref_id: Option<&str>,
        meta: Option<&serde_json::Value>,
    ) {
        use std::time::{SystemTime, UNIX_EPOCH};
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let meta_json = meta.map(|v| v.to_string());
        let conn = match self.conn.lock() {
            Ok(g) => g,
            Err(e) => {
                app_warn!("dashboard", "learning_event", "lock err: {}", e);
                return;
            }
        };
        if let Err(e) = conn.execute(
            "INSERT INTO learning_events (ts, kind, session_id, ref_id, meta_json)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![ts, kind, session_id, ref_id, meta_json],
        ) {
            app_warn!(
                "dashboard",
                "learning_event",
                "insert {} failed: {}",
                kind,
                e
            );
        }
    }

    /// Raw timeline of `learning_events` matching `kind` with
    /// `ts >= since_ts`, most recent first. **Does not** deduplicate by
    /// `ref_id` and **does not** filter rows with NULL `ref_id` —
    /// callers like `skill_review_skipped` need every individual event
    /// (most skip events carry no `ref_id` at all because no skill was
    /// created), not a per-skill latest snapshot.
    pub fn recent_learning_events_timeline(
        &self,
        kind: &str,
        since_ts: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<(i64, Option<String>, Option<String>, Option<String>)>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT ts, ref_id, session_id, meta_json
             FROM learning_events
             WHERE kind = ?1 AND ts >= ?2
             ORDER BY ts DESC, id DESC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![kind, since_ts, limit as i64], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for r in rows.flatten() {
            out.push(r);
        }
        Ok(out)
    }

    /// Most recent `learning_events` matching `kind` with `ts >= since_ts`,
    /// deduplicated by `ref_id`. Returns `(ref_id, meta_json)` pairs, most
    /// recent first. Rows with empty `ref_id` are filtered out; `meta_json`
    /// may be `None` if the event was emitted without metadata.
    pub fn recent_learning_event_rows(
        &self,
        kind: &str,
        since_ts: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<(String, Option<String>)>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        // Pick the latest meta_json per ref_id (highest ts wins).
        let mut stmt = conn.prepare(
            "SELECT le.ref_id, le.meta_json
             FROM learning_events le
             JOIN (
                 SELECT ref_id, MAX(ts) AS ts_max
                 FROM learning_events
                 WHERE kind = ?1 AND ts >= ?2 AND ref_id IS NOT NULL AND ref_id != ''
                 GROUP BY ref_id
             ) latest
             ON le.ref_id = latest.ref_id AND le.ts = latest.ts_max
             WHERE le.kind = ?1
             ORDER BY le.ts DESC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![kind, since_ts, limit as i64], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        let mut out = Vec::new();
        for t in rows.flatten() {
            out.push(t);
        }
        Ok(out)
    }

    /// Delete learning_events older than `ts_cutoff`. Returns the number of
    /// rows removed. Called by the retention sweeper.
    pub fn prune_learning_events(&self, ts_cutoff: i64) -> anyhow::Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let n = conn.execute(
            "DELETE FROM learning_events WHERE ts < ?1",
            params![ts_cutoff],
        )?;
        Ok(n)
    }

    // ── ask_user_question Persistence ────────────────────────────

    /// Save (or replace) a pending ask_user_question group. Called before the
    /// request is emitted so a restart can resume it.
    pub fn save_ask_user_group(
        &self,
        group: &crate::ask_user::AskUserQuestionGroup,
    ) -> anyhow::Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        Self::write_ask_user_group(&conn, group)
    }
    fn write_ask_user_group(
        conn: &rusqlite::Connection,
        group: &crate::ask_user::AskUserQuestionGroup,
    ) -> anyhow::Result<()> {
        let payload = serde_json::to_string(group)?;
        conn.execute(
            "INSERT OR REPLACE INTO ask_user_questions
                (request_id, session_id, payload, status, timeout_at, created_at)
             VALUES (?1, ?2, ?3, 'pending', ?4,
                     COALESCE((SELECT created_at FROM ask_user_questions WHERE request_id = ?1),
                              datetime('now')))",
            params![
                group.request_id,
                group.session_id,
                payload,
                group.timeout_at.map(|n| n.min(i64::MAX as u64) as i64),
            ],
        )?;
        Ok(())
    }
    /// A dropped tool future cannot recreate a pending question after cleanup.
    /// The cancellation checks share the same DB lock and transaction as save.
    pub(crate) fn save_live_ask_user_group(
        &self,
        group: &crate::ask_user::AskUserQuestionGroup,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> anyhow::Result<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Question database unavailable"))?;
        if cancelled.load(std::sync::atomic::Ordering::Acquire) {
            anyhow::bail!("Question cancelled before persistence")
        }
        let tx = conn.transaction()?;
        Self::write_ask_user_group(&tx, group)?;
        if cancelled.load(std::sync::atomic::Ordering::Acquire) {
            anyhow::bail!("Question cancelled during persistence")
        }
        tx.commit()?;
        Ok(())
    }
    pub(crate) fn close_live_ask_user_group(
        &self,
        request_id: &str,
        session_id: &str,
    ) -> anyhow::Result<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Question database unavailable"))?;
        let tx = conn.transaction()?;
        tx.execute(
            "UPDATE ask_user_questions SET status='answered' WHERE request_id=?1 AND session_id=?2",
            params![request_id, session_id],
        )?;
        tx.execute("UPDATE assistant_attention_home_handoffs SET active=0 WHERE id=?1 AND home_session_id=?2 AND kind='question'",params![request_id,session_id])?;
        tx.commit()?;
        Ok(())
    }

    /// Mark orphaned tool-created ask_user rows as answered at startup because
    /// their in-memory oneshot receivers cannot survive a process restart.
    /// Owner-side questions carry a durable `ownerResponse` handler and stay
    /// pending so their timeout tasks can be re-armed.
    pub fn expire_pending_ask_user_groups(&self) -> anyhow::Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT request_id, payload FROM ask_user_questions WHERE status = 'pending'",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut pending_rows = Vec::new();
        for row in rows {
            pending_rows.push(row?);
        }
        drop(stmt);
        let mut expired = 0usize;
        for (request_id, payload) in pending_rows {
            let keep_pending =
                serde_json::from_str::<crate::ask_user::AskUserQuestionGroup>(&payload)
                    .map(|group| group.owner_response.is_some())
                    .unwrap_or(false);
            if keep_pending {
                continue;
            }
            expired += conn.execute(
                "UPDATE ask_user_questions
                    SET status = 'answered', answered_at = datetime('now')
                    WHERE request_id = ?1 AND status = 'pending'",
                params![request_id],
            )?;
        }
        Ok(expired)
    }

    /// Mark a pending ask_user_question group as answered. Idempotent.
    pub fn mark_ask_user_answered(&self, request_id: &str) -> anyhow::Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        conn.execute(
            "UPDATE ask_user_questions
                SET status = 'answered', answered_at = datetime('now')
                WHERE request_id = ?1 AND status = 'pending'",
            params![request_id],
        )?;
        Ok(())
    }

    /// Atomically expire one due ask-user group. Returns `true` only for the
    /// caller that won the pending -> answered transition, so duplicate timer
    /// tasks or a response racing the deadline cannot emit duplicate events.
    pub fn mark_ask_user_timed_out(&self, request_id: &str) -> anyhow::Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let changed = conn.execute(
            "UPDATE ask_user_questions
                SET status = 'answered', answered_at = datetime('now')
                WHERE request_id = ?1
                  AND status = 'pending'
                  AND timeout_at IS NOT NULL
                  AND timeout_at > 0
                  AND timeout_at <= strftime('%s','now')",
            params![request_id],
        )?;
        Ok(changed > 0)
    }

    /// Return durable owner-plane questions that need their timeout tasks
    /// re-armed after process startup. Tool-created rows are intentionally
    /// excluded because their in-memory oneshot receivers cannot survive a
    /// restart and are handled by `expire_pending_ask_user_groups`.
    pub fn list_pending_owner_ask_user_groups(
        &self,
    ) -> anyhow::Result<Vec<crate::ask_user::AskUserQuestionGroup>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT payload, timeout_at, CAST(strftime('%s', created_at) AS INTEGER)
               FROM ask_user_questions
                WHERE status = 'pending'
                  AND timeout_at IS NOT NULL
                  AND timeout_at > 0",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, Option<i64>>(2)?,
            ))
        })?;
        let server_now = chrono::Utc::now().timestamp().max(0) as u64;
        let mut out = Vec::new();
        for row in rows {
            let (payload, timeout_at, created_at) = row?;
            if let Ok(mut group) =
                serde_json::from_str::<crate::ask_user::AskUserQuestionGroup>(&payload)
            {
                if group.owner_response.is_some() {
                    group.server_now = Some(server_now);
                    if group.timeout_secs.is_none() {
                        group.timeout_secs = timeout_at
                            .zip(created_at)
                            .and_then(|(deadline, created)| deadline.checked_sub(created))
                            .and_then(|seconds| u64::try_from(seconds).ok())
                            .filter(|seconds| *seconds > 0);
                    }
                    out.push(group);
                }
            }
        }
        Ok(out)
    }

    /// Drop answered rows older than `retain_days` days so the
    /// `ask_user_questions` table doesn't accumulate indefinitely.
    pub fn purge_old_answered_ask_user_groups(&self, retain_days: u32) -> anyhow::Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let cutoff = format!("-{} days", retain_days);
        let n = conn.execute(
            "DELETE FROM ask_user_questions
                WHERE status = 'answered'
                  AND answered_at IS NOT NULL
                  AND answered_at < datetime('now', ?1)",
            params![cutoff],
        )?;
        Ok(n)
    }

    /// Count still-pending ask_user_question groups grouped by session id.
    /// Powers the "needs your response" indicator on the sidebar session list.
    /// Expired-but-not-yet-answered rows are excluded so we don't double-count
    /// zombies from a previous process; a periodic sweep elsewhere flips them
    /// to `answered`.
    pub fn count_pending_ask_user_groups_per_session(&self) -> Result<HashMap<String, i64>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT session_id, COUNT(*)
                FROM ask_user_questions
               WHERE status = 'pending'
                 AND (timeout_at IS NULL OR timeout_at = 0
                      OR timeout_at > strftime('%s','now'))
               GROUP BY session_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut out: HashMap<String, i64> = HashMap::new();
        for row in rows {
            let (sid, count) = row?;
            out.insert(sid, count);
        }
        Ok(out)
    }

    /// Earliest not-yet-expired ask_user deadline per session, as
    /// `(deadline_secs, created_secs)` of that same row — both epoch seconds.
    /// Powers the sidebar countdown ring next to the pending badge. SQLite's
    /// bare-column-with-MIN semantics guarantee `created_at` comes from the
    /// row that supplied `MIN(timeout_at)`.
    pub fn min_pending_ask_user_deadline_per_session(&self) -> Result<HashMap<String, (i64, i64)>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT session_id, MIN(timeout_at), CAST(strftime('%s', created_at) AS INTEGER)
                FROM ask_user_questions
               WHERE status = 'pending'
                 AND timeout_at IS NOT NULL AND timeout_at > 0
                 AND timeout_at > strftime('%s','now')
               GROUP BY session_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<i64>>(2)?,
            ))
        })?;
        let mut out: HashMap<String, (i64, i64)> = HashMap::new();
        for row in rows {
            let (sid, deadline, created) = row?;
            // A NULL created_at can't happen with the schema default; fall
            // back to the deadline itself (yields total = 0 → clamped later).
            out.insert(sid, (deadline, created.unwrap_or(deadline)));
        }
        Ok(out)
    }

    /// Load still-pending ask_user_question groups for a single session.
    /// Used by the frontend to restore the question panel when switching back
    /// to a session that had unanswered questions.
    pub fn list_pending_ask_user_groups_for_session(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Vec<crate::ask_user::AskUserQuestionGroup>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT payload FROM ask_user_questions
                WHERE status = 'pending'
                  AND session_id = ?1
                  AND (timeout_at IS NULL OR timeout_at = 0
                       OR timeout_at > strftime('%s','now'))
                ORDER BY created_at ASC
                LIMIT 50",
        )?;
        let rows = stmt.query_map(params![session_id], |row| row.get::<_, String>(0))?;
        let server_now = chrono::Utc::now().timestamp().max(0) as u64;
        let mut out = Vec::new();
        for row in rows {
            let payload = row?;
            if let Ok(mut group) =
                serde_json::from_str::<crate::ask_user::AskUserQuestionGroup>(&payload)
            {
                group.server_now = Some(server_now);
                out.push(group);
            }
        }
        Ok(out)
    }

    pub fn get_pending_ask_user_group_by_request_id(
        &self,
        request_id: &str,
    ) -> anyhow::Result<Option<crate::ask_user::AskUserQuestionGroup>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let payload: Option<String> = conn
            .query_row(
                "SELECT payload FROM ask_user_questions
                    WHERE request_id = ?1
                      AND status = 'pending'
                      AND (timeout_at IS NULL OR timeout_at = 0
                           OR timeout_at > strftime('%s','now'))
                    LIMIT 1",
                params![request_id],
                |row| row.get(0),
            )
            .optional()?;
        payload
            .map(|payload| serde_json::from_str(&payload).map_err(Into::into))
            .transpose()
    }

    // ── Session CRUD ─────────────────────────────────────────────

    /// Create a new session, return its metadata.
    pub fn create_session(&self, agent_id: &str) -> Result<SessionMeta> {
        // Flush pending idle extractions from previous sessions
        crate::memory_extract::flush_all_idle_extractions();
        self.create_session_with_parent(agent_id, None)
    }

    /// Create a new session with an optional parent session ID (for sub-agent sessions).
    pub fn create_session_with_parent(
        &self,
        agent_id: &str,
        parent_session_id: Option<&str>,
    ) -> Result<SessionMeta> {
        self.create_session_full(agent_id, parent_session_id, None, false)
    }

    /// Create a new session, optionally bound to a project and/or marked incognito.
    ///
    /// When `project_id` is `Some`, the session is bound to that project and
    /// project-scoped memories / files will be automatically injected into its
    /// system prompt. Project + incognito are mutually exclusive — if both are
    /// requested, project wins and incognito is silently coerced to `false`.
    pub fn create_session_with_project(
        &self,
        agent_id: &str,
        project_id: Option<&str>,
        incognito: Option<bool>,
    ) -> Result<SessionMeta> {
        crate::memory_extract::flush_all_idle_extractions();
        let incognito = incognito.unwrap_or(false) && project_id.is_none();
        self.create_session_full(agent_id, None, project_id, incognito)
    }

    /// Create an ordinary conversation with display-only producer provenance.
    /// The origin is persisted in the same INSERT as the session row.
    pub fn create_session_with_project_and_origin(
        &self,
        agent_id: &str,
        project_id: Option<&str>,
        incognito: Option<bool>,
        origin: &crate::session::SessionOrigin,
    ) -> Result<SessionMeta> {
        crate::memory_extract::flush_all_idle_extractions();
        let incognito = incognito.unwrap_or(false) && project_id.is_none();
        self.create_session_full_checked(
            agent_id,
            None,
            project_id,
            incognito,
            Some(origin),
            None,
            None,
        )?
        .ok_or_else(|| anyhow::anyhow!("session creation unexpectedly rejected without a source"))
    }

    /// Create a durable regular session only while the source session is
    /// still non-incognito. The source check and target INSERT share one
    /// `IMMEDIATE` transaction, so an incognito transition and cross-session
    /// creation have a single durable ordering point across processes.
    /// `None` means the source became incognito and no target row was written.
    pub(crate) fn create_session_with_project_if_source_not_incognito(
        &self,
        agent_id: &str,
        project_id: Option<&str>,
        source_session_id: Option<&str>,
        title: Option<&str>,
    ) -> Result<Option<SessionMeta>> {
        crate::memory_extract::flush_all_idle_extractions();
        self.create_session_full_checked(
            agent_id,
            None,
            project_id,
            false,
            None,
            source_session_id,
            title,
        )
    }

    /// Fully-parameterized session creator. Private helper called by the other
    /// `create_session*` variants so the INSERT statement exists in exactly one
    /// place.
    pub(crate) fn create_session_full(
        &self,
        agent_id: &str,
        parent_session_id: Option<&str>,
        project_id: Option<&str>,
        incognito: bool,
    ) -> Result<SessionMeta> {
        self.create_session_full_checked(
            agent_id,
            parent_session_id,
            project_id,
            incognito,
            None,
            None,
            None,
        )?
        .ok_or_else(|| anyhow::anyhow!("session creation unexpectedly rejected without a source"))
    }

    fn create_session_full_checked(
        &self,
        agent_id: &str,
        parent_session_id: Option<&str>,
        project_id: Option<&str>,
        incognito: bool,
        origin: Option<&crate::session::SessionOrigin>,
        source_session_id: Option<&str>,
        title: Option<&str>,
    ) -> Result<Option<SessionMeta>> {
        self.create_session_full_checked_with_assistant(
            agent_id,
            parent_session_id,
            project_id,
            incognito,
            origin,
            source_session_id,
            title,
            None,
        )
    }

    pub(crate) fn create_session_for_personal_assistant(
        &self,
        agent_id: &str,
        project_id: Option<&str>,
        title: Option<&str>,
        creation: &crate::personal_assistant::AssistantSessionCreation<'_>,
    ) -> Result<SessionMeta> {
        self.create_session_full_checked_with_assistant(
            agent_id,
            None,
            project_id,
            false,
            None,
            None,
            title,
            Some(creation),
        )?
        .ok_or_else(|| anyhow::anyhow!("assistant session creation was rejected"))
    }

    #[allow(clippy::too_many_arguments)]
    fn create_session_full_checked_with_assistant(
        &self,
        agent_id: &str,
        parent_session_id: Option<&str>,
        project_id: Option<&str>,
        incognito: bool,
        origin: Option<&crate::session::SessionOrigin>,
        source_session_id: Option<&str>,
        title: Option<&str>,
        assistant: Option<&crate::personal_assistant::AssistantSessionCreation<'_>>,
    ) -> Result<Option<SessionMeta>> {
        let id = uuid::Uuid::new_v4().to_string();
        let kind = match assistant {
            Some(crate::personal_assistant::AssistantSessionCreation::Home) => {
                SessionKind::PersonalAssistant
            }
            _ => SessionKind::Regular,
        };
        let now = chrono::Utc::now().to_rfc3339();
        let origin_json = origin.map(serde_json::to_string).transpose()?;

        // New sessions inherit the agent's configured default permission mode
        // (`capabilities.default_session_permission_mode`). This is the single
        // source of truth for the initial mode and applies to *all* creation
        // paths — pre-materialized project / cron / subagent sessions as well as
        // drafts. (The chat input also seeds drafts from the same field for the
        // pre-INSERT UI, but that path is skipped once a session row exists, so
        // pre-materialized sessions relied entirely on this.) Falls back to
        // `Default` when the agent config is missing or the field is unset.
        // Sandbox mode follows the same create-time inheritance model, with the
        // legacy `capabilities.sandbox=true` mapping to `standard`.
        let agent_definition = crate::agent_loader::load_agent(agent_id).ok();
        let initial_permission_mode = agent_definition
            .as_ref()
            .and_then(|def| def.config.capabilities.default_session_permission_mode)
            .unwrap_or_default();
        let initial_sandbox_mode = agent_definition
            .as_ref()
            .map(|def| def.config.capabilities.effective_default_sandbox_mode())
            .unwrap_or_default();
        let app_config = crate::config::cached_config();
        let agent_model = agent_definition
            .as_ref()
            .map(|def| def.config.model.clone())
            .unwrap_or_default();
        let (initial_model, _) = crate::provider::resolve_model_chain(&agent_model, &app_config);
        let initial_provider_name = initial_model.as_ref().and_then(|model| {
            app_config
                .providers
                .iter()
                .find(|provider| provider.id == model.provider_id)
                .map(|provider| provider.name.clone())
        });
        let initial_temperature = agent_model.temperature.or(app_config.temperature);
        let initial_reasoning_effort = agent_model
            .reasoning_effort
            .clone()
            .unwrap_or_else(|| app_config.reasoning_effort.clone());

        let mut conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some(creation) = assistant {
            if let Some(existing) =
                crate::personal_assistant::existing_created_session(&tx, creation)?
            {
                tx.commit()?;
                drop(conn);
                return self.get_session(&existing);
            }
        }
        if let Some(source_session_id) = source_session_id {
            let source_incognito = tx
                .query_row(
                    "SELECT incognito FROM sessions WHERE id = ?1",
                    params![source_session_id],
                    |row| row.get::<_, bool>(0),
                )
                .optional()?
                .ok_or_else(|| {
                    anyhow::anyhow!("Source session '{}' no longer exists", source_session_id)
                })?;
            if source_incognito {
                return Ok(None);
            }
        }
        tx.execute(
            "INSERT INTO sessions (id, title, agent_id, provider_id, provider_name, model_id, temperature, reasoning_effort, runtime_defaults_initialized, created_at, updated_at, parent_session_id, project_id, permission_mode, sandbox_mode, incognito, origin_json, kind)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            params![
                id,
                title,
                agent_id,
                initial_model.as_ref().map(|model| model.provider_id.as_str()),
                initial_provider_name.as_deref(),
                initial_model.as_ref().map(|model| model.model_id.as_str()),
                initial_temperature,
                initial_reasoning_effort,
                now,
                now,
                parent_session_id,
                project_id,
                initial_permission_mode.as_str(),
                initial_sandbox_mode.as_str(),
                incognito,
                origin_json,
                kind.as_str(),
            ],
        )?;
        if let Some(creation) = assistant {
            crate::personal_assistant::record_created_session(&tx, creation, &id)?;
        }
        tx.commit()?;

        Ok(Some(SessionMeta {
            id,
            title: title.map(str::to_string),
            title_source: crate::session_title::TITLE_SOURCE_MANUAL.to_string(),
            agent_id: agent_id.to_string(),
            provider_id: initial_model
                .as_ref()
                .map(|model| model.provider_id.clone()),
            provider_name: initial_provider_name,
            model_id: initial_model.as_ref().map(|model| model.model_id.clone()),
            temperature: initial_temperature,
            reasoning_effort: Some(initial_reasoning_effort),
            runtime_defaults_initialized: true,
            created_at: now.clone(),
            updated_at: now,
            pinned_at: None,
            archived_at: None,
            origin: origin.cloned(),
            message_count: 0,
            unread_count: 0,
            channel_unread_count: 0,
            has_error: false,
            pending_interaction_count: 0,
            pending_countdown: None,
            is_cron: false,
            parent_session_id: parent_session_id.map(|s| s.to_string()),
            forked_from_session_id: None,
            forked_from_message_id: None,
            forked_from_session_title: None,
            plan_mode: crate::plan::PlanModeState::Off,
            execution_mode: crate::execution_mode::ExecutionMode::Off,
            workflow_mode: crate::workflow_mode::WorkflowMode::Off,
            permission_mode: initial_permission_mode,
            sandbox_mode: initial_sandbox_mode,
            project_id: project_id.map(|s| s.to_string()),
            channel_info: None,
            incognito,
            working_dir: None,
            kind,
            autonomy_paused: false,
        }))
    }

    /// Fork a regular user-facing session into a new first-class session.
    ///
    /// The fork copies the persisted transcript up to `source_message_id`
    /// (inclusive) or the full transcript when it is `None`. It also copies the
    /// stable conversation configuration (agent/model/project/workdir,
    /// permission/sandbox/execution/workflow modes) while intentionally not
    /// copying active control-plane state such as goals, loops, workflow runs,
    /// tasks, approvals, or background jobs. Those records are live run state,
    /// not transcript history, and sharing them would couple the original and
    /// forked sessions.
    pub fn fork_session(
        &self,
        source_session_id: &str,
        source_message_id: Option<i64>,
    ) -> Result<SessionMeta> {
        self.fork_session_with_boundary(
            source_session_id,
            source_message_id,
            false,
            ForkMode::FirstClass,
        )
        .map(|result| result.session)
    }

    /// Create a parent-scoped side conversation from the latest settled source
    /// transcript. If the source currently has an admitted turn, its user-message
    /// boundary and all later rows are excluded so the side chat never copies an
    /// in-flight API round or interrupts the main conversation.
    pub fn create_side_chat(&self, source_session_id: &str) -> Result<SessionMeta> {
        let result = self
            .fork_session_with_boundary(source_session_id, None, false, ForkMode::SideChat)
            .map(|result| result.session);
        match &result {
            Ok(side_chat) => crate::app_info!(
                "session",
                "side_chat",
                "side chat created: source_session_id={} side_session_id={}",
                source_session_id,
                side_chat.id
            ),
            Err(error) => crate::app_warn!(
                "session",
                "side_chat",
                "side chat creation failed: source_session_id={} error={}",
                source_session_id,
                error
            ),
        }
        result
    }

    /// Fork a session with a transcript boundary immediately before a source
    /// message. Unlike a full or inclusive fork, this intentionally permits an
    /// empty copied transcript when `before_message_id` is the first message.
    pub fn fork_session_before_message(
        &self,
        source_session_id: &str,
        before_message_id: i64,
    ) -> Result<SessionMeta> {
        self.fork_session_before_message_with_draft(source_session_id, before_message_id)
            .map(|result| result.session)
    }

    /// Same boundary semantics as [`Self::fork_session_before_message`], plus
    /// the selected user prompt's attachment metadata rewritten to files owned
    /// by the new session. This is consumed by GUI transports to reconstruct an
    /// editable composer draft.
    pub fn fork_session_before_message_with_draft(
        &self,
        source_session_id: &str,
        before_message_id: i64,
    ) -> Result<crate::session::ForkSessionResult> {
        let result = self.fork_session_with_boundary(
            source_session_id,
            Some(before_message_id),
            true,
            ForkMode::FirstClass,
        );
        match &result {
            Ok(forked) => crate::app_info!(
                "session",
                "fork",
                "exclusive fork completed: source_session_id={} before_message_id={} forked_session_id={}",
                source_session_id,
                before_message_id,
                forked.session.id
            ),
            Err(error) => crate::app_warn!(
                "session",
                "fork",
                "exclusive fork failed: source_session_id={} before_message_id={} error={}",
                source_session_id,
                before_message_id,
                error
            ),
        }
        result
    }

    /// Atomically replace the latest settled user turn and register its new
    /// running turn. This is the durable boundary for inline edit + resend:
    /// callers must never delete the old branch in a separate request.
    ///
    /// The target must still be the latest non-queued user row and its prior
    /// chat turn must be terminal. Callers additionally hold the in-memory
    /// `active_turn` guard; the SQL checks keep the operation fail-closed
    /// across process or transport races.
    pub fn replace_last_user_message_for_edit(
        &self,
        session_id: &str,
        user_message_id: i64,
        replacement: &NewMessage,
        new_turn_id: &str,
        source: &str,
        ui_surface: Option<crate::pet::ChatUiSurface>,
        client_request_id: Option<&str>,
        request_fingerprint: Option<&str>,
        stop_admission: Option<super::ForegroundStopAdmission>,
    ) -> Result<i64> {
        self.replace_last_user_message_for_edit_inner(
            session_id,
            user_message_id,
            replacement,
            new_turn_id,
            source,
            ui_surface,
            client_request_id,
            request_fingerprint,
            stop_admission,
            None,
        )
        .map(|(message_id, _)| message_id)
    }

    /// Edit/resend admission variant that creates the durability stream in the
    /// same transaction as the replacement message and new visible turn.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn replace_last_user_message_for_edit_and_admit_stream(
        &self,
        session_id: &str,
        user_message_id: i64,
        replacement: &NewMessage,
        new_turn_id: &str,
        source: &str,
        ui_surface: Option<crate::pet::ChatUiSurface>,
        client_request_id: Option<&str>,
        request_fingerprint: Option<&str>,
        stop_admission: Option<super::ForegroundStopAdmission>,
        stream_run: &crate::session::CreateStreamRun,
    ) -> Result<(i64, crate::session::StreamRunRegistration)> {
        let (message_id, registration) = self.replace_last_user_message_for_edit_inner(
            session_id,
            user_message_id,
            replacement,
            new_turn_id,
            source,
            ui_surface,
            client_request_id,
            request_fingerprint,
            stop_admission,
            Some(stream_run),
        )?;
        Ok((
            message_id,
            registration.expect("interactive edit admission always creates a stream registration"),
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn replace_last_user_message_for_edit_inner(
        &self,
        session_id: &str,
        user_message_id: i64,
        replacement: &NewMessage,
        new_turn_id: &str,
        source: &str,
        ui_surface: Option<crate::pet::ChatUiSurface>,
        client_request_id: Option<&str>,
        request_fingerprint: Option<&str>,
        stop_admission: Option<super::ForegroundStopAdmission>,
        stream_run: Option<&crate::session::CreateStreamRun>,
    ) -> Result<(i64, Option<crate::session::StreamRunRegistration>)> {
        let result = (|| {
            if client_request_id.is_some() != request_fingerprint.is_some() {
                anyhow::bail!(
                    "UI chat dispatch identity requires both client_request_id and request_fingerprint"
                );
            }
            if replacement.role != MessageRole::User {
                anyhow::bail!("message edit replacement must be a user message");
            }
            if replacement.queue_request_id.is_some() {
                anyhow::bail!("message edit cannot be combined with a queued message");
            }

            let mut conn = self
                .conn
                .lock()
                .map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
            // Serialize the active-turn check with every other foreground
            // admission across database handles/processes.
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let assistant_home: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1 AND kind = ?2)",
                params![session_id, super::SessionKind::PersonalAssistant.as_str()],
                |row| row.get(0),
            )?;
            if assistant_home {
                // Delegations outlive their source turn. Rewinding that turn
                // would erase its authorization while leaving queued work and
                // receipts behind. Keep corrections as new owner messages.
                anyhow::bail!(
                    "Personal assistant history cannot be rewritten. Send a new message to correct an instruction, or stop delegated work in the work panel."
                );
            }
            if let Some(admission) = stop_admission {
                if !super::autonomy_pause::foreground_stop_admission_is_current_with_conn(
                    &tx, session_id, admission,
                )? {
                    anyhow::bail!("{}", super::FOREGROUND_STOP_FENCE_ERROR);
                }
            }
            let direct_admission_consumed = super::turn_queue::consume_direct_turn_admission(
                &tx,
                session_id,
                new_turn_id,
                source,
            )?;
            if matches!(source, "desktop" | "http") && !direct_admission_consumed {
                anyhow::bail!("edited turn lost its durable admission");
            }

            let (target_role, target_content, target_queue_request_id): (
                String,
                String,
                Option<String>,
            ) = tx
                .query_row(
                    "SELECT role, content, queue_request_id
                     FROM messages WHERE session_id = ?1 AND id = ?2",
                    params![session_id, user_message_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?
                .ok_or_else(|| anyhow::anyhow!("user message not found in session"))?;
            if target_role != MessageRole::User.as_str() {
                anyhow::bail!("message edit target must be a user message");
            }
            if target_queue_request_id.is_some() {
                anyhow::bail!("queued messages cannot be edited after dispatch");
            }

            let latest_user_id: Option<i64> = tx.query_row(
                "SELECT MAX(id) FROM messages WHERE session_id = ?1 AND role = 'user'",
                params![session_id],
                |row| row.get(0),
            )?;
            if latest_user_id != Some(user_message_id) {
                anyhow::bail!("only the latest user message can be edited");
            }

            let queued_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM queued_turn_user_messages WHERE session_id = ?1",
                params![session_id],
                |row| row.get(0),
            )?;
            if queued_count > 0 && !direct_admission_consumed {
                anyhow::bail!("session has queued messages; wait for them before editing");
            }

            let active_turn_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM chat_turns
                 WHERE session_id = ?1 AND status IN ('running', 'cancelling')",
                params![session_id],
                |row| row.get(0),
            )?;
            if active_turn_count > 0 {
                anyhow::bail!(
                    "session has an active response; wait for it to finish before editing"
                );
            }

            let (turn_id, turn_status, assistant_message_id, previous_had_ui_surface): (
                String,
                String,
                Option<i64>,
                bool,
            ) = tx
                .query_row(
                    "SELECT id, status, assistant_message_id, ui_surface IS NOT NULL
                     FROM chat_turns
                     WHERE session_id = ?1 AND user_message_id = ?2
                     ORDER BY started_at DESC LIMIT 1",
                    params![session_id, user_message_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?
                .ok_or_else(|| anyhow::anyhow!("user message has no completed assistant turn"))?;
            if !matches!(turn_status.as_str(), "completed" | "interrupted" | "failed") {
                anyhow::bail!("assistant response must be completed or terminated before editing");
            }

            let (stored_context, context_run_id): (Option<String>, Option<String>) = tx
                .query_row(
                    "SELECT context_json, context_run_id FROM sessions WHERE id = ?1",
                    params![session_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?
                .ok_or_else(|| anyhow::anyhow!("session not found: {session_id}"))?;

            let persistence_run: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT run_id, base_context_json FROM chat_stream_runs
                     WHERE session_id = ?1 AND turn_id = ?2
                     ORDER BY started_at DESC LIMIT 1",
                    params![session_id, turn_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let persistence_run_id = persistence_run.as_ref().map(|(run_id, _)| run_id.as_str());

            // New runs persist the exact provider context from before this user
            // turn. `"null"` is an explicit sentinel for a genuinely empty
            // first-turn context; SQL NULL identifies a legacy run that predates
            // the base-context column and needs the conservative fallback below.
            let recorded_base_context = persistence_run
                .as_ref()
                .and_then(|(_, context)| context.as_deref());

            // Legacy compatibility: older runs only have the seq=0 checkpoint,
            // recorded after the user item was appended.
            let checkpoint_context = match persistence_run_id {
                Some(run_id) => tx
                    .query_row(
                        "SELECT context_json FROM chat_stream_context_checkpoints
                         WHERE run_id = ?1 AND through_seq = 0
                         ORDER BY attempt_no DESC LIMIT 1",
                        params![run_id],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?,
                None => None,
            };

            let rewound_context = if let Some(base_context) = recorded_base_context {
                (base_context != "null").then(|| base_context.to_string())
            } else if let Some(checkpoint) = checkpoint_context.as_deref() {
                // The transcript may store a display-only form (for example a
                // slash-skill label) while the provider checkpoint contains
                // its expanded prompt. The run/turn foreign keys and the
                // end-position check establish the boundary without comparing
                // those intentionally different strings.
                Some(rewind_provider_context_before_user(
                    checkpoint,
                    &target_content,
                    true,
                )?)
            } else if persistence_run_id == context_run_id.as_deref()
                && persistence_run_id.is_some()
            {
                // A terminal convergence may have committed context even when
                // the provider failed before the seq=0 checkpoint. In that
                // narrow case the mutable context belongs to this exact run.
                stored_context
                    .as_deref()
                    .map(|context| {
                        rewind_provider_context_before_user(context, &target_content, false)
                    })
                    .transpose()?
            } else if persistence_run_id.is_none()
                && assistant_message_id
                    .and_then(|id| {
                        tx.query_row(
                            "SELECT model FROM messages WHERE session_id = ?1 AND id = ?2",
                            params![session_id, id],
                            |row| row.get::<_, Option<String>>(0),
                        )
                        .optional()
                        .ok()
                        .flatten()
                        .flatten()
                    })
                    .is_some()
            {
                // Incognito turns intentionally have no durable stream run.
                // A model-stamped assistant row distinguishes a real provider
                // turn from local replies whose commit path leaves context
                // untouched.
                stored_context
                    .as_deref()
                    .map(|context| {
                        rewind_provider_context_before_user(context, &target_content, false)
                    })
                    .transpose()?
            } else {
                // Local replies (for example a plan-subagent acknowledgement)
                // never append this user turn to provider context.
                stored_context
            };

            // Remove the journal before its chat_turn FK can be nulled. The
            // journal represents the discarded assistant execution and must
            // not become the session's latest reattach snapshot.
            tx.execute(
                "DELETE FROM chat_stream_runs WHERE turn_id = ?1 AND session_id = ?2",
                params![turn_id, session_id],
            )?;
            tx.execute(
                "DELETE FROM chat_turns WHERE id = ?1 AND session_id = ?2",
                params![turn_id, session_id],
            )?;
            let removed = tx.execute(
                "DELETE FROM messages WHERE session_id = ?1 AND id >= ?2",
                params![session_id, user_message_id],
            )?;
            if removed == 0 {
                anyhow::bail!("message edit rewind removed no transcript rows");
            }

            let now = chrono::Utc::now().to_rfc3339();
            let timestamp = if replacement.timestamp.is_empty() {
                now.as_str()
            } else {
                replacement.timestamp.as_str()
            };
            tx.execute(
                "INSERT INTO messages (session_id, role, content, timestamp,
                    attachments_meta, model, tokens_in, tokens_out, reasoning_effort,
                    tool_call_id, tool_name, tool_arguments, tool_result,
                    tool_duration_ms, is_error, thinking, ttft_ms, tokens_in_last,
                    tokens_cache_creation, tokens_cache_read, tool_metadata, stream_status, source,
                    queue_request_id, persistence_run_id, logical_block_seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)",
                params![
                    session_id,
                    replacement.role.as_str(),
                    replacement.content,
                    timestamp,
                    replacement.attachments_meta,
                    replacement.model,
                    replacement.tokens_in,
                    replacement.tokens_out,
                    replacement.reasoning_effort,
                    replacement.tool_call_id,
                    replacement.tool_name,
                    replacement.tool_arguments,
                    replacement.tool_result,
                    replacement.tool_duration_ms,
                    replacement.is_error.map(|value| if value { 1i64 } else { 0i64 }),
                    replacement.thinking,
                    replacement.ttft_ms,
                    replacement.tokens_in_last,
                    replacement.tokens_cache_creation,
                    replacement.tokens_cache_read,
                    replacement.tool_metadata,
                    replacement.stream_status,
                    replacement.source,
                    replacement.queue_request_id,
                    replacement.persistence_run_id,
                    replacement.logical_block_seq,
                ],
            )?;
            let replacement_message_id = tx.last_insert_rowid();

            tx.execute(
                "INSERT INTO chat_turns (
                    id, session_id, source, status, interrupt_reason, stream_id,
                    user_message_id, assistant_message_id, error, started_at, ended_at, updated_at,
                    ui_surface, client_request_id, request_fingerprint
                 ) VALUES (?1, ?2, ?3, 'running', NULL, ?4, ?5, NULL, NULL, ?6, NULL, ?6, ?7, ?8, ?9)",
                params![
                    new_turn_id,
                    session_id,
                    source,
                    stream_run.and_then(|run| run.stream_id.as_deref()),
                    replacement_message_id,
                    now,
                    ui_surface.map(crate::pet::ChatUiSurface::as_str),
                    client_request_id,
                    request_fingerprint,
                ],
            )?;

            let context_changed = tx.execute(
                "UPDATE sessions
                 SET context_json = ?1,
                     context_revision = context_revision + 1,
                     context_run_id = NULL,
                     updated_at = ?2
                 WHERE id = ?3",
                params![rewound_context, now, session_id],
            )?;
            if context_changed != 1 {
                anyhow::bail!("session context rewind affected {context_changed} rows");
            }

            let stream_registration = stream_run
                .map(|stream_run| {
                    debug_assert_eq!(stream_run.session_id, session_id);
                    debug_assert_eq!(stream_run.turn_id.as_deref(), Some(new_turn_id));
                    Self::create_stream_run_in_transaction(&tx, stream_run, stop_admission)
                })
                .transpose()?;
            tx.commit()?;
            Ok((
                replacement_message_id,
                removed,
                previous_had_ui_surface || ui_surface.is_some(),
                stream_registration,
            ))
        })();

        if result.is_ok() {
            let cwd =
                crate::session::effective_session_working_dir(Some(session_id)).unwrap_or_default();
            if let Err(error) =
                crate::hooks::transcript::TranscriptMirror::rewrite_session(self, session_id, &cwd)
            {
                crate::app_warn!(
                    "hooks",
                    "transcript",
                    "failed to rewrite transcript after message edit: session_id={} error={}",
                    session_id,
                    error
                );
            }
        }
        if matches!(&result, Ok((_, _, true, _))) {
            crate::pet::emit_activity_changed();
        }

        match &result {
            Ok((replacement_message_id, removed, _, _)) => crate::app_info!(
                "session",
                "edit_resend",
                "replaced latest user turn atomically: session_id={} user_message_id={} replacement_message_id={} removed_messages={}",
                session_id,
                user_message_id,
                replacement_message_id,
                removed
            ),
            Err(error) => crate::app_warn!(
                "session",
                "edit_resend",
                "failed to rewind latest user turn: session_id={} user_message_id={} error={}",
                session_id,
                user_message_id,
                error
            ),
        }
        result.map(|(replacement_message_id, _, _, registration)| {
            (replacement_message_id, registration)
        })
    }

    fn fork_session_with_boundary(
        &self,
        source_session_id: &str,
        source_message_id: Option<i64>,
        exclude_boundary: bool,
        mode: ForkMode,
    ) -> Result<crate::session::ForkSessionResult> {
        let new_session_id = uuid::Uuid::new_v4().to_string();
        let fork_result = (|| -> Result<Option<String>> {
            let mut conn = self
                .conn
                .lock()
                .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
            let tx = conn.transaction()?;

            let (
                source_title,
                source_title_source,
                agent_id,
                provider_id,
                provider_name,
                model_id,
                temperature,
                reasoning_effort,
                runtime_defaults_initialized,
                project_id,
                permission_mode,
                sandbox_mode,
                execution_mode,
                workflow_mode,
                working_dir,
                source_context_json,
                kind,
                incognito,
                is_cron,
                parent_session_id,
            ): (
                Option<String>,
                String,
                String,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<f64>,
                Option<String>,
                i64,
                Option<String>,
                String,
                String,
                String,
                String,
                Option<String>,
                Option<String>,
                String,
                i64,
                i64,
                Option<String>,
            ) = tx
                .query_row(
                    "SELECT title, title_source, agent_id, provider_id, provider_name, model_id,
                        temperature, reasoning_effort, runtime_defaults_initialized, project_id,
                        permission_mode, sandbox_mode,
                        execution_mode, workflow_mode, working_dir, context_json, kind, incognito,
                        is_cron, parent_session_id
                 FROM sessions WHERE id = ?1",
                    params![source_session_id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                            row.get(6)?,
                            row.get(7)?,
                            row.get(8)?,
                            row.get(9)?,
                            row.get(10)?,
                            row.get(11)?,
                            row.get(12)?,
                            row.get(13)?,
                            row.get(14)?,
                            row.get(15)?,
                            row.get(16)?,
                            row.get(17)?,
                            row.get(18)?,
                            row.get(19)?,
                        ))
                    },
                )
                .optional()?
                .ok_or_else(|| {
                    anyhow::anyhow!("source session not found: {}", source_session_id)
                })?;

            if incognito != 0 {
                anyhow::bail!("incognito sessions cannot be forked");
            }
            let imported: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM session_import_sources WHERE session_id = ?1)",
                params![source_session_id],
                |row| row.get(0),
            )?;
            if imported {
                anyhow::bail!("imported Codex sessions cannot be forked");
            }
            // Regular top-level chats and design-space threads are forkable; the
            // latter产物仍是设计线程（补建 design_chat_threads 锚点见下）。cron / 子会话 /
            // 其它隐藏 kind（side / knowledge / eval_fixture）与 incognito 仍拒。侧聊只允许
            // 从普通顶层会话创建，避免专属空间的工具裁剪和归属语义漂移。
            let is_forkable_kind = match mode {
                ForkMode::FirstClass => {
                    kind == SessionKind::Regular.as_str() || kind == SessionKind::Design.as_str()
                }
                ForkMode::SideChat => kind == SessionKind::Regular.as_str(),
            };
            if is_cron != 0 || parent_session_id.is_some() || !is_forkable_kind {
                anyhow::bail!("only regular top-level sessions can be forked");
            }
            let private_assistant_history: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM personal_assistant_private_sessions WHERE session_id = ?1)",
                [source_session_id],
                |row| row.get(0),
            )?;
            if private_assistant_history {
                anyhow::bail!("Private assistant work must remain in its original conversation");
            }
            if mode == ForkMode::SideChat {
                let has_channel_table: bool = tx.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM sqlite_master
                         WHERE type = 'table' AND name = 'channel_conversations'
                     )",
                    [],
                    |row| row.get(0),
                )?;
                if has_channel_table {
                    let is_channel: bool = tx.query_row(
                        "SELECT EXISTS(
                            SELECT 1 FROM channel_conversations WHERE session_id = ?1
                         )",
                        params![source_session_id],
                        |row| row.get(0),
                    )?;
                    if is_channel {
                        anyhow::bail!("IM channel sessions cannot create side chats");
                    }
                }
            }

            let active_turn_boundary: Option<(String, i64)> = if mode == ForkMode::SideChat {
                tx.query_row(
                    "SELECT id, user_message_id FROM chat_turns
                     WHERE session_id = ?1
                       AND status IN ('running', 'cancelling')
                       AND user_message_id IS NOT NULL
                     ORDER BY user_message_id ASC LIMIT 1",
                    params![source_session_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?
            } else {
                None
            };
            let (source_message_id, exclude_boundary) = active_turn_boundary
                .as_ref()
                .map(|(_, user_message_id)| (Some(*user_message_id), true))
                .unwrap_or((source_message_id, exclude_boundary));

            let side_context_json = if mode == ForkMode::SideChat {
                match active_turn_boundary.as_ref() {
                    None => source_context_json,
                    Some((turn_id, user_message_id)) => {
                        let persistence_run: Option<(String, Option<String>)> = tx
                            .query_row(
                                "SELECT run_id, base_context_json FROM chat_stream_runs
                                 WHERE session_id = ?1 AND turn_id = ?2
                                 ORDER BY started_at DESC LIMIT 1",
                                params![source_session_id, turn_id],
                                |row| Ok((row.get(0)?, row.get(1)?)),
                            )
                            .optional()?;
                        let (run_id, base_context_json) = persistence_run.ok_or_else(|| {
                            anyhow::anyhow!(
                                "active source turn has no durable context boundary; retry side chat creation"
                            )
                        })?;
                        match base_context_json {
                            Some(base_context_json) => {
                                (base_context_json != "null").then_some(base_context_json)
                            }
                            None => {
                                let user_content: String = tx.query_row(
                                    "SELECT content FROM messages WHERE session_id = ?1 AND id = ?2",
                                    params![source_session_id, user_message_id],
                                    |row| row.get(0),
                                )?;
                                let checkpoint: String = tx
                                    .query_row(
                                        "SELECT context_json FROM chat_stream_context_checkpoints
                                         WHERE run_id = ?1 AND through_seq = 0
                                         ORDER BY attempt_no DESC LIMIT 1",
                                        params![run_id],
                                        |row| row.get(0),
                                    )
                                    .optional()?
                                    .ok_or_else(|| {
                                        anyhow::anyhow!(
                                            "active source turn context boundary is not durable yet; retry side chat creation"
                                        )
                                    })?;
                                Some(rewind_provider_context_before_user(
                                    &checkpoint,
                                    &user_content,
                                    true,
                                )?)
                            }
                        }
                    }
                }
            } else {
                None
            };

            let side_context_json = side_context_json
                .map(|json| -> Result<String> {
                    let mut history: Vec<serde_json::Value> = serde_json::from_str(&json)?;
                    for message in &mut history {
                        crate::context_compact::mark_side_snapshot(message);
                    }
                    Ok(serde_json::to_string(&history)?)
                })
                .transpose()?;

            if let Some(message_id) = source_message_id {
                let exists: i64 = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM messages WHERE session_id = ?1 AND id = ?2)",
                    params![source_session_id, message_id],
                    |row| row.get(0),
                )?;
                if exists == 0 {
                    anyhow::bail!("source message not found in session: {}", message_id);
                }
            }

            let boundary_attachments_meta = if mode == ForkMode::FirstClass && exclude_boundary {
                let (role, attachments_meta): (String, Option<String>) = tx.query_row(
                    "SELECT role, attachments_meta FROM messages
                     WHERE session_id = ?1 AND id = ?2",
                    params![source_session_id, source_message_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                if role != MessageRole::User.as_str() {
                    anyhow::bail!("exclusive fork boundary must be a user message");
                }
                attachments_meta
            } else {
                None
            };

            let active_streaming_rows: i64 = tx.query_row(
                "SELECT COUNT(*) FROM messages
             WHERE session_id = ?1
               AND (?2 IS NULL OR (?3 = 0 AND id <= ?2) OR (?3 = 1 AND id < ?2))
               AND stream_status = 'streaming'",
                params![source_session_id, source_message_id, exclude_boundary],
                |row| row.get(0),
            )?;
            if active_streaming_rows > 0 {
                anyhow::bail!(
                    "session has an active response; wait for it to finish before forking"
                );
            }

            let copied_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM messages
             WHERE session_id = ?1
               AND (?2 IS NULL OR (?3 = 0 AND id <= ?2) OR (?3 = 1 AND id < ?2))",
                params![source_session_id, source_message_id, exclude_boundary],
                |row| row.get(0),
            )?;
            if copied_count == 0 && !exclude_boundary && mode == ForkMode::FirstClass {
                anyhow::bail!("cannot fork an empty session");
            }

            let (inferred_title, title_source) = if mode == ForkMode::SideChat {
                (None, crate::session_title::TITLE_SOURCE_MANUAL.to_string())
            } else {
                let has_source_title = source_title
                    .as_deref()
                    .is_some_and(|title| !title.trim().is_empty());
                let inferred_title: Option<String> = if has_source_title {
                    source_title.clone()
                } else {
                    tx.query_row(
                        "SELECT content FROM messages
                         WHERE session_id = ?1
                           AND (?2 IS NULL OR (?3 = 0 AND id <= ?2) OR (?3 = 1 AND id < ?2))
                           AND role = 'user'
                           AND length(trim(content)) > 0
                         ORDER BY id ASC LIMIT 1",
                        params![source_session_id, source_message_id, exclude_boundary],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?
                    .map(|content| crate::truncate_utf8(content.trim(), 80).to_string())
                    .filter(|title| !title.is_empty())
                };
                let title_source = if has_source_title {
                    source_title_source
                } else if inferred_title.is_some() {
                    crate::session_title::TITLE_SOURCE_FIRST_MESSAGE.to_string()
                } else {
                    crate::session_title::TITLE_SOURCE_MANUAL.to_string()
                };
                // Fork 出的会话标题默认与源一模一样——追加 `(1)`/`(2)`/… 序号去重。
                let dedup_project_filter: Option<&str> = if kind == SessionKind::Design.as_str() {
                    project_id.as_deref()
                } else {
                    None
                };
                let inferred_title = match inferred_title {
                    Some(title) => Some(Self::dedup_fork_title(
                        &tx,
                        &kind,
                        dedup_project_filter,
                        &title,
                    )?),
                    None => None,
                };
                (inferred_title, title_source)
            };

            let copied_through_message_id = if source_message_id.is_some() {
                tx.query_row(
                    "SELECT MAX(id) FROM messages
                     WHERE session_id = ?1
                       AND (?2 IS NULL OR (?3 = 0 AND id <= ?2) OR (?3 = 1 AND id < ?2))",
                    params![source_session_id, source_message_id, exclude_boundary],
                    |row| row.get::<_, Option<i64>>(0),
                )?
            } else {
                None
            };

            let target_kind = match mode {
                ForkMode::FirstClass => kind.as_str(),
                ForkMode::SideChat => SessionKind::Side.as_str(),
            };
            let now = chrono::Utc::now().to_rfc3339();
            tx.execute(
            "INSERT INTO sessions (
                id, title, title_source, agent_id, provider_id, provider_name, model_id,
                temperature, reasoning_effort, runtime_defaults_initialized, created_at, updated_at,
                context_json, parent_session_id, project_id, permission_mode, sandbox_mode, execution_mode,
                workflow_mode, working_dir, kind, forked_from_session_id, forked_from_message_id
             )
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, NULL, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)",
            params![
                new_session_id,
                inferred_title,
                title_source,
                agent_id,
                provider_id,
                provider_name,
                model_id,
                temperature,
                reasoning_effort,
                runtime_defaults_initialized,
                now,
                now,
                side_context_json,
                project_id,
                permission_mode,
                sandbox_mode,
                execution_mode,
                if mode == ForkMode::SideChat { "off" } else { workflow_mode.as_str() },
                working_dir,
                target_kind,
                source_session_id,
                copied_through_message_id,
            ],
        )?;

            if mode == ForkMode::SideChat {
                // Discovery state belongs to the copied context. Preserve its
                // activation order, but not runtime ownership or approvals:
                // schemas/execution still pass through the side's live gates.
                tx.execute(
                    "UPDATE sessions SET side_snapshot_context_version = 1 WHERE id = ?1",
                    params![new_session_id],
                )?;
                tx.execute(
                    "INSERT INTO session_skill_activation (session_id, skill_name, activated_at)
                     SELECT ?1, skill_name, activated_at FROM session_skill_activation
                      WHERE session_id = ?2",
                    params![new_session_id, source_session_id],
                )?;
                tx.execute(
                    "INSERT INTO session_tool_activation (session_id, tool_name, activated_at)
                     SELECT ?1, tool_name, activated_at FROM session_tool_activation
                      WHERE session_id = ?2",
                    params![new_session_id, source_session_id],
                )?;
                tx.execute(
                    "UPDATE sessions SET awareness_config_json = (
                        SELECT awareness_config_json FROM sessions WHERE id = ?1
                     ) WHERE id = ?2",
                    params![source_session_id, new_session_id],
                )?;
                tx.execute(
                    "INSERT INTO session_memory_policy (
                        session_id, use_memories, contribute_to_memories, updated_at
                     )
                     SELECT ?1, use_memories, contribute_to_memories, ?2
                     FROM session_memory_policy WHERE session_id = ?3",
                    params![new_session_id, now, source_session_id],
                )?;
                // A bare kernel/test database need not have the optional KB
                // registry yet. If present, preserve only this source's explicit
                // bindings; project bindings still follow the copied project_id.
                let has_knowledge_bindings: bool = tx.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM sqlite_master
                         WHERE type = 'table' AND name = 'session_knowledge_bases'
                     )",
                    [],
                    |row| row.get(0),
                )?;
                if has_knowledge_bindings {
                    tx.execute(
                        "INSERT INTO session_knowledge_bases (session_id, kb_id, access, created_at)
                         SELECT ?1, kb_id, access, ?2 FROM session_knowledge_bases
                          WHERE session_id = ?3",
                        params![new_session_id, chrono::Utc::now().timestamp_millis(), source_session_id],
                    )?;
                }
            }

            tx.execute(
                "INSERT INTO messages (
                session_id, role, content, timestamp, attachments_meta, model,
                tokens_in, tokens_out, reasoning_effort, tool_call_id, tool_name,
                tool_arguments, tool_result, tool_duration_ms, is_error, thinking,
                ttft_ms, tokens_in_last, tokens_cache_creation, tokens_cache_read,
                tool_metadata, stream_status, source, is_side_snapshot
             )
             SELECT ?1, role, content, timestamp, attachments_meta, model,
                tokens_in, tokens_out, reasoning_effort, tool_call_id, tool_name,
                tool_arguments, tool_result, tool_duration_ms, is_error, thinking,
                ttft_ms, tokens_in_last, tokens_cache_creation, tokens_cache_read,
                tool_metadata,
                CASE WHEN stream_status = 'orphaned' THEN 'recovered' ELSE stream_status END,
                source,
                CASE WHEN ?5 = 1 THEN 1 ELSE is_side_snapshot END
             FROM messages
             WHERE session_id = ?2
               AND (?3 IS NULL OR (?4 = 0 AND id <= ?3) OR (?4 = 1 AND id < ?3))
             ORDER BY id ASC",
                params![
                    new_session_id,
                    source_session_id,
                    source_message_id,
                    exclude_boundary,
                    mode == ForkMode::SideChat
                ],
            )?;

            if mode == ForkMode::SideChat {
                let source_ids = {
                    let mut stmt = tx.prepare(
                        "SELECT id FROM messages WHERE session_id = ?1
                         AND (?2 IS NULL OR (?3 = 0 AND id <= ?2) OR (?3 = 1 AND id < ?2))
                         ORDER BY id",
                    )?;
                    let ids = stmt
                        .query_map(
                            params![source_session_id, source_message_id, exclude_boundary],
                            |row| row.get::<_, i64>(0),
                        )?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    ids
                };
                let target_ids = {
                    let mut stmt =
                        tx.prepare("SELECT id FROM messages WHERE session_id = ?1 ORDER BY id")?;
                    let ids = stmt
                        .query_map(params![new_session_id], |row| row.get::<_, i64>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    ids
                };
                anyhow::ensure!(
                    source_ids.len() == target_ids.len(),
                    "side snapshot message map mismatch"
                );
                let message_ids = source_ids.into_iter().zip(target_ids).collect();
                super::result_store::copy_side_chat_result_refs(
                    &tx,
                    source_session_id,
                    &new_session_id,
                    &message_ids,
                    side_context_json.as_deref(),
                    &now,
                )?;
            }

            let attachment_meta_rewrites = {
                let mut stmt = tx.prepare(
                    "SELECT DISTINCT attachments_meta FROM messages
                 WHERE session_id = ?1
                   AND (?2 IS NULL OR (?3 = 0 AND id <= ?2) OR (?3 = 1 AND id < ?2))
                   AND attachments_meta IS NOT NULL",
                )?;
                let raw_values = stmt
                    .query_map(
                        params![source_session_id, source_message_id, exclude_boundary],
                        |row| row.get::<_, String>(0),
                    )?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                raw_values
                    .into_iter()
                    .map(|raw| {
                        let rewritten = crate::attachments::fork_attachments_meta(
                            source_session_id,
                            &new_session_id,
                            &raw,
                        )?;
                        Ok((raw, rewritten))
                    })
                    .collect::<Result<Vec<_>>>()?
            };

            for (raw, rewritten) in attachment_meta_rewrites {
                if raw != rewritten {
                    tx.execute(
                        "UPDATE messages SET attachments_meta = ?1
                     WHERE session_id = ?2 AND attachments_meta = ?3",
                        params![rewritten, new_session_id, raw],
                    )?;
                }
            }

            let draft_attachments_meta = boundary_attachments_meta
                .as_deref()
                .map(|raw| {
                    crate::attachments::fork_attachments_meta(
                        source_session_id,
                        &new_session_id,
                        raw,
                    )
                })
                .transpose()?;

            // 设计线程 fork：补建 `design_chat_threads` 锚点，让设计工具经
            // `project_for_session` 解析回源设计项目（否则会落到新草稿项目）。以锚表为
            // 权威来源读源 project_id，不依赖被复制的 `sessions.project_id`。
            if mode == ForkMode::FirstClass && kind == SessionKind::Design.as_str() {
                let src_project: Option<String> = tx
                    .query_row(
                        "SELECT project_id FROM design_chat_threads WHERE session_id = ?1",
                        params![source_session_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                match src_project {
                    Some(pid) => {
                        let now_ms = chrono::Utc::now().timestamp_millis();
                        tx.execute(
                            "INSERT INTO design_chat_threads (session_id, project_id, created_at)
                             VALUES (?1, ?2, ?3)
                             ON CONFLICT(session_id) DO NOTHING",
                            params![new_session_id, pid, now_ms],
                        )?;
                    }
                    None => {
                        crate::app_warn!(
                            "design",
                            "fork",
                            "design source {} has no thread anchor; forked session {} left unanchored",
                            source_session_id,
                            new_session_id
                        );
                    }
                }
            }

            let last_message_id: Option<i64> = tx.query_row(
                "SELECT MAX(id) FROM messages WHERE session_id = ?1",
                params![new_session_id],
                |row| row.get(0),
            )?;
            if let Some(last_message_id) = last_message_id {
                tx.execute(
                    "UPDATE sessions SET last_read_message_id = ?1 WHERE id = ?2",
                    params![last_message_id, new_session_id],
                )?;
            }

            tx.commit()?;
            Ok(draft_attachments_meta)
        })();

        let draft_attachments_meta = match fork_result {
            Ok(meta) => meta,
            Err(error) => {
                if let Ok(attachments_dir) = crate::paths::attachments_dir(&new_session_id) {
                    let _ = std::fs::remove_dir_all(attachments_dir);
                }
                return Err(error);
            }
        };

        let session = self
            .get_session(&new_session_id)?
            .ok_or_else(|| anyhow::anyhow!("forked session disappeared: {}", new_session_id))?;
        Ok(crate::session::ForkSessionResult {
            session,
            draft_attachments_meta,
        })
    }

    /// Split a session title into its base and optional trailing ` (N)` sequence.
    /// `"配色方案 (2)"` → `("配色方案", Some(2))`; `"配色方案"` → `("配色方案", None)`;
    /// non-numeric / malformed suffixes (`"Foo (x)"`) return the whole title as base.
    fn split_title_seq(title: &str) -> (&str, Option<u64>) {
        let trimmed = title.trim_end();
        if !trimmed.ends_with(')') {
            return (title, None);
        }
        let Some(open) = trimmed.rfind(" (") else {
            return (title, None);
        };
        let digits = &trimmed[open + 2..trimmed.len() - 1];
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return (title, None);
        }
        match digits.parse::<u64>() {
            Ok(n) => (&trimmed[..open], Some(n)),
            Err(_) => (title, None),
        }
    }

    /// Append a `(N)` sequence to a fork's candidate title so it doesn't collide
    /// with existing sessions. `base` is the candidate with any trailing ` (N)`
    /// stripped (so forking `"Foo (2)"` continues the series rather than nesting).
    /// The family is scoped to `kind` (and `project_filter` when Some — design
    /// threads dedup within their project). Returns the candidate unchanged when
    /// no same-base title exists (e.g. an inferred title with no collision).
    fn dedup_fork_title(
        tx: &rusqlite::Transaction,
        kind: &str,
        project_filter: Option<&str>,
        candidate: &str,
    ) -> Result<String> {
        let (base, _) = Self::split_title_seq(candidate.trim());
        let base = base.trim();
        if base.is_empty() {
            return Ok(candidate.to_string());
        }
        let mut stmt = tx.prepare(
            "SELECT title FROM sessions
             WHERE kind = ?1
               AND (?2 IS NULL OR project_id = ?2)
               AND title IS NOT NULL",
        )?;
        let titles = stmt
            .query_map(params![kind, project_filter], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut max_seq: Option<u64> = None;
        for existing in &titles {
            let (ebase, eseq) = Self::split_title_seq(existing.trim());
            if ebase.trim() == base {
                let seq = eseq.unwrap_or(0);
                max_seq = Some(max_seq.map_or(seq, |m| m.max(seq)));
            }
        }
        match max_seq {
            Some(m) => Ok(format!("{base} ({})", m + 1)),
            None => Ok(candidate.to_string()),
        }
    }

    /// Kernel admission needs only the classification, without any feature
    /// tables used by the owner-facing session metadata projection.
    pub(crate) fn get_session_kind(&self, session_id: &str) -> Result<Option<SessionKind>> {
        let conn = self.read_conn()?;
        Ok(conn
            .query_row(
                "SELECT COALESCE(kind,'regular') FROM sessions WHERE id = ?1",
                [session_id],
                |row| Ok(SessionKind::from_db_string(&row.get::<_, String>(0)?)),
            )
            .optional()?)
    }

    /// Set a session's classification (see [`SessionKind`]). Used by the
    /// knowledge-space chat entry to mark a freshly-created session as a
    /// `Knowledge` conversation so it is hidden from the main session list.
    pub fn set_session_kind(&self, session_id: &str, kind: SessionKind) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        conn.execute(
            "UPDATE sessions SET kind = ?1 WHERE id = ?2",
            params![kind.as_str(), session_id],
        )?;
        Ok(())
    }

    /// Move a session to a project (or remove it from the current project when `project_id` is `None`).
    pub fn set_session_project(&self, session_id: &str, project_id: Option<&str>) -> Result<()> {
        if self.is_codex_imported_session(session_id)? {
            anyhow::bail!("Imported Codex conversations are read-only");
        }
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        conn.execute(
            "UPDATE sessions SET project_id = ?1 WHERE id = ?2",
            params![project_id, session_id],
        )?;
        Ok(())
    }

    /// Clear `project_id` from every session that currently references it.
    /// Used by `ProjectDB::delete` so deleting a project does not cascade-delete
    /// its sessions — they simply become unassigned.
    pub fn clear_project_from_sessions(&self, project_id: &str) -> Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let n = conn.execute(
            "UPDATE sessions SET project_id = NULL WHERE project_id = ?1",
            params![project_id],
        )?;
        Ok(n)
    }

    /// Return up to 5 (session_id, agent_id) pairs whose session id starts
    /// with `prefix` — used by the plan-files migration to map legacy
    /// short-id filenames back to their owning session/agent. Cap is 5
    /// because callers care about "is this prefix unique?" not full lists.
    pub fn find_sessions_by_id_prefix(&self, prefix: &str) -> Result<Vec<(String, String)>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt =
            conn.prepare("SELECT id, agent_id FROM sessions WHERE id LIKE ?1 || '%' LIMIT 5")?;
        let rows = stmt.query_map(params![prefix], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// List all sessions, ordered by most recently updated.
    /// Optionally filter by agent_id.
    pub fn list_sessions(&self, agent_id: Option<&str>) -> Result<Vec<SessionMeta>> {
        let (sessions, _) =
            self.list_sessions_paged(agent_id, ProjectFilter::All, None, None, None)?;
        Ok(sessions)
    }

    /// List sessions eligible for external or model-facing discovery. Owner
    /// UI listings keep using `list_sessions` to show imported copies.
    pub fn list_sessions_excluding_imported(
        &self,
        agent_id: Option<&str>,
    ) -> Result<Vec<SessionMeta>> {
        let (sessions, _) = self.list_sessions_paged_inner(
            agent_id,
            ProjectFilter::All,
            ParentSessionFilter::All,
            None,
            None,
            None,
            "s.updated_at DESC",
            false,
            PinnedSessionFilter::All,
            true,
        )?;
        Ok(sessions)
    }

    /// Owner assistant discovery includes its private work conversations while
    /// requiring the same live eligibility used at actual dispatch.
    pub fn list_sessions_for_personal_assistant(
        &self,
        agent_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SessionMeta>> {
        let conn = self.read_conn()?;
        let sql = format!(
            "{} WHERE s.incognito = 0 AND s.archived_at IS NULL
             AND s.kind = 'regular' AND s.is_cron = 0 AND s.parent_session_id IS NULL
             AND cc.session_id IS NULL AND (?1 IS NULL OR s.agent_id = ?1)
             AND NOT EXISTS (SELECT 1 FROM session_import_sources i WHERE i.session_id = s.id)
             ORDER BY s.updated_at DESC LIMIT ?2",
            session_meta_select()
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![agent_id, limit.min(200) as i64],
            Self::row_to_session_meta,
        )?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Model-facing discovery excludes externally imported transcripts. Owner
    /// UI listings continue to use `list_sessions` and can display the copies.
    pub fn list_sessions_for_model(
        &self,
        agent_id: Option<&str>,
        include_cron: bool,
        limit: usize,
    ) -> Result<Vec<SessionMeta>> {
        let conn = self.read_conn()?;
        let mut sql = format!(
            "{} WHERE s.incognito = 0 AND s.archived_at IS NULL
             AND s.kind NOT IN ('side','knowledge','design','eval_fixture','personal_assistant','personal_assistant_im','personal_assistant_research')
             AND (?1 IS NULL OR s.agent_id = ?1)
             AND NOT EXISTS (SELECT 1 FROM personal_assistant_private_sessions pa WHERE pa.session_id = s.id)
             AND NOT EXISTS (SELECT 1 FROM session_import_sources src WHERE src.session_id = s.id)",
            session_meta_select()
        );
        if !include_cron {
            sql.push_str(" AND s.is_cron = 0");
        }
        sql.push_str(" ORDER BY s.updated_at DESC LIMIT ?2");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![agent_id, limit as i64], Self::row_to_session_meta)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// List the durable side conversations owned by one regular source session.
    /// They are intentionally absent from all global/sidebar/search listings and
    /// are discoverable only through this parent-scoped relation.
    pub fn list_side_chats(&self, source_session_id: &str) -> Result<Vec<SessionMeta>> {
        let conn = self.read_conn()?;
        let sql = format!(
            "{} WHERE s.kind = ?1 AND s.forked_from_session_id = ?2
             AND s.archived_at IS NULL ORDER BY s.created_at ASC, s.id ASC",
            session_meta_select()
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![SessionKind::Side.as_str(), source_session_id],
            Self::row_to_session_meta,
        )?;
        let mut sessions = Vec::new();
        for row in rows {
            sessions.push(row?);
        }
        Ok(sessions)
    }

    /// Include archived side conversations for owner-lifecycle cleanup. Product
    /// discovery deliberately uses [`Self::list_side_chats`] instead.
    fn list_owned_side_chats_for_delete_on(
        conn: &Connection,
        source_session_id: &str,
    ) -> Result<Vec<SessionMeta>> {
        let sql = format!(
            "{} WHERE s.kind = ?1 AND s.forked_from_session_id = ?2
             ORDER BY s.created_at ASC, s.id ASC",
            session_meta_select()
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![SessionKind::Side.as_str(), source_session_id],
            Self::row_to_session_meta,
        )?;
        let mut sessions = Vec::new();
        for row in rows {
            sessions.push(row?);
        }
        Ok(sessions)
    }

    /// Paginated session list. Returns `(sessions, total_count)`.
    /// When `limit` is `None`, all sessions are returned (backwards-compatible).
    ///
    /// `project_filter` selects which sessions appear based on their project assignment:
    /// * [`ProjectFilter::All`] — no project filter (default behavior)
    /// * [`ProjectFilter::Unassigned`] — only sessions with `project_id IS NULL`
    /// * [`ProjectFilter::InProject`] — only sessions in the given project
    pub fn list_sessions_paged(
        &self,
        agent_id: Option<&str>,
        project_filter: ProjectFilter<'_>,
        limit: Option<u32>,
        offset: Option<u32>,
        active_session_id: Option<&str>,
    ) -> Result<(Vec<SessionMeta>, u32)> {
        self.list_sessions_paged_inner(
            agent_id,
            project_filter,
            ParentSessionFilter::All,
            limit,
            offset,
            active_session_id,
            "s.updated_at DESC",
            false,
            PinnedSessionFilter::All,
            false,
        )
    }

    /// Sidebar-facing session list. Pinned sessions sort above the normal
    /// updated-at ordering; internal "recent session" callers should keep
    /// using [`Self::list_sessions_paged`] so old pins cannot crowd out fresh
    /// activity from a limited candidate window.
    pub fn list_sessions_paged_for_sidebar(
        &self,
        agent_id: Option<&str>,
        project_filter: ProjectFilter<'_>,
        parent_filter: ParentSessionFilter,
        limit: Option<u32>,
        offset: Option<u32>,
        active_session_id: Option<&str>,
        pinned_filter: PinnedSessionFilter,
    ) -> Result<(Vec<SessionMeta>, u32)> {
        self.list_sessions_paged_inner(
            agent_id,
            project_filter,
            parent_filter,
            limit,
            offset,
            active_session_id,
            "s.pinned_at IS NULL ASC, s.pinned_at DESC, s.updated_at DESC, s.id ASC",
            // Cron run sessions are surfaced in the cron panel's "conversations"
            // timeline, never the main sidebar list.
            true,
            pinned_filter,
            false,
        )
    }

    /// Recent regular user-facing chats, ordered by activity. This mirrors
    /// [`SessionMeta::is_regular_chat`] at the SQL layer so small LIMIT windows
    /// cannot be consumed by cron / subagent / channel / incognito / knowledge
    /// sessions before the caller gets a chance to filter them.
    pub fn list_recent_regular_chats(&self, limit: u32) -> Result<(Vec<SessionMeta>, u32)> {
        self.list_recent_regular_chats_inner(limit, false)
    }

    fn list_recent_regular_chats_inner(
        &self,
        limit: u32,
        exclude_imported: bool,
    ) -> Result<(Vec<SessionMeta>, u32)> {
        let conn = self.read_conn()?;
        let mut regular_where = format!(" WHERE {}", regular_session_scope_sql("s"));
        if exclude_imported {
            regular_where.push_str(
                " AND NOT EXISTS (SELECT 1 FROM session_import_sources src WHERE src.session_id = s.id)",
            );
        }
        let count_sql = format!("SELECT COUNT(*) FROM sessions s{regular_where}");
        let total: u32 = conn.query_row(&count_sql, [], |r| r.get::<_, u32>(0))?;
        let sql = format!(
            "{}{regular_where} ORDER BY s.updated_at DESC LIMIT ?1",
            session_meta_select()
        );

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![limit], Self::row_to_session_meta)?;
        let mut sessions = Vec::new();
        for row in rows {
            sessions.push(row?);
        }

        Ok((sessions, total))
    }

    /// Existing-conversation candidates for the typed `@session` picker.
    /// Eligibility and distinctness are applied before LIMIT so channel rows
    /// or repeated message hits cannot crowd out user-facing conversations.
    pub fn list_session_mention_candidates(
        &self,
        query: &str,
        exclude_session_id: Option<&str>,
        limit: u32,
    ) -> Result<Vec<SessionMeta>> {
        if limit == 0 {
            return Ok(Vec::new());
        }

        let candidate_limit = limit.saturating_add(u32::from(exclude_session_id.is_some()));
        let mut candidates = if query.trim().is_empty() {
            self.list_recent_regular_chats_inner(candidate_limit, true)?
                .0
        } else {
            let matches =
                self.search_distinct_regular_session_ids(query, candidate_limit as usize)?;
            let mut sessions = Vec::with_capacity(matches.len());
            for session_id in matches {
                if let Some(session) = self.get_session(&session_id)? {
                    sessions.push(session);
                }
            }
            sessions
        };

        candidates.retain(|session| {
            session.is_regular_chat() && exclude_session_id != Some(session.id.as_str())
        });
        candidates.truncate(limit as usize);
        Ok(candidates)
    }

    fn search_distinct_regular_session_ids(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<String>> {
        if limit == 0 {
            return Ok(Vec::new());
        }

        let fts_query = sanitize_fts_query(query);
        let trigram_query = sanitize_trigram_query(query);
        let like_pattern = build_search_like_pattern(query);
        if fts_query.is_empty() && trigram_query.is_empty() && like_pattern.is_none() {
            return Ok(Vec::new());
        }

        let conn = self.read_conn()?;
        let session_scope = format!(
            "{} AND NOT EXISTS (SELECT 1 FROM session_import_sources src WHERE src.session_id = s.id)",
            regular_session_scope_sql("s")
        );
        let mut results = Vec::new();
        let mut seen = HashSet::new();

        if let Some(pattern) = like_pattern.as_deref() {
            let sql = format!(
                "SELECT s.id
                 FROM sessions s
                 WHERE {session_scope}
                   AND COALESCE(s.title, '') LIKE ?1 ESCAPE '\\'
                 ORDER BY s.updated_at DESC
                 LIMIT {}",
                limit
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![pattern], |row| row.get::<_, String>(0))?;
            for session_id in rows.flatten() {
                if seen.insert(session_id.clone()) {
                    results.push(session_id);
                }
            }
        }

        if !fts_query.is_empty() && results.len() < limit {
            let sql = format!(
                "SELECT m.session_id, MIN(fts.rank) AS best_rank
                 FROM messages_fts fts
                 JOIN assistant_visible_messages m ON m.id = fts.rowid
                 JOIN sessions s ON s.id = m.session_id
                 WHERE messages_fts MATCH ?1
                   AND m.role IN ('user', 'assistant')
                   AND {session_scope}
                 GROUP BY m.session_id
                 ORDER BY best_rank
                 LIMIT {}",
                limit
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![fts_query], |row| row.get::<_, String>(0))?;
            for session_id in rows.flatten() {
                if results.len() >= limit {
                    break;
                }
                if seen.insert(session_id.clone()) {
                    results.push(session_id);
                }
            }
        }

        if !trigram_query.is_empty() && results.len() < limit {
            let sql = format!(
                "SELECT m.session_id, MIN(tri.rank) AS best_rank
                 FROM messages_trigram_fts tri
                 JOIN assistant_visible_messages m ON m.id = tri.rowid
                 JOIN sessions s ON s.id = m.session_id
                 WHERE messages_trigram_fts MATCH ?1
                   AND m.role IN ('user', 'assistant')
                   AND {session_scope}
                 GROUP BY m.session_id
                 ORDER BY best_rank
                 LIMIT {}",
                limit
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![trigram_query], |row| row.get::<_, String>(0))?;
            for session_id in rows.flatten() {
                if results.len() >= limit {
                    break;
                }
                if seen.insert(session_id.clone()) {
                    results.push(session_id);
                }
            }
        }

        Ok(results)
    }

    /// Recent top-level, user-facing chats for one project. Internal session
    /// kinds are filtered before LIMIT so overview cards and rows share a
    /// stable, user-understandable count.
    pub fn list_recent_regular_chats_for_project(
        &self,
        project_id: &str,
        limit: u32,
    ) -> Result<(Vec<SessionMeta>, u32)> {
        let conn = self.read_conn()?;
        let regular_where = format!(
            " WHERE s.project_id = ?1 AND {}",
            regular_session_scope_sql("s")
        );
        let count_sql = format!("SELECT COUNT(*) FROM sessions s{regular_where}");
        let total: u32 = conn.query_row(&count_sql, params![project_id], |r| r.get(0))?;
        let sql = format!(
            "{}{regular_where} ORDER BY s.updated_at DESC LIMIT ?2",
            session_meta_select()
        );

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![project_id, limit], Self::row_to_session_meta)?;
        let mut sessions = Vec::new();
        for row in rows {
            sessions.push(row?);
        }

        Ok((sessions, total))
    }

    fn list_sessions_paged_inner(
        &self,
        agent_id: Option<&str>,
        project_filter: ProjectFilter<'_>,
        parent_filter: ParentSessionFilter,
        limit: Option<u32>,
        offset: Option<u32>,
        active_session_id: Option<&str>,
        order_by: &str,
        exclude_cron: bool,
        pinned_filter: PinnedSessionFilter,
        exclude_imported: bool,
    ) -> Result<(Vec<SessionMeta>, u32)> {
        // Sidebar list is a hot read during streaming — use the read pool so a
        // concurrent message-append write doesn't block it.
        let conn = self.read_conn()?;

        // Unread only counts final `assistant` rows — tool / text_block /
        // thinking_block / event rows are artifacts of the same turn and would
        // inflate the badge (one question with N tool calls would read as 2N+).
        let base_sql = session_meta_select();
        let count_base = "SELECT COUNT(*) FROM sessions s";
        let row_mapper = Self::row_to_session_meta;

        // Build dynamic WHERE / params.
        let mut where_clauses: Vec<String> = Vec::new();
        let mut params_vec: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

        if let Some(aid) = agent_id {
            let idx = params_vec.len() + 1;
            where_clauses.push(format!("s.agent_id = ?{}", idx));
            params_vec.push(Box::new(aid.to_string()));
        }

        match project_filter {
            ProjectFilter::All => {}
            ProjectFilter::Unassigned => {
                where_clauses.push("s.project_id IS NULL".to_string());
            }
            ProjectFilter::InProject(pid) => {
                let idx = params_vec.len() + 1;
                where_clauses.push(format!("s.project_id = ?{}", idx));
                params_vec.push(Box::new(pid.to_string()));
            }
        }

        match parent_filter {
            ParentSessionFilter::All => {}
            ParentSessionFilter::Root => {
                where_clauses.push("s.parent_session_id IS NULL".to_string());
            }
            ParentSessionFilter::Child => {
                where_clauses.push("s.parent_session_id IS NOT NULL".to_string());
            }
        }

        match pinned_filter {
            PinnedSessionFilter::All => {}
            PinnedSessionFilter::Pinned => {
                where_clauses.push("s.pinned_at IS NOT NULL".to_string());
            }
            PinnedSessionFilter::Unpinned => {
                where_clauses.push("s.pinned_at IS NULL".to_string());
            }
        }

        // Knowledge-space sidebar conversations live in the KB panel, never the
        // main session list / picker — hide them unconditionally (no active
        // exception, unlike incognito below).
        where_clauses.push(
            "s.kind NOT IN ('side','knowledge','design','eval_fixture','personal_assistant','personal_assistant_im','personal_assistant_research')"
                .to_string(),
        );
        where_clauses.push("s.archived_at IS NULL".to_string());
        if exclude_imported {
            where_clauses.push(
                "NOT EXISTS (SELECT 1 FROM session_import_sources src WHERE src.session_id = s.id)"
                    .to_string(),
            );
        }

        // Cron run sessions live in the cron panel's "conversations" timeline,
        // never the main sidebar list — hide them when the sidebar asks.
        if exclude_cron {
            where_clauses.push("s.is_cron = 0".to_string());
        }

        // Hide incognito sessions from listings (the whole point of "no
        // trace"); the currently-open session is the lone exception so the
        // sidebar still shows it while the user is in it.
        match active_session_id {
            Some(sid) => {
                let idx = params_vec.len() + 1;
                where_clauses.push(format!("(s.incognito = 0 OR s.id = ?{})", idx));
                params_vec.push(Box::new(sid.to_string()));
            }
            None => {
                where_clauses.push("s.incognito = 0".to_string());
            }
        }

        let where_sql = if where_clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", where_clauses.join(" AND "))
        };

        let pagination_clause = match limit {
            Some(l) => format!(" LIMIT {} OFFSET {}", l, offset.unwrap_or(0)),
            None => String::new(),
        };

        let count_sql = format!("{}{}", count_base, where_sql);
        let sql = format!(
            "{}{} ORDER BY {}{}",
            base_sql, where_sql, order_by, pagination_clause
        );

        let param_refs: Vec<&dyn rusqlite::types::ToSql> =
            params_vec.iter().map(|p| p.as_ref()).collect();

        let total: u32 =
            conn.query_row(&count_sql, param_refs.as_slice(), |r| r.get::<_, u32>(0))?;

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(param_refs.as_slice(), row_mapper)?;
        let mut sessions = Vec::new();
        for row in rows {
            sessions.push(row?);
        }

        Ok((sessions, total))
    }

    /// Paginated archive-manager list. Unlike the main sidebar this includes
    /// every first-class conversation kind a user may have explicitly archived
    /// (regular, project, IM, sub-agent, cron, Knowledge, and Design). Side chats
    /// remain parent-scoped; incognito and eval fixtures retain invisibility.
    pub fn list_archived_sessions_paged(
        &self,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<(Vec<SessionMeta>, u32)> {
        let conn = self.read_conn()?;
        let where_sql = " WHERE s.archived_at IS NOT NULL AND s.incognito = 0
              AND s.kind NOT IN ('side', 'eval_fixture', 'personal_assistant','personal_assistant_im','personal_assistant_research')";
        let total: u32 = conn.query_row(
            &format!("SELECT COUNT(*) FROM sessions s{where_sql}"),
            [],
            |row| row.get(0),
        )?;
        let pagination = limit
            .map(|value| format!(" LIMIT {value} OFFSET {}", offset.unwrap_or(0)))
            .unwrap_or_default();
        let sql = format!(
            "{}{where_sql} ORDER BY s.archived_at DESC, s.updated_at DESC, s.id ASC{pagination}",
            session_meta_select()
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], Self::row_to_session_meta)?;
        let sessions = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((sessions, total))
    }

    /// Load all messages for a session.
    pub fn load_session_messages(&self, session_id: &str) -> Result<Vec<SessionMessage>> {
        let conn = self.read_conn()?;

        let mut stmt = conn.prepare(
            "SELECT id, session_id, role, content, timestamp,
                    attachments_meta, model, tokens_in, tokens_out, reasoning_effort,
                    tool_call_id, tool_name, tool_arguments, tool_result,
                    tool_duration_ms, is_error, thinking, ttft_ms, tokens_in_last,
                    tokens_cache_creation, tokens_cache_read, tool_metadata, stream_status, persistence_run_id
             FROM assistant_visible_messages AS messages
             WHERE session_id = ?1
             ORDER BY id ASC",
        )?;

        let rows = stmt.query_map(params![session_id], |row| Self::row_to_session_message(row))?;

        let mut messages = Vec::new();
        for row in rows {
            messages.push(row?);
        }
        Ok(messages)
    }

    /// Load a single persisted message by database id.
    pub fn get_message(&self, message_id: i64) -> Result<Option<SessionMessage>> {
        let conn = self.read_conn()?;
        conn.query_row(
            "SELECT id, session_id, role, content, timestamp,
                    attachments_meta, model, tokens_in, tokens_out, reasoning_effort,
                    tool_call_id, tool_name, tool_arguments, tool_result,
                    tool_duration_ms, is_error, thinking, ttft_ms, tokens_in_last,
                    tokens_cache_creation, tokens_cache_read, tool_metadata, stream_status, persistence_run_id
             FROM assistant_visible_messages AS messages
             WHERE id = ?1",
            params![message_id],
            Self::row_to_session_message,
        )
        .optional()
        .map_err(Into::into)
    }

    /// Load the latest N messages for a session (for initial page load).
    ///
    /// Returns `(messages_in_asc_order, total_count, has_more)`.
    ///
    /// The returned window is always aligned so that its first row is a
    /// `user` role message (or the session's first row). This keeps a single
    /// assistant turn — which may span dozens of tool / text_block / thinking
    /// rows under long tool loops — from being split mid-way by page
    /// boundaries. `has_more` tells the caller whether there are older rows
    /// before the returned window.
    pub fn load_session_messages_latest(
        &self,
        session_id: &str,
        limit: u32,
    ) -> Result<(Vec<SessionMessage>, u32, bool)> {
        let conn = self.read_conn()?;

        let total: u32 = conn.query_row(
            "SELECT COUNT(*) FROM assistant_visible_messages AS messages WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        )?;

        let mut stmt = conn.prepare(
            "SELECT id, session_id, role, content, timestamp,
                    attachments_meta, model, tokens_in, tokens_out, reasoning_effort,
                    tool_call_id, tool_name, tool_arguments, tool_result,
                    tool_duration_ms, is_error, thinking, ttft_ms, tokens_in_last,
                    tokens_cache_creation, tokens_cache_read, tool_metadata, stream_status, persistence_run_id
             FROM assistant_visible_messages AS messages
             WHERE session_id = ?1
             ORDER BY id DESC
             LIMIT ?2",
        )?;

        let rows = stmt.query_map(params![session_id, limit], |row| {
            Self::row_to_session_message(row)
        })?;

        let mut messages = Vec::new();
        for row in rows {
            messages.push(row?);
        }
        // Reverse to get ASC order
        messages.reverse();

        Self::align_window_to_user_boundary(&conn, session_id, &mut messages)?;

        let has_more = match messages.first() {
            Some(first) => Self::has_messages_before(&conn, session_id, first.id),
            None => false,
        };

        Ok((messages, total, has_more))
    }

    /// Fix a message-row watermark for a point-in-time replay.
    ///
    /// Callers must feed the returned id into
    /// [`Self::load_session_messages_latest_through`]. Keeping the upper bound
    /// explicit prevents a slow provider-lane wait from pulling a newer turn
    /// into an attach snapshot.
    pub fn latest_session_message_id(&self, session_id: &str) -> Result<Option<i64>> {
        let conn = self.read_conn()?;
        conn.query_row(
            "SELECT MAX(id) FROM assistant_visible_messages AS messages WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        )
        .map_err(Into::into)
    }

    /// Load the latest aligned message window at or before a fixed row-id
    /// watermark. Rows committed after `through_id` are never observed.
    pub fn load_session_messages_latest_through(
        &self,
        session_id: &str,
        through_id: i64,
        limit: u32,
    ) -> Result<Vec<SessionMessage>> {
        let conn = self.read_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, session_id, role, content, timestamp,
                    attachments_meta, model, tokens_in, tokens_out, reasoning_effort,
                    tool_call_id, tool_name, tool_arguments, tool_result,
                    tool_duration_ms, is_error, thinking, ttft_ms, tokens_in_last,
                    tokens_cache_creation, tokens_cache_read, tool_metadata, stream_status, persistence_run_id
             FROM assistant_visible_messages AS messages
             WHERE session_id = ?1 AND id <= ?2
             ORDER BY id DESC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![session_id, through_id, limit], |row| {
            Self::row_to_session_message(row)
        })?;
        let mut messages = Vec::new();
        for row in rows {
            messages.push(row?);
        }
        messages.reverse();
        Self::align_window_to_user_boundary(&conn, session_id, &mut messages)?;
        // `align_window_to_user_boundary` only prepends older rows, so the
        // explicit upper watermark remains intact.
        Ok(messages)
    }

    /// Load messages before a given message id (for "load more" / scroll up).
    ///
    /// Returns `(messages_in_asc_order, has_more)`. The window is aligned so
    /// its first row is a `user` message (same guarantee as
    /// `load_session_messages_latest`), preventing a single assistant turn
    /// from being split across pages.
    pub fn load_session_messages_before(
        &self,
        session_id: &str,
        before_id: i64,
        limit: u32,
    ) -> Result<(Vec<SessionMessage>, bool)> {
        let conn = self.read_conn()?;

        let mut stmt = conn.prepare(
            "SELECT id, session_id, role, content, timestamp,
                    attachments_meta, model, tokens_in, tokens_out, reasoning_effort,
                    tool_call_id, tool_name, tool_arguments, tool_result,
                    tool_duration_ms, is_error, thinking, ttft_ms, tokens_in_last,
                    tokens_cache_creation, tokens_cache_read, tool_metadata, stream_status, persistence_run_id
             FROM assistant_visible_messages AS messages
             WHERE session_id = ?1 AND id < ?2
             ORDER BY id DESC
             LIMIT ?3",
        )?;

        let rows = stmt.query_map(params![session_id, before_id, limit], |row| {
            Self::row_to_session_message(row)
        })?;

        let mut messages = Vec::new();
        for row in rows {
            messages.push(row?);
        }
        messages.reverse();

        Self::align_window_to_user_boundary(&conn, session_id, &mut messages)?;

        let has_more = match messages.first() {
            Some(first) => Self::has_messages_before(&conn, session_id, first.id),
            None => false,
        };

        Ok((messages, has_more))
    }

    /// If the first row of an ASC-ordered window is not a `user` message,
    /// prepend the contiguous rows `[user_anchor_id, current_first_id)` so
    /// the window starts on a user boundary. When no prior user row exists
    /// (the window is pinned to the start of the session and the session
    /// happens to begin with non-user rows), extend to the session's first
    /// row. No-op when the window is empty or already aligned.
    ///
    /// Rationale: a single assistant turn may span dozens of tool / thinking
    /// / text_block rows under long tool loops. Row-count pagination would
    /// split those mid-turn, causing [`parseSessionMessages`] to misattribute
    /// "orphan" leading tools to the wrong assistant. Aligning on the DB
    /// side guarantees every returned window is a sequence of complete
    /// visual turns.
    fn align_window_to_user_boundary(
        conn: &Connection,
        session_id: &str,
        messages: &mut Vec<SessionMessage>,
    ) -> Result<()> {
        let oldest_id = match messages.first() {
            Some(first) if !matches!(first.role, MessageRole::User) => first.id,
            _ => return Ok(()),
        };

        let anchor_id: Option<i64> = conn
            .query_row(
                "SELECT id FROM assistant_visible_messages AS messages
                 WHERE session_id = ?1 AND id < ?2 AND role = 'user'
                 ORDER BY id DESC LIMIT 1",
                params![session_id, oldest_id],
                |row| row.get(0),
            )
            .ok();

        let fill_start: i64 = match anchor_id {
            Some(aid) => aid,
            None => {
                // No user row before oldest; fall back to the session's first
                // orphan row (session can begin with tool/thinking rows when
                // persistence is in flight).
                match conn.query_row::<Option<i64>, _, _>(
                    "SELECT MIN(id) FROM assistant_visible_messages AS messages WHERE session_id = ?1 AND id < ?2",
                    params![session_id, oldest_id],
                    |row| row.get(0),
                ) {
                    Ok(Some(mid)) => mid,
                    _ => return Ok(()),
                }
            }
        };

        if fill_start >= oldest_id {
            return Ok(());
        }

        let mut stmt = conn.prepare(
            "SELECT id, session_id, role, content, timestamp,
                    attachments_meta, model, tokens_in, tokens_out, reasoning_effort,
                    tool_call_id, tool_name, tool_arguments, tool_result,
                    tool_duration_ms, is_error, thinking, ttft_ms, tokens_in_last,
                    tokens_cache_creation, tokens_cache_read, tool_metadata, stream_status, persistence_run_id
             FROM assistant_visible_messages AS messages
             WHERE session_id = ?1 AND id >= ?2 AND id < ?3
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![session_id, fill_start, oldest_id], |row| {
            Self::row_to_session_message(row)
        })?;

        let mut ext = Vec::new();
        for row in rows {
            ext.push(row?);
        }

        let ext_count = ext.len();
        if ext_count > LARGE_TURN_EXTENSION_LOG_THRESHOLD {
            // Feeds PAGE_SIZE tuning / virtual-scrolling decisions: large
            // single-turn extensions mean the per-page row count is
            // materially exceeding the request.
            app_info!(
                "session",
                "db::align_user_boundary",
                "extended window by {} rows (session: {})",
                ext_count,
                session_id
            );
        }

        ext.extend(std::mem::take(messages));
        *messages = ext;
        Ok(())
    }

    /// Mirror of [`load_session_messages_before`] for forward pagination.
    /// Returns up to `limit` messages with `id > after_id` in ASC order, plus
    /// a `has_more` flag indicating whether further messages exist beyond the
    /// returned window. The trailing edge is extended to the next `user`
    /// boundary (`extend_window_to_turn_end`) so the caller never has to
    /// worry about a turn being split across pages — without that, the
    /// frontend's `parseSessionMessages` would emit a synthetic placeholder
    /// for trailing pending blocks, then a second one for the leading
    /// orphans of the next page, doubling-up an assistant bubble.
    pub fn load_session_messages_after(
        &self,
        session_id: &str,
        after_id: i64,
        limit: u32,
    ) -> Result<(Vec<SessionMessage>, bool)> {
        let conn = self.read_conn()?;

        let mut stmt = conn.prepare(
            "SELECT id, session_id, role, content, timestamp,
                    attachments_meta, model, tokens_in, tokens_out, reasoning_effort,
                    tool_call_id, tool_name, tool_arguments, tool_result,
                    tool_duration_ms, is_error, thinking, ttft_ms, tokens_in_last,
                    tokens_cache_creation, tokens_cache_read, tool_metadata, stream_status, persistence_run_id
             FROM assistant_visible_messages AS messages
             WHERE session_id = ?1 AND id > ?2
             ORDER BY id ASC
             LIMIT ?3",
        )?;

        let rows = stmt.query_map(params![session_id, after_id, limit], |row| {
            Self::row_to_session_message(row)
        })?;

        let mut messages = Vec::new();
        for row in rows {
            messages.push(row?);
        }

        if let Some(last) = messages.last() {
            let anchor = last.id;
            Self::extend_window_to_turn_end(&conn, session_id, anchor, &mut messages)?;
        }

        let has_more = match messages.last() {
            Some(last) => Self::has_messages_after(&conn, session_id, last.id),
            None => false,
        };

        Ok((messages, has_more))
    }

    /// Extend the trailing edge of an ASC window so it ends at a turn
    /// boundary — i.e. either at the row immediately before the next `user`
    /// row, or at the session's last row when no further `user` exists.
    /// Mirrors `align_window_to_user_boundary` (which fixes the leading
    /// edge): without this, an `_after` page that cuts mid-turn would force
    /// `parseSessionMessages` to emit a synthetic placeholder assistant for
    /// the trailing pending blocks, and the *next* `_after` page would
    /// emit a second one for the leading orphans — splitting one logical
    /// assistant turn across multiple visual bubbles. Use the supplied
    /// `anchor_id` (caller's last loaded id, or the around-window's target
    /// id when no `after` rows landed) so this works whether the caller's
    /// vec is empty or not.
    fn extend_window_to_turn_end(
        conn: &Connection,
        session_id: &str,
        anchor_id: i64,
        messages: &mut Vec<SessionMessage>,
    ) -> Result<()> {
        // First user-row strictly after the anchor — defines the exclusive
        // upper bound. None means we extend to the session's tail.
        let next_user_id: Option<i64> = conn
            .query_row(
                "SELECT id FROM assistant_visible_messages AS messages
                 WHERE session_id = ?1 AND id > ?2 AND role = 'user'
                 ORDER BY id ASC LIMIT 1",
                params![session_id, anchor_id],
                |row| row.get(0),
            )
            .ok();
        let stop_exclusive: i64 = match next_user_id {
            Some(uid) => uid,
            None => {
                // Treat the row after the session's max id as the cap.
                let max_id: i64 = conn.query_row(
                    "SELECT COALESCE(MAX(id), 0) FROM assistant_visible_messages AS messages WHERE session_id = ?1",
                    params![session_id],
                    |row| row.get(0),
                )?;
                if max_id <= anchor_id {
                    return Ok(());
                }
                max_id + 1
            }
        };
        if stop_exclusive <= anchor_id + 1 {
            return Ok(());
        }
        let mut stmt = conn.prepare(
            "SELECT id, session_id, role, content, timestamp,
                    attachments_meta, model, tokens_in, tokens_out, reasoning_effort,
                    tool_call_id, tool_name, tool_arguments, tool_result,
                    tool_duration_ms, is_error, thinking, ttft_ms, tokens_in_last,
                    tokens_cache_creation, tokens_cache_read, tool_metadata, stream_status, persistence_run_id
             FROM assistant_visible_messages AS messages
             WHERE session_id = ?1 AND id > ?2 AND id < ?3
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![session_id, anchor_id, stop_exclusive], |row| {
            Self::row_to_session_message(row)
        })?;
        for row in rows {
            messages.push(row?);
        }
        Ok(())
    }

    fn has_messages_before(conn: &Connection, session_id: &str, id: i64) -> bool {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM assistant_visible_messages AS messages WHERE session_id = ?1 AND id < ?2)",
            params![session_id, id],
            |row| row.get::<_, i64>(0),
        )
        .map(|v| v != 0)
        .unwrap_or(false)
    }

    fn has_messages_after(conn: &Connection, session_id: &str, id: i64) -> bool {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM assistant_visible_messages AS messages WHERE session_id = ?1 AND id > ?2)",
            params![session_id, id],
            |row| row.get::<_, i64>(0),
        )
        .map(|v| v != 0)
        .unwrap_or(false)
    }

    /// Parse a row produced by `session_meta_select()` (or that SELECT +
    /// `WHERE ...`) into a `SessionMeta`. Column indices are tied to the
    /// column order declared in the constant — keep them in sync.
    fn row_to_session_meta(row: &rusqlite::Row) -> rusqlite::Result<SessionMeta> {
        let cc_channel_id: Option<String> = row.get(17)?;
        let channel_info = cc_channel_id.map(|ch_id| ChannelSessionInfo {
            channel_id: ch_id,
            account_id: row.get::<_, String>(18).unwrap_or_default(),
            chat_id: row.get::<_, String>(19).unwrap_or_default(),
            chat_type: row.get::<_, String>(20).unwrap_or_default(),
            sender_name: row.get(21).ok().flatten(),
        });
        Ok(SessionMeta {
            id: row.get(0)?,
            title: row.get(1)?,
            title_source: row
                .get::<_, String>(23)
                .unwrap_or_else(|_| crate::session_title::TITLE_SOURCE_MANUAL.to_string()),
            agent_id: row.get(2)?,
            provider_id: row.get(3)?,
            provider_name: row.get(4)?,
            model_id: row.get(5)?,
            temperature: row.get(29).ok().flatten(),
            reasoning_effort: row.get(24).ok().flatten(),
            runtime_defaults_initialized: row.get::<_, i64>(30).unwrap_or(0) != 0,
            pinned_at: row.get(25).ok().flatten(),
            archived_at: row.get(36).ok().flatten(),
            origin: row
                .get::<_, Option<String>>(38)
                .ok()
                .flatten()
                .and_then(|raw| serde_json::from_str(&raw).ok()),
            created_at: row.get(6)?,
            updated_at: row.get(7)?,
            message_count: row.get(8)?,
            unread_count: row.get(9)?,
            // Appended near the end of SELECT (index 27) to keep the locked
            // 0..26 positions above stable.
            channel_unread_count: row.get(27)?,
            pending_interaction_count: 0,
            pending_countdown: None,
            has_error: row.get::<_, i64>(10).unwrap_or(0) != 0,
            is_cron: row.get::<_, i64>(11).unwrap_or(0) != 0,
            parent_session_id: row.get(12)?,
            forked_from_session_id: row.get(33).ok().flatten(),
            forked_from_message_id: row.get(34).ok().flatten(),
            forked_from_session_title: row.get(35).ok().flatten(),
            plan_mode: row
                .get::<_, String>(13)
                .map(|s| crate::plan::PlanModeState::from_str(&s))
                .unwrap_or_default(),
            // Appended after sandbox_mode to keep existing locked positions
            // stable.
            execution_mode: row
                .get::<_, String>(31)
                .map(|s| crate::execution_mode::ExecutionMode::parse_or_default(&s))
                .unwrap_or_default(),
            workflow_mode: row
                .get::<_, String>(32)
                .map(|s| crate::workflow_mode::WorkflowMode::parse_or_default(&s))
                .unwrap_or_default(),
            project_id: row.get(14)?,
            permission_mode: row
                .get::<_, String>(15)
                .map(|s| crate::permission::SessionMode::parse_or_default(&s))
                .unwrap_or_default(),
            sandbox_mode: row
                .get::<_, String>(28)
                .map(|s| crate::permission::SandboxMode::parse_or_default(&s))
                .unwrap_or_default(),
            incognito: row.get::<_, i64>(16).unwrap_or(0) != 0,
            channel_info,
            working_dir: row.get(22).ok().flatten(),
            kind: row
                .get::<_, String>(26)
                .map(|s| SessionKind::from_db_string(&s))
                .unwrap_or_default(),
            autonomy_paused: row.get::<_, i64>(37).unwrap_or(0) != 0,
        })
    }

    pub(crate) fn row_to_session_message(row: &rusqlite::Row) -> rusqlite::Result<SessionMessage> {
        let is_error_val: Option<i64> = row.get(15)?;
        Ok(SessionMessage {
            id: row.get(0)?,
            session_id: row.get(1)?,
            role: MessageRole::from_str(&row.get::<_, String>(2)?),
            content: row.get(3)?,
            timestamp: row.get(4)?,
            attachments_meta: row.get(5)?,
            model: row.get(6)?,
            tokens_in: row.get(7)?,
            tokens_out: row.get(8)?,
            reasoning_effort: row.get(9)?,
            tool_call_id: row.get(10)?,
            tool_name: row.get(11)?,
            tool_arguments: row.get(12)?,
            tool_result: row.get(13)?,
            tool_duration_ms: row.get(14)?,
            is_error: is_error_val.map(|v| v != 0),
            thinking: row.get(16)?,
            ttft_ms: row.get(17)?,
            tokens_in_last: row.get(18)?,
            tokens_cache_creation: row.get(19)?,
            tokens_cache_read: row.get(20)?,
            tool_metadata: row.get::<_, Option<String>>(21).ok().flatten(),
            stream_status: row.get::<_, Option<String>>(22).ok().flatten(),
            persistence_run_id: row.get::<_, Option<String>>(23).ok().flatten(),
        })
    }

    /// Append a message to a session and update the session's updated_at.
    pub fn append_message(&self, session_id: &str, msg: &NewMessage) -> Result<i64> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        if crate::personal_assistant::research::is_research_context(&conn, session_id)? {
            anyhow::bail!("Private research messages require sealed stream persistence");
        }
        let now = chrono::Utc::now().to_rfc3339();
        let timestamp = if msg.timestamp.is_empty() {
            &now
        } else {
            &msg.timestamp
        };

        let msg_id = insert_message_row(&conn, session_id, msg, timestamp)?;

        // Update session's updated_at
        conn.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            params![now, session_id],
        )?;
        let resolved_ts = timestamp.to_string();
        let unread_domain = if msg.role == MessageRole::Assistant {
            unread_domain_for_session(&conn, session_id).unwrap_or(None)
        } else {
            None
        };
        drop(conn);

        if let Some(domain) = unread_domain {
            emit_unread_changed(Some(session_id), Some(domain));
        }

        self.mirror_persisted_message_for_hooks(session_id, msg_id, msg, &resolved_ts);

        Ok(msg_id)
    }

    /// Best-effort live transcript mirror after a message transaction commits.
    /// Kept separate from the INSERT so compound persistence boundaries (for
    /// example HTTP UI message + turn admission) preserve hook behavior without
    /// duplicating the scope/incognito rules.
    pub(crate) fn mirror_persisted_message_for_hooks(
        &self,
        session_id: &str,
        msg_id: i64,
        msg: &NewMessage,
        resolved_ts: &str,
    ) {
        if self.assistant_research_context(session_id).unwrap_or(true) {
            return;
        }
        // Live transcript mirror for hook scripts (design §10): mirror when ANY
        // scope has handlers — the global user/managed registry OR the session
        // cwd's project/local hooks. Never mirror incognito sessions. Runs only
        // after the write connection is released because lookups re-lock it.
        let global_has = !crate::hooks::registry::global().is_empty();
        // Only consult config for the project-scope possibility when the cheap
        // global check didn't already decide it — keeps the no-hooks hot path
        // free of the cwd DB lookup below.
        let project_scope_possible = !global_has && {
            let cfg = crate::config::cached_config();
            !cfg.hook_workspace_trusts.is_empty() && !cfg.disable_all_hooks
        };
        if (global_has || project_scope_possible)
            && !crate::session::lookup_session_meta(Some(session_id))
                .map(|m| m.incognito)
                .unwrap_or(false)
        {
            let cwd_opt = crate::session::effective_session_working_dir(Some(session_id));
            // When only project scope might supply hooks, confirm THIS cwd
            // actually has them before mirroring — avoids writing transcripts
            // for cwds with no hooks just because project scope is globally on.
            let should_mirror = global_has
                || cwd_opt
                    .as_deref()
                    .map(std::path::Path::new)
                    .is_some_and(|c| !crate::hooks::scopes::resolve_for_cwd(Some(c)).is_empty());
            if should_mirror {
                let cwd = cwd_opt.unwrap_or_default();
                crate::hooks::transcript::TranscriptMirror::append_persisted(
                    session_id,
                    msg_id,
                    msg,
                    resolved_ts,
                    &cwd,
                );
            }
        }
    }

    /// Update an existing tool_call message with result, duration, and is_error.
    /// Matches by session_id + tool_call_id to find the original tool_call record.
    pub fn update_tool_result(
        &self,
        session_id: &str,
        call_id: &str,
        result: &str,
        duration_ms: Option<i64>,
        is_error: bool,
    ) -> Result<()> {
        self.update_tool_result_with_metadata(
            session_id,
            call_id,
            result,
            duration_ms,
            is_error,
            None,
        )
    }

    /// Same as [`Self::update_tool_result`] plus a JSON-string `tool_metadata`
    /// payload (file change diff snapshots, line deltas, etc.). When
    /// `metadata` is `None` the column is left untouched so a previously
    /// stored value (e.g. from a partial replay) survives.
    pub fn update_tool_result_with_metadata(
        &self,
        session_id: &str,
        call_id: &str,
        result: &str,
        duration_ms: Option<i64>,
        is_error: bool,
        metadata: Option<&str>,
    ) -> Result<()> {
        self.update_tool_result_with_side_outputs(
            session_id,
            call_id,
            result,
            duration_ms,
            is_error,
            metadata,
            None,
        )
    }

    /// Same as [`Self::update_tool_result_with_metadata`] plus optional
    /// `attachments_meta` side-output. This is used for file/media cards
    /// emitted by tools (`send_attachment`, `image_generate`) so the UI can
    /// restore them from history without feeding media JSON back into model
    /// context via `tool_result`.
    pub fn update_tool_result_with_side_outputs(
        &self,
        session_id: &str,
        call_id: &str,
        result: &str,
        duration_ms: Option<i64>,
        is_error: bool,
        metadata: Option<&str>,
        attachments_meta: Option<&str>,
    ) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        // Mark `stream_status='completed'` so the next startup sweep
        // doesn't demote this row to `'orphaned'` (see `NewMessage::tool`).
        match (metadata, attachments_meta) {
            (Some(md), Some(att_meta)) => {
                conn.execute(
                    "UPDATE messages SET tool_result = ?1, tool_duration_ms = ?2, is_error = ?3, tool_metadata = ?4, attachments_meta = ?5, stream_status = 'completed'
                     WHERE session_id = ?6 AND tool_call_id = ?7",
                    params![
                        result,
                        duration_ms,
                        if is_error { 1i64 } else { 0i64 },
                        md,
                        att_meta,
                        session_id,
                        call_id
                    ],
                )?;
            }
            (Some(md), None) => {
                conn.execute(
                    "UPDATE messages SET tool_result = ?1, tool_duration_ms = ?2, is_error = ?3, tool_metadata = ?4, stream_status = 'completed'
                     WHERE session_id = ?5 AND tool_call_id = ?6",
                    params![
                        result,
                        duration_ms,
                        if is_error { 1i64 } else { 0i64 },
                        md,
                        session_id,
                        call_id
                    ],
                )?;
            }
            (None, Some(att_meta)) => {
                conn.execute(
                    "UPDATE messages SET tool_result = ?1, tool_duration_ms = ?2, is_error = ?3, attachments_meta = ?4, stream_status = 'completed'
                     WHERE session_id = ?5 AND tool_call_id = ?6",
                    params![
                        result,
                        duration_ms,
                        if is_error { 1i64 } else { 0i64 },
                        att_meta,
                        session_id,
                        call_id
                    ],
                )?;
            }
            (None, None) => {
                conn.execute(
                    "UPDATE messages SET tool_result = ?1, tool_duration_ms = ?2, is_error = ?3, stream_status = 'completed'
                     WHERE session_id = ?4 AND tool_call_id = ?5",
                    params![
                        result,
                        duration_ms,
                        if is_error { 1i64 } else { 0i64 },
                        session_id,
                        call_id
                    ],
                )?;
            }
        }
        Ok(())
    }

    /// Update an in-flight streaming placeholder row's content and status.
    /// `duration_ms` overwrites `tool_duration_ms` when `Some` — used at
    /// thinking-block finalize so the persisted duration reflects the
    /// real time spent, not the ~0ms snapshot taken when the placeholder
    /// was first inserted.
    ///
    /// Called by [`crate::chat_engine::persister::StreamPersister`] in two
    /// modes: throttled mid-stream UPDATE (`status = "streaming"`, content
    /// reflects the current accumulated buffer) and finalize at flush
    /// boundary (`status = "completed"`, content is the final buffer).
    /// Touches `sessions.updated_at` so the sidebar bumps as text streams.
    pub fn update_message_stream_content(
        &self,
        message_id: i64,
        content: &str,
        status: &str,
        duration_ms: Option<i64>,
    ) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let now = chrono::Utc::now().to_rfc3339();
        let changed = match duration_ms {
            Some(d) => {
                conn.execute(
                    "UPDATE messages SET content = ?1, stream_status = ?2, tool_duration_ms = ?3 WHERE id = ?4",
                    params![content, status, d, message_id],
                )?
            }
            None => {
                conn.execute(
                    "UPDATE messages SET content = ?1, stream_status = ?2 WHERE id = ?3",
                    params![content, status, message_id],
                )?
            }
        };
        if changed != 1 {
            anyhow::bail!(
                "stream placeholder update affected {changed} rows for message {message_id}"
            );
        }
        conn.execute(
            "UPDATE sessions SET updated_at = ?1
             WHERE id = (SELECT session_id FROM assistant_visible_messages AS messages WHERE id = ?2)",
            params![now, message_id],
        )?;
        Ok(())
    }

    /// Delete a single message by id. Used at turn end to drop a trailing
    /// `text_block` placeholder once its content has been folded into the
    /// final `assistant` row's `content` — keeping both would double-render
    /// in the UI and double-index in FTS.
    pub fn delete_message_by_id(&self, message_id: i64) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        conn.execute("DELETE FROM messages WHERE id = ?1", params![message_id])?;
        Ok(())
    }

    /// Load the messages that belong to the *previous* turn — the segment
    /// strictly between the second-most-recent `user` row and the most
    /// recent one. Used by crash-recovery summary injection, which runs
    /// AFTER the new user message has already been appended to the table:
    /// the orphaned partial from the prior interrupted turn lives in the
    /// gap between the prior user message (at the bottom of OFFSET 1) and
    /// the just-appended one (at the top of MAX).
    ///
    /// First-turn special case (only one user row exists): the segment
    /// ends at user1's id and starts at 0, returning `[]` — there is no
    /// "previous turn" to surface yet, which is correct.
    ///
    /// No-user case (history-only session): returns everything, since
    /// neither bound applies.
    pub fn load_previous_turn_tail(&self, session_id: &str) -> Result<Vec<SessionMessage>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT id, session_id, role, content, timestamp,
                    attachments_meta, model, tokens_in, tokens_out, reasoning_effort,
                    tool_call_id, tool_name, tool_arguments, tool_result,
                    tool_duration_ms, is_error, thinking, ttft_ms, tokens_in_last,
                    tokens_cache_creation, tokens_cache_read, tool_metadata, stream_status, persistence_run_id
             FROM assistant_visible_messages AS messages
             WHERE session_id = ?1
               AND id > COALESCE(
                   (SELECT id FROM assistant_visible_messages AS messages
                    WHERE session_id = ?1 AND role = 'user'
                    ORDER BY id DESC
                    LIMIT 1 OFFSET 1),
                   0
               )
               AND id < COALESCE(
                   (SELECT MAX(id) FROM assistant_visible_messages AS messages WHERE session_id = ?1 AND role = 'user'),
                   9223372036854775807
               )
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |row| Self::row_to_session_message(row))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Rows belonging to the in-flight (not-yet-finalized) turn — i.e.
    /// everything after the **latest** user row in the session.
    ///
    /// Mirror of [`load_previous_turn_tail`] but pointing forward
    /// instead of backward. Used by the finalize path to reverse-rebuild
    /// the partial assistant round (text_block / thinking_block / tool
    /// rows that were still streaming or got orphaned) into
    /// provider-native `context_json` blocks.
    ///
    /// **Bounds.** Returns rows with `id > <latest user.id>`. Order is
    /// ASC by id so caller sees the original interleaving.
    ///
    /// **No-user case.** Returns `[]` — there is no current turn yet.
    pub fn load_current_turn_tail(&self, session_id: &str) -> Result<Vec<SessionMessage>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT id, session_id, role, content, timestamp,
                    attachments_meta, model, tokens_in, tokens_out, reasoning_effort,
                    tool_call_id, tool_name, tool_arguments, tool_result,
                    tool_duration_ms, is_error, thinking, ttft_ms, tokens_in_last,
                    tokens_cache_creation, tokens_cache_read, tool_metadata, stream_status, persistence_run_id
             FROM assistant_visible_messages AS messages
             WHERE session_id = ?1
               AND id > COALESCE(
                   (SELECT MAX(id) FROM assistant_visible_messages AS messages
                    WHERE session_id = ?1 AND role = 'user'),
                   0
               )
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |row| Self::row_to_session_message(row))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Most-recent user row for a session. `None` if the session has no
    /// user message yet (history-only session).
    pub fn last_user_message(&self, session_id: &str) -> Result<Option<SessionMessage>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT id, session_id, role, content, timestamp,
                    attachments_meta, model, tokens_in, tokens_out, reasoning_effort,
                    tool_call_id, tool_name, tool_arguments, tool_result,
                    tool_duration_ms, is_error, thinking, ttft_ms, tokens_in_last,
                    tokens_cache_creation, tokens_cache_read, tool_metadata, stream_status, persistence_run_id
             FROM assistant_visible_messages AS messages
             WHERE session_id = ?1 AND role = 'user'
             ORDER BY id DESC
             LIMIT 1",
        )?;
        let row = stmt
            .query_row(params![session_id], |row| Self::row_to_session_message(row))
            .optional()?;
        Ok(row)
    }

    /// Session ids that still have at least one `messages` row in the
    /// `orphaned` stream_status. Used by the startup sweep to finalize
    /// IM / legacy Cron / subagent sessions whose orphaned partials don't
    /// have a matching `chat_turns` row (those entry points run with
    /// `turn_id = None`).
    pub fn sessions_with_orphaned_rows(&self) -> Result<Vec<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT DISTINCT session_id FROM assistant_visible_messages AS messages
             WHERE stream_status = 'orphaned'
               AND id > COALESCE(
                   (SELECT MAX(u.id) FROM assistant_visible_messages u
                    WHERE u.session_id = messages.session_id AND u.role = 'user'),
                   0
               )",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Sweep leftover `streaming` rows from a previous (crashed) run into
    /// `orphaned`. Called once on app startup, before any session is loaded.
    /// Returns the number of rows promoted, for logging.
    pub fn mark_orphaned_streaming_rows(&self) -> Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let n = conn.execute(
            "UPDATE messages SET stream_status = 'orphaned'
             WHERE stream_status = 'streaming'",
            [],
        )?;
        Ok(n)
    }

    /// Mark the current turn's already-finalized orphaned stream rows as
    /// `recovered`.
    ///
    /// `orphaned` is the startup-sweep input signal. Once finalize has written
    /// the context marker + user-facing event row, keeping the same status makes
    /// the next launch process the same partial again. `recovered` preserves the
    /// UI meaning ("this block came from an interrupted run") without keeping it
    /// in the recovery queue.
    pub fn mark_current_turn_orphaned_rows_recovered(&self, session_id: &str) -> Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let n = conn.execute(
            "UPDATE messages
             SET stream_status = 'recovered'
             WHERE session_id = ?1
               AND stream_status = 'orphaned'
               AND id > COALESCE(
                   (SELECT MAX(id) FROM assistant_visible_messages AS messages
                    WHERE session_id = ?1 AND role = 'user'),
                   0
               )",
            params![session_id],
        )?;
        Ok(n)
    }

    /// True when an orphaned row in the current turn already has a later
    /// finalize event with the given body. Used by startup recovery to repair
    /// data written before `orphaned` rows were consumed after finalize.
    pub fn current_turn_orphaned_has_later_event(
        &self,
        session_id: &str,
        event_content: &str,
    ) -> Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let exists: i64 = conn.query_row(
            "SELECT EXISTS(
                 SELECT 1
                 FROM assistant_visible_messages o
                 WHERE o.session_id = ?1
                   AND o.stream_status = 'orphaned'
                   AND o.id > COALESCE(
                       (SELECT MAX(id) FROM assistant_visible_messages AS messages
                        WHERE session_id = ?1 AND role = 'user'),
                       0
                   )
                   AND EXISTS (
                       SELECT 1
                       FROM assistant_visible_messages e
                       WHERE e.session_id = o.session_id
                         AND e.role = 'event'
                         AND e.content = ?2
                         AND e.id > o.id
                   )
             )",
            params![session_id, event_content],
            |row| row.get(0),
        )?;
        Ok(exists != 0)
    }

    /// Check whether this session already has a `user` row whose
    /// `attachments_meta` references the given subagent `run_id` / async
    /// `job_id`. Used by `inject_and_run_parent` to stay idempotent when a
    /// cancelled injection is re-queued and retried — without this guard,
    /// every retry would append another copy of the push message.
    pub fn has_injection_user_msg(&self, session_id: &str, run_id: &str) -> Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        injection_user_msg_exists(&conn, session_id, run_id)
    }

    /// Return the persisted user-row anchor for one ParentInjection generation.
    ///
    /// Feature crates use this typed lookup to finalize a late IM mirror from
    /// the exact injected turn. Looking up the session's latest user row would
    /// race a following GUI/HTTP turn and could mirror the wrong answer.
    pub fn injection_user_message_id(&self, session_id: &str, run_id: &str) -> Result<Option<i64>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        injection_user_msg_id(&conn, session_id, run_id)
    }

    /// Atomically append an injected `user` row if its run marker is absent.
    ///
    /// The second dedup check closes concurrent retry races after the caller's
    /// optimistic [`Self::has_injection_user_msg`] lookup. INSERT, session touch,
    /// and commit share one transaction so a reported write failure cannot
    /// leave a partial user row that would suppress a later safe retry.
    pub(crate) fn append_injection_user_msg_if_missing(
        &self,
        session_id: &str,
        run_id: &str,
        msg: &NewMessage,
    ) -> Result<bool> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let tx = conn.transaction()?;
        if injection_user_msg_exists(&tx, session_id, run_id)? {
            tx.commit()?;
            return Ok(false);
        }

        let now = chrono::Utc::now().to_rfc3339();
        let timestamp = if msg.timestamp.is_empty() {
            now.as_str()
        } else {
            msg.timestamp.as_str()
        };
        let msg_id = insert_message_row(&tx, session_id, msg, timestamp)?;
        let touched = tx.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            params![now, session_id],
        )?;
        if touched != 1 {
            anyhow::bail!("parent injection session disappeared before message commit");
        }
        let resolved_ts = timestamp.to_string();
        tx.commit()?;
        drop(conn);

        self.mirror_persisted_message_for_hooks(session_id, msg_id, msg, &resolved_ts);
        Ok(true)
    }

    /// Update session title.
    pub fn update_session_title(&self, session_id: &str, title: &str) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        // Entering title edit mode and blurring without changing the text is
        // not a manual rename. Preserve the existing source so an immediate
        // first-message fallback remains eligible for LLM refinement.
        conn.execute(
            "UPDATE sessions
                SET title = ?1, title_source = ?2
              WHERE id = ?3 AND (title IS NULL OR title <> ?1)",
            params![title, crate::session_title::TITLE_SOURCE_MANUAL, session_id],
        )?;
        Ok(())
    }

    /// Pin or unpin a session in sidebar listings. This intentionally does
    /// not bump `updated_at` — pinning is an ordering preference, not chat
    /// activity.
    pub fn set_session_pinned(&self, session_id: &str, pinned: bool) -> Result<()> {
        let pinned_at = pinned.then(|| chrono::Utc::now().to_rfc3339());
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        conn.execute(
            "UPDATE sessions SET pinned_at = ?1 WHERE id = ?2",
            params![pinned_at, session_id],
        )?;
        Ok(())
    }

    /// Update session title and record its source.
    pub fn update_session_title_with_source(
        &self,
        session_id: &str,
        title: &str,
        title_source: &str,
    ) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        conn.execute(
            "UPDATE sessions SET title = ?1, title_source = ?2 WHERE id = ?3",
            params![title, title_source, session_id],
        )?;
        Ok(())
    }

    /// Update a session title only if its source still matches an expected
    /// value. Returns true when the row was updated.
    pub fn update_session_title_if_source(
        &self,
        session_id: &str,
        expected_source: &str,
        title: &str,
        title_source: &str,
    ) -> Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let changed = conn.execute(
            "UPDATE sessions
                SET title = ?1, title_source = ?2
              WHERE id = ?3 AND title_source = ?4",
            params![title, title_source, session_id, expected_source],
        )?;
        Ok(changed > 0)
    }

    /// Reclassify a title without changing its text, guarded by both the
    /// current source and current title. This is used to repair legacy
    /// auto-generated Goal fallbacks without racing a real user rename.
    pub(crate) fn update_session_title_source_if_title_and_source(
        &self,
        session_id: &str,
        expected_title: &str,
        expected_source: &str,
        title_source: &str,
    ) -> Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let changed = conn.execute(
            "UPDATE sessions
                SET title_source = ?1
              WHERE id = ?2 AND title = ?3 AND title_source = ?4",
            params![title_source, session_id, expected_title, expected_source],
        )?;
        Ok(changed > 0)
    }

    /// Mark a session as a cron-triggered session.
    pub fn mark_session_cron(&self, session_id: &str) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        conn.execute(
            "UPDATE sessions SET is_cron = 1 WHERE id = ?1",
            params![session_id],
        )?;
        Ok(())
    }

    /// Update session's provider/model info.
    pub fn update_session_model(
        &self,
        session_id: &str,
        provider_id: Option<&str>,
        provider_name: Option<&str>,
        model_id: Option<&str>,
    ) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let changed = conn.execute(
            "UPDATE sessions SET provider_id = ?1, provider_name = ?2, model_id = ?3, runtime_defaults_initialized = 1 WHERE id = ?4",
            params![provider_id, provider_name, model_id, session_id],
        )?;
        anyhow::ensure!(changed == 1, "Session no longer exists");
        Ok(())
    }

    /// Read only the persisted model pair. Sub-agent routing must not depend on
    /// the full SessionMeta projection (which joins optional feature tables).
    pub fn get_session_model_preference(
        &self,
        session_id: &str,
    ) -> Result<Option<(String, String)>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let model: Option<(Option<String>, Option<String>)> = conn
            .query_row(
                "SELECT provider_id, model_id FROM sessions WHERE id = ?1",
                params![session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(model.and_then(|(provider_id, model_id)| Some((provider_id?, model_id?))))
    }

    /// Return every persisted Session model preference, including hidden,
    /// cron, channel and sub-agent rows. Provider hard-delete repair must not
    /// leave any execution surface pointing at a removed model.
    pub fn list_session_model_preferences(&self) -> Result<Vec<(String, String, String, String)>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT id, agent_id, provider_id, model_id
             FROM sessions
             WHERE provider_id IS NOT NULL AND model_id IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Update the Session-fixed temperature. `None` is a real snapshot of the
    /// provider-native default, so the initialized marker is always set.
    pub fn update_session_temperature(
        &self,
        session_id: &str,
        temperature: Option<f64>,
    ) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        conn.execute(
            "UPDATE sessions SET temperature = ?1, runtime_defaults_initialized = 1 WHERE id = ?2",
            params![temperature, session_id],
        )?;
        Ok(())
    }

    /// Lazily snapshot missing defaults for a legacy Session. Existing model
    /// and Think preferences win; temperature is new and is always captured.
    pub fn initialize_session_runtime_defaults(
        &self,
        session_id: &str,
        provider_id: Option<&str>,
        provider_name: Option<&str>,
        model_id: Option<&str>,
        temperature: Option<f64>,
        reasoning_effort: &str,
    ) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        conn.execute(
            "UPDATE sessions
             SET provider_id = COALESCE(provider_id, ?1),
                 provider_name = COALESCE(provider_name, ?2),
                 model_id = COALESCE(model_id, ?3),
                 temperature = ?4,
                 reasoning_effort = COALESCE(reasoning_effort, ?5),
                 runtime_defaults_initialized = 1
             WHERE id = ?6 AND runtime_defaults_initialized = 0",
            params![
                provider_id,
                provider_name,
                model_id,
                temperature,
                reasoning_effort,
                session_id
            ],
        )?;
        Ok(())
    }

    /// Update the session-scoped Think / reasoning effort override.
    pub fn update_session_reasoning_effort(
        &self,
        session_id: &str,
        reasoning_effort: Option<&str>,
    ) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        conn.execute(
            "UPDATE sessions SET reasoning_effort = ?1, runtime_defaults_initialized = 1 WHERE id = ?2",
            params![reasoning_effort, session_id],
        )?;
        Ok(())
    }

    /// Update the plan mode state for a session.
    ///
    /// Also owns the exact completion timestamp lifecycle:
    /// - entering Completed stamps it;
    /// - entering Planning clears it for a new lifecycle;
    /// - entering Off preserves it so archiving does not erase completion.
    pub fn update_session_plan_mode(
        &self,
        session_id: &str,
        plan_mode: crate::plan::PlanModeState,
    ) -> Result<()> {
        let now = chrono::Utc::now().to_rfc3339();
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        conn.execute(
            "UPDATE sessions
             SET plan_mode = ?1,
                 updated_at = ?2,
                 plan_completed_at = CASE
                     WHEN ?1 = 'completed' AND plan_mode != 'completed' THEN ?2
                     WHEN ?1 = 'planning' THEN NULL
                     ELSE plan_completed_at
                 END
             WHERE id = ?3",
            params![plan_mode.as_str(), now, session_id],
        )?;
        Ok(())
    }

    /// Persist `executing_started_at` so the `maybe_complete_plan` scoping
    /// logic survives restore from DB / app restart. `None` clears the stamp
    /// (used when the plan exits Executing).
    pub fn update_session_plan_executing_started_at(
        &self,
        session_id: &str,
        started_at: Option<&str>,
    ) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        conn.execute(
            "UPDATE sessions SET plan_executing_started_at = ?1 WHERE id = ?2",
            params![started_at, session_id],
        )?;
        Ok(())
    }

    pub fn get_session_plan_executing_started_at(
        &self,
        session_id: &str,
    ) -> Result<Option<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt =
            conn.prepare("SELECT plan_executing_started_at FROM sessions WHERE id = ?1")?;
        let mut rows = stmt.query(params![session_id])?;
        match rows.next()? {
            Some(row) => Ok(row.get(0)?),
            None => Ok(None),
        }
    }

    /// Exact completion timestamp of the latest completed Plan lifecycle.
    /// Preserved while archived (Off), cleared when a new Planning lifecycle
    /// starts. Legacy rows remain NULL until they complete after migration.
    pub fn get_session_plan_completed_at(&self, session_id: &str) -> Result<Option<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare("SELECT plan_completed_at FROM sessions WHERE id = ?1")?;
        let mut rows = stmt.query(params![session_id])?;
        match rows.next()? {
            Some(row) => Ok(row.get(0)?),
            None => Ok(None),
        }
    }

    /// Persist the session permission mode (`default` / `smart` / `yolo`)
    /// so the chat title bar's mode switcher is restored on revisit.
    pub fn update_session_permission_mode(
        &self,
        session_id: &str,
        mode: crate::permission::SessionMode,
    ) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        conn.execute(
            "UPDATE sessions SET permission_mode = ?1 WHERE id = ?2",
            params![mode.as_str(), session_id],
        )?;
        Ok(())
    }

    /// Narrow read of just `sessions.permission_mode` — avoids the full
    /// `SESSION_META_SELECT` (24+ cols, 2 COUNT subqueries, channel JOIN)
    /// when callers only need the mode (e.g. `/permission` echo).
    pub fn get_session_permission_mode(
        &self,
        session_id: &str,
    ) -> Result<Option<crate::permission::SessionMode>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare("SELECT permission_mode FROM sessions WHERE id = ?1")?;
        let row = match stmt.query_row(params![session_id], |row| row.get::<_, String>(0)) {
            Ok(s) => Some(s),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) => return Err(anyhow::anyhow!("DB error: {}", e)),
        };
        Ok(row.map(|s| crate::permission::SessionMode::parse_or_default(&s)))
    }

    /// Persist the session sandbox mode (`off` / `standard` / `isolated` /
    /// `workspace` / `trusted`) so future tool calls use the selected execution
    /// posture.
    pub fn update_session_sandbox_mode(
        &self,
        session_id: &str,
        mode: crate::permission::SandboxMode,
    ) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        conn.execute(
            "UPDATE sessions SET sandbox_mode = ?1 WHERE id = ?2",
            params![mode.as_str(), session_id],
        )?;
        Ok(())
    }

    /// Narrow read of just `sessions.sandbox_mode`.
    pub fn get_session_sandbox_mode(
        &self,
        session_id: &str,
    ) -> Result<Option<crate::permission::SandboxMode>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare("SELECT sandbox_mode FROM sessions WHERE id = ?1")?;
        let row = match stmt.query_row(params![session_id], |row| row.get::<_, String>(0)) {
            Ok(s) => Some(s),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) => return Err(anyhow::anyhow!("DB error: {}", e)),
        };
        Ok(row.map(|s| crate::permission::SandboxMode::parse_or_default(&s)))
    }

    /// Persist the session execution mode policy (`off` / `guarded` / `deep` /
    /// `autonomous`) so `/mode` survives refreshes and all chat entry points
    /// inject the same behavior contract.
    pub fn update_session_execution_mode(
        &self,
        session_id: &str,
        mode: crate::execution_mode::ExecutionMode,
    ) -> Result<()> {
        let now = chrono::Utc::now().to_rfc3339();
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let affected = conn.execute(
            "UPDATE sessions SET execution_mode = ?1, updated_at = ?2 WHERE id = ?3",
            params![mode.as_str(), now, session_id],
        )?;
        if affected == 0 {
            return Err(anyhow::anyhow!("Session not found: {}", session_id));
        }
        Ok(())
    }

    /// Narrow read of just `sessions.execution_mode`.
    pub fn get_session_execution_mode(
        &self,
        session_id: &str,
    ) -> Result<Option<crate::execution_mode::ExecutionMode>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare("SELECT execution_mode FROM sessions WHERE id = ?1")?;
        let row = match stmt.query_row(params![session_id], |row| row.get::<_, String>(0)) {
            Ok(s) => Some(s),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) => return Err(anyhow::anyhow!("DB error: {}", e)),
        };
        Ok(row.map(|s| crate::execution_mode::ExecutionMode::parse_or_default(&s)))
    }

    /// Persist the session workflow autonomy mode (`off` / `on` /
    /// `ultracode`) so `/workflow on` survives refreshes and all chat entry
    /// points expose the same workflow tool/prompt contract.
    pub fn update_session_workflow_mode(
        &self,
        session_id: &str,
        mode: crate::workflow_mode::WorkflowMode,
    ) -> Result<()> {
        let now = chrono::Utc::now().to_rfc3339();
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let session_scope = conn
            .query_row(
                "SELECT incognito, kind FROM sessions WHERE id = ?1",
                params![session_id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((incognito, kind)) = session_scope else {
            return Err(anyhow::anyhow!("Session not found: {}", session_id));
        };
        if mode.enabled() && incognito != 0 {
            return Err(anyhow::anyhow!(
                "Cannot enable workflow mode on an incognito session"
            ));
        }
        if mode.enabled() && kind == SessionKind::Side.as_str() {
            anyhow::bail!(
                "Cannot enable workflow mode on a side chat without a workflow control surface"
            );
        }
        let affected = conn.execute(
            "UPDATE sessions SET workflow_mode = ?1, updated_at = ?2 WHERE id = ?3",
            params![mode.as_str(), now, session_id],
        )?;
        if affected == 0 {
            return Err(anyhow::anyhow!("Session not found: {}", session_id));
        }
        Ok(())
    }

    /// Narrow read of the effective mode. Side chats cannot host workflow
    /// controls, including legacy rows that persisted an enabled mode.
    pub fn get_session_workflow_mode(
        &self,
        session_id: &str,
    ) -> Result<Option<crate::workflow_mode::WorkflowMode>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT CASE WHEN kind = 'side' THEN 'off' ELSE workflow_mode END
             FROM sessions WHERE id = ?1",
        )?;
        let row = match stmt.query_row(params![session_id], |row| row.get::<_, String>(0)) {
            Ok(s) => Some(s),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) => return Err(anyhow::anyhow!("DB error: {}", e)),
        };
        Ok(row.map(|s| crate::workflow_mode::WorkflowMode::parse_or_default(&s)))
    }

    /// Persist the session-scoped incognito mode flag.
    ///
    /// Refuses to enable incognito on Project / IM Channel sessions: project
    /// sessions need durable history (memory + file injection across runs);
    /// IM channel sessions are driven by an external counterparty whose
    /// messages must not vanish on close.
    pub fn update_session_incognito(&self, session_id: &str, incognito: bool) -> Result<()> {
        let _artifact_privacy_guard = incognito
            .then(crate::session::privacy::lock_privacy_transition)
            .transpose()?;
        if incognito {
            let meta = self
                .get_session(session_id)?
                .ok_or_else(|| anyhow::anyhow!("Session not found: {}", session_id))?;
            if meta.project_id.is_some() {
                return Err(anyhow::anyhow!(
                    "Cannot enable incognito on a Project session"
                ));
            }
            if meta.channel_info.is_some() {
                return Err(anyhow::anyhow!(
                    "Cannot enable incognito on an IM Channel session"
                ));
            }
            if meta.workflow_mode.enabled() {
                return Err(anyhow::anyhow!(
                    "Cannot enable incognito while Workflow Mode is enabled"
                ));
            }
            let conn = self
                .conn
                .lock()
                .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
            let open_goal: Option<String> = conn
                .query_row(
                    "SELECT id FROM goals
                     WHERE session_id = ?1
                       AND (
                            state IN ('active','paused','evaluating','blocked')
                            OR (state = 'completed' AND closure_decision IS NULL)
                       )
                     LIMIT 1",
                    params![session_id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(goal_id) = open_goal {
                return Err(anyhow::anyhow!(
                    "Cannot enable incognito while session has an open Goal {}",
                    goal_id
                ));
            }
            let workflow_run: Option<String> = conn
                .query_row(
                    "SELECT id FROM workflow_runs WHERE session_id = ?1 LIMIT 1",
                    params![session_id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(run_id) = workflow_run {
                return Err(anyhow::anyhow!(
                    "Cannot enable incognito after workflow run {} was created",
                    run_id
                ));
            }
            drop(conn);
            // 特征 crate 钩子——**fail-closed**（incognito 红线）：未 wire 时
            // 无法验证 durable Artifact 存在性，拒绝开启而不是放行（漏接线
            // 的二进制静默放行 = 关闭即焚后 design.db 残留孤儿数据）。
            let Some(hooks) = crate::session::design_hooks::design_session_hooks() else {
                return Err(anyhow::anyhow!(
                    "design feature not wired (ha_design::wire() missing in this binary); \
                     refusing to enable incognito — durable-Artifact guard unavailable"
                ));
            };
            if (hooks.has_durable_artifacts)(session_id)? {
                return Err(anyhow::anyhow!(
                    "Cannot enable incognito while session has durable Artifacts"
                ));
            }
        }
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let affected = conn.execute(
            "UPDATE sessions SET incognito = ?1 WHERE id = ?2",
            params![incognito, session_id],
        )?;
        if affected == 0 {
            return Err(anyhow::anyhow!("Session not found: {}", session_id));
        }
        if incognito {
            crate::memory_extract::cancel_idle_extraction(session_id);
        }
        Ok(())
    }

    /// Persist the session-scoped working directory.
    ///
    /// When `working_dir` is `Some(path)`, the path is canonicalized and must
    /// resolve to an existing directory; the canonical form is stored so the
    /// model sees a stable absolute path. `None` clears the selection.
    ///
    /// Project / Incognito sessions may set a working directory — the two
    /// concepts are orthogonal (Project = curated knowledge container,
    /// working directory = where file ops default to).
    pub fn update_session_working_dir(
        &self,
        session_id: &str,
        working_dir: Option<String>,
    ) -> Result<Option<String>> {
        if self.is_codex_imported_session(session_id)? {
            anyhow::bail!("Imported Codex conversations are read-only");
        }
        let canonical = crate::util::canonicalize_working_dir(working_dir.as_deref())?;
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        // Read the prior value so the CwdChanged hook only fires on a real change.
        let old: Option<String> = conn
            .query_row(
                "SELECT working_dir FROM sessions WHERE id = ?1",
                params![session_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .ok()
            .flatten();
        conn.execute(
            "UPDATE sessions SET working_dir = ?1 WHERE id = ?2",
            params![canonical, session_id],
        )?;
        drop(conn);
        app_info!(
            "session",
            "update_session_working_dir",
            "session={} working_dir={}",
            session_id,
            canonical.as_deref().unwrap_or("<none>")
        );
        // CwdChanged hook (observation): only when the path actually changed.
        if old != canonical {
            crate::hooks::fire_cwd_changed(session_id, old.as_deref(), canonical.as_deref());
        }
        Ok(canonical)
    }

    /// Return `(user_count, assistant_count)` for a session without loading
    /// the message bodies. Used by `/status` and other quick stats paths
    /// where the full conversation isn't needed.
    pub fn count_user_assistant_messages(&self, session_id: &str) -> Result<(i64, i64)> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT role, COUNT(*) FROM assistant_visible_messages AS messages
             WHERE session_id = ?1 AND role IN ('user', 'assistant')
             GROUP BY role",
        )?;
        let rows = stmt.query_map(params![session_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut user = 0;
        let mut assistant = 0;
        for r in rows {
            let (role, n) = r?;
            match role.as_str() {
                "user" => user = n,
                "assistant" => assistant = n,
                _ => {}
            }
        }
        Ok((user, assistant))
    }

    /// Return cumulative assistant token usage and turn count for activity
    /// produced by this session. Side-chat history snapshots are context copied
    /// from the parent, not model calls owned by the side chat, so they must not
    /// contribute to `/usage`.
    pub fn get_session_token_usage(&self, session_id: &str) -> Result<(i64, i64, i64)> {
        let conn = self.read_conn()?;
        conn.query_row(
            "SELECT COALESCE(SUM(tokens_in), 0),
                    COALESCE(SUM(tokens_out), 0),
                    COUNT(*)
             FROM assistant_visible_messages AS messages
             WHERE session_id = ?1
               AND role = 'assistant'
               AND is_side_snapshot = 0",
            params![session_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(Into::into)
    }

    /// Token snapshot for the latest persisted assistant message.
    ///
    /// Used by `/status` to render Context usage + Cache info in lockstep with
    /// the GUI session-status popover (see `ChatTitleBar` `getContextUsageTokens`).
    /// Single SQL covers both panels — context-window usage prefers
    /// `tokens_in_last` (last-round input) and falls back to cumulative
    /// `tokens_in` for legacy rows; cache fields are last-round only and never
    /// summed across turns.
    pub fn get_session_last_assistant_token_row(
        &self,
        session_id: &str,
    ) -> Result<Option<LastAssistantTokens>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let row = conn
            .query_row(
                "SELECT tokens_in, tokens_in_last, tokens_cache_creation, tokens_cache_read, model
                 FROM assistant_visible_messages AS messages
                 WHERE session_id = ?1 AND role = 'assistant'
                 ORDER BY id DESC
                 LIMIT 1",
                params![session_id],
                |row| {
                    Ok(LastAssistantTokens {
                        tokens_in: row.get::<_, Option<i64>>(0)?,
                        tokens_in_last: row.get::<_, Option<i64>>(1)?,
                        tokens_cache_creation: row.get::<_, Option<i64>>(2)?,
                        tokens_cache_read: row.get::<_, Option<i64>>(3)?,
                        model: row.get::<_, Option<String>>(4)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Change the agent bound to a session. Only allowed when the session has
    /// no user/assistant messages yet — switching agent mid-conversation would
    /// leave the system prompt and message history out of sync. Front-end
    /// should disable the control once messages exist; this is the SQL-level
    /// defense.
    pub fn update_session_agent(&self, session_id: &str, agent_id: &str) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM assistant_visible_messages AS messages WHERE session_id = ?1 AND role IN ('user', 'assistant')",
            params![session_id],
            |row| row.get(0),
        )?;
        if count > 0 {
            return Err(anyhow::anyhow!(
                "cannot change agent for session {}: already has {} messages",
                session_id,
                count
            ));
        }
        let updated = conn.execute(
            "UPDATE sessions SET agent_id = ?1 WHERE id = ?2",
            params![agent_id, session_id],
        )?;
        if updated == 0 {
            return Err(anyhow::anyhow!("session {} not found", session_id));
        }
        app_info!(
            "session",
            "update_session_agent",
            "session={} agent_id={}",
            session_id,
            agent_id
        );
        Ok(())
    }

    /// Persist plan step statuses to DB for crash recovery.
    pub fn save_plan_steps(&self, session_id: &str, steps_json: &str) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        conn.execute(
            "UPDATE sessions SET plan_steps = ?1 WHERE id = ?2",
            params![steps_json, session_id],
        )?;
        Ok(())
    }

    /// Load persisted plan step statuses from DB.
    pub fn load_plan_steps(&self, session_id: &str) -> Result<Option<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare("SELECT plan_steps FROM sessions WHERE id = ?1")?;
        let result = stmt.query_row(params![session_id], |row| row.get::<_, Option<String>>(0))?;
        Ok(result)
    }

    /// Hard-delete the session if (and only if) it is currently flagged
    /// incognito. Returns `true` when a delete occurred. No-op when the
    /// session does not exist or is not incognito — both are safe outcomes
    /// for the "user navigated away from this session" caller.
    pub fn purge_session_if_incognito(&self, session_id: &str) -> Result<bool> {
        let (purged, snapshot, owned_side_chats, cleanup_ctx, side_cleanup_contexts) = {
            let mut conn = self
                .conn
                .lock()
                .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let snapshot = Self::get_session_on(&tx, session_id)?;
            let should_purge = snapshot.as_ref().is_some_and(|meta| meta.incognito);
            let owned_side_chats = if should_purge
                && snapshot
                    .as_ref()
                    .is_some_and(|meta| meta.kind != SessionKind::Side)
            {
                Self::list_owned_side_chats_for_delete_on(&tx, session_id)?
            } else {
                Vec::new()
            };
            let cleanup_ctx = snapshot
                .as_ref()
                .filter(|_| should_purge)
                .map(|meta| Self::capture_session_cleanup_context_on(&tx, meta))
                .unwrap_or_default();
            let side_cleanup_contexts = owned_side_chats
                .iter()
                .map(|side| {
                    (
                        side.clone(),
                        Self::capture_session_cleanup_context_on(&tx, side),
                    )
                })
                .collect::<Vec<_>>();
            let removed = if should_purge {
                tx.execute(
                    "DELETE FROM sessions
                     WHERE id = ?1 OR (kind = ?2 AND forked_from_session_id = ?1)",
                    params![session_id, SessionKind::Side.as_str()],
                )?
            } else {
                0
            };
            tx.commit()?;
            (
                removed > 0,
                snapshot,
                owned_side_chats,
                cleanup_ctx,
                side_cleanup_contexts,
            )
        };
        if !purged {
            return Ok(false);
        }
        // Mirror the on-disk + orphan-table cleanup that `delete_session`
        // performs. The session row itself is already gone, so we only need
        // the side-effect cleanup (skipping the FTS-rebuild fallback path).
        for deleted_id in owned_side_chats
            .iter()
            .map(|side| side.id.as_str())
            .chain(std::iter::once(session_id))
        {
            if let Ok(plans_dir) = crate::paths::plans_dir() {
                let _ = std::fs::remove_file(plans_dir.join(format!("{}.md", deleted_id)));
            }
            if let Ok(att_dir) = crate::paths::attachments_dir(deleted_id) {
                let _ = std::fs::remove_dir_all(att_dir);
            }
            self.cleanup_session_orphan_tables(deleted_id);
            // Burn-on-close must not leave per-session edit trust in memory.
            crate::permission::session_edits::clear(deleted_id);
        }
        app_info!(
            "session",
            "purge_incognito",
            "purged incognito session {} with {} owned side chat(s)",
            session_id,
            owned_side_chats.len()
        );
        // Emit `session:purged` after lock release for cleanup_watcher fan-out.
        for (meta, context) in side_cleanup_contexts {
            crate::session::events::emit_session_deleted(
                &meta,
                crate::session::events::SessionDeleteReason::IncognitoPurge,
                &context,
            );
        }
        if let Some(meta) = snapshot {
            crate::session::events::emit_session_deleted(
                &meta,
                crate::session::events::SessionDeleteReason::IncognitoPurge,
                &cleanup_ctx,
            );
        }
        Ok(true)
    }

    /// Drain rows that reference `session_id` in tables without FK cascade
    /// (`session_skill_activation`, `session_tool_activation`, `learning_events`, subagent control
    /// tables, `acp_runs`). Bundled in a single transaction to amortize fsync.
    /// Best-effort: failures are logged via `app_warn!` so a corrupted side
    /// table never blocks the primary delete.
    fn cleanup_session_orphan_tables(&self, session_id: &str) {
        let Ok(conn) = self.conn.lock() else {
            return;
        };
        let run = || -> rusqlite::Result<()> {
            conn.execute_batch("BEGIN")?;
            for sql in [
                "DELETE FROM session_skill_activation WHERE session_id = ?1",
                "DELETE FROM session_tool_activation WHERE session_id = ?1",
                "DELETE FROM learning_events WHERE session_id = ?1",
                "DELETE FROM subagent_result_deliveries WHERE parent_session_id = ?1",
                "DELETE FROM subagent_dispatches
                   WHERE thread_id IN (
                         SELECT thread_id FROM subagent_threads
                          WHERE parent_session_id = ?1 OR thread_id = ?1
                   )",
                "DELETE FROM subagent_threads WHERE parent_session_id = ?1 OR thread_id = ?1",
                "DELETE FROM subagent_runs WHERE parent_session_id = ?1 OR child_session_id = ?1",
                "DELETE FROM acp_runs WHERE parent_session_id = ?1",
            ] {
                conn.execute(sql, params![session_id])?;
            }
            conn.execute_batch("COMMIT")?;
            Ok(())
        };
        if let Err(e) = run() {
            let _ = conn.execute_batch("ROLLBACK");
            app_warn!(
                "session",
                "db",
                "orphan-table cleanup failed for {}: {}",
                session_id,
                e
            );
        }
    }

    /// Drain every incognito session left behind from a previous run (crash,
    /// SIGKILL, power loss). Called once during app startup before the
    /// sidebar reads the session list. Returns the number of sessions
    /// purged.
    pub fn purge_orphan_incognito_sessions(&self) -> Result<usize> {
        // Defense in depth: even when this runs (Primary tier in
        // app_init), exclude sessions that were touched in the last
        // 60 seconds. A coexisting live process could have just
        // created or written to one — the runtime_lock guard is the
        // primary safeguard, this is the second.
        // updated_at is stored as RFC3339; ISO format compares
        // lexicographically the same as chronologically.
        let cutoff = (chrono::Utc::now() - chrono::Duration::seconds(60)).to_rfc3339();
        let ids: Vec<String> = {
            let conn = self
                .conn
                .lock()
                .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
            let mut stmt =
                conn.prepare("SELECT id FROM sessions WHERE incognito = 1 AND updated_at < ?1")?;
            let rows = stmt.query_map(rusqlite::params![cutoff], |r| r.get::<_, String>(0))?;
            rows.filter_map(|r| r.ok()).collect()
        };
        for id in &ids {
            if let Err(e) = self.delete_session_with_reason(
                id,
                crate::session::events::SessionDeleteReason::OrphanSweep,
            ) {
                app_warn!(
                    "session",
                    "purge_orphan_incognito",
                    "failed to delete orphan incognito session {}: {}",
                    id,
                    e
                );
            }
        }
        if !ids.is_empty() {
            app_info!(
                "session",
                "purge_orphan_incognito",
                "swept {} orphan incognito session(s) at startup",
                ids.len()
            );
        }
        Ok(ids.len())
    }

    /// Delete a session and all its messages (CASCADE) and attachments.
    ///
    /// Thin wrapper over [`Self::delete_session_with_reason`] tagging the
    /// emitted lifecycle event as a user delete.
    pub fn delete_session(&self, session_id: &str) -> Result<()> {
        self.delete_session_with_reason(
            session_id,
            crate::session::events::SessionDeleteReason::UserDelete,
        )
    }

    /// Archive or restore a persisted conversation without deleting any of its
    /// messages or related records. Archiving clears the pin and advances the
    /// read watermark so a hidden conversation cannot keep global unread badges
    /// alive. Incognito conversations are deliberately excluded: their close
    /// contract is deletion, not durable retention.
    pub fn set_session_archived(&self, session_id: &str, archived: bool) -> Result<()> {
        let archived_at = archived.then(|| chrono::Utc::now().to_rfc3339());
        let changed = {
            let conn = self
                .conn
                .lock()
                .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
            let incognito = conn
                .query_row(
                    "SELECT incognito FROM sessions WHERE id = ?1",
                    params![session_id],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?;
            let Some(incognito) = incognito else {
                anyhow::bail!("session not found: {session_id}");
            };
            if incognito != 0 {
                anyhow::bail!("incognito sessions cannot be archived");
            }
            if archived {
                conn.execute(
                    "UPDATE sessions
                        SET archived_at = ?2,
                            pinned_at = NULL,
                            last_read_message_id = (
                                SELECT COALESCE(MAX(id), 0) FROM assistant_visible_messages AS messages
                                 WHERE session_id = ?1
                            )
                      WHERE id = ?1 AND archived_at IS NULL",
                    params![session_id, archived_at],
                )?
            } else {
                conn.execute(
                    "UPDATE sessions SET archived_at = NULL
                      WHERE id = ?1 AND archived_at IS NOT NULL",
                    params![session_id],
                )?
            }
        };
        if changed > 0 {
            emit_unread_changed(Some(session_id), None);
            crate::pet::emit_activity_changed();
            if let Some(bus) = crate::get_event_bus() {
                bus.emit(
                    "session:archive_changed",
                    serde_json::json!({
                        "sessionId": session_id,
                        "archived": archived,
                        "archivedAt": archived_at,
                    }),
                );
            }
            app_info!(
                "session",
                "db::set_session_archived",
                "session {} archived={}",
                session_id,
                archived
            );
        }
        Ok(())
    }

    /// Delete a session and all its messages (CASCADE) and attachments, tagging
    /// the emitted `session:deleted` event with `reason`.
    ///
    /// Captures a pre-delete `SessionMeta` snapshot (the row is gone by emit
    /// time, but the event payload needs `agent_id` / `incognito`). After the
    /// row + side effects are removed and the conn lock is released, emits the
    /// lifecycle event so `cleanup_watcher` can fan out coordinated cleanup of
    /// in-memory subsystems. No event is emitted when the session did not exist.
    pub fn delete_session_with_reason(
        &self,
        session_id: &str,
        reason: crate::session::events::SessionDeleteReason,
    ) -> Result<()> {
        let (deleted, snapshot, owned_side_chats, cleanup_ctx, side_cleanup_contexts) = {
            let mut conn = self
                .conn
                .lock()
                .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
            // The scheduled queue, Cron ChatTurn commit, and Worktree custody
            // all live in this database. Reserving the writer before checking
            // them makes permanent deletion linearizable across processes: a
            // competing stage/commit either lands first and blocks deletion,
            // or observes the deleted Session through its FK and fails closed.
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            // Snapshot the owner, every owned side conversation, and their
            // cleanup coordinates only after reserving the writer. This keeps
            // the emitted lifecycle set identical to the rows deleted below:
            // a concurrent side-chat create either commits before this point
            // and is included, or cannot commit against the reserved writer
            // snapshot after the owner is deleted.
            let snapshot = Self::get_session_on(&tx, session_id)?;
            let owned_side_chats = if snapshot
                .as_ref()
                .is_some_and(|meta| meta.kind != SessionKind::Side)
            {
                Self::list_owned_side_chats_for_delete_on(&tx, session_id)?
            } else {
                Vec::new()
            };
            let cleanup_ctx = snapshot
                .as_ref()
                .map(|meta| Self::capture_session_cleanup_context_on(&tx, meta))
                .unwrap_or_default();
            let side_cleanup_contexts = owned_side_chats
                .iter()
                .map(|side| {
                    (
                        side.clone(),
                        Self::capture_session_cleanup_context_on(&tx, side),
                    )
                })
                .collect::<Vec<_>>();

            let removed = if snapshot.is_some() {
                crate::worktree::ensure_session_has_no_scheduled_worktree_custody_on(
                    &tx, session_id,
                )?;
                for side in &owned_side_chats {
                    crate::worktree::ensure_session_has_no_scheduled_worktree_custody_on(
                        &tx, &side.id,
                    )?;
                }
                let scheduled_custody: bool = tx.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM queued_turn_user_messages
                         WHERE (session_id=?1 OR session_id IN (
                             SELECT id FROM sessions
                              WHERE kind=?2 AND forked_from_session_id=?1
                         )) AND source='scheduled'
                     ) OR EXISTS(
                        SELECT 1 FROM chat_turns
                         WHERE (session_id=?1 OR session_id IN (
                             SELECT id FROM sessions
                              WHERE kind=?2 AND forked_from_session_id=?1
                         )) AND source='cron'
                           AND status IN ('running','cancelling')
                     )",
                    params![session_id, SessionKind::Side.as_str()],
                    |row| row.get(0),
                )?;
                if scheduled_custody {
                    anyhow::bail!("scheduled_session_turn_active");
                }
                // Try direct delete (CASCADE handles messages + fires FTS trigger).
                let delete_sql = "DELETE FROM sessions
                     WHERE id = ?1 OR (kind = ?2 AND forked_from_session_id = ?1)";
                match tx.execute(delete_sql, params![session_id, SessionKind::Side.as_str()]) {
                    Ok(removed) => removed,
                    Err(e) => {
                        // FTS index corrupted — rebuild and retry.
                        app_warn!(
                            "session",
                            "db",
                            "delete_session failed ({}), rebuilding FTS and retrying",
                            e
                        );
                        let _ = tx.execute_batch(
                            "INSERT INTO messages_fts(messages_fts) VALUES('rebuild');
                             INSERT INTO messages_trigram_fts(messages_trigram_fts) VALUES('rebuild');",
                        );
                        tx.execute(delete_sql, params![session_id, SessionKind::Side.as_str()])?
                    }
                }
            } else {
                0
            };
            tx.commit()?;
            (
                removed > 0,
                snapshot,
                owned_side_chats,
                cleanup_ctx,
                side_cleanup_contexts,
            )
        };

        if deleted {
            for deleted_id in owned_side_chats
                .iter()
                .map(|side| side.id.as_str())
                .chain(std::iter::once(session_id))
            {
                if let Ok(plans_dir) = crate::paths::plans_dir() {
                    let _ = std::fs::remove_file(plans_dir.join(format!("{}.md", deleted_id)));
                }
                if let Ok(att_dir) = crate::paths::attachments_dir(deleted_id) {
                    let _ = std::fs::remove_dir_all(att_dir);
                }
                self.cleanup_session_orphan_tables(deleted_id);
                // Drop the Smart-mode "already edited" trust set for this session so it
                // can't outlive the session (and doesn't accumulate in long-running
                // server processes).
                crate::permission::session_edits::clear(deleted_id);
            }
        }

        // Emit after the conn lock is released — subscribers (cleanup_watcher
        // fan-out) may re-lock the DB.
        if deleted {
            for (meta, context) in side_cleanup_contexts {
                crate::session::events::emit_session_deleted(&meta, reason, &context);
            }
            if let Some(meta) = snapshot {
                crate::session::events::emit_session_deleted(&meta, reason, &cleanup_ctx);
            }
        }

        Ok(())
    }

    /// Writer-snapshot form used by permanent deletion. Unlike the general
    /// read path, every value comes from the same transaction that owns the
    /// delete decision.
    fn capture_session_cleanup_context_on(
        conn: &Connection,
        meta: &SessionMeta,
    ) -> crate::session::events::SessionCleanupContext {
        crate::session::events::SessionCleanupContext {
            descendant_session_ids: Self::collect_descendant_session_ids_on(conn, &meta.id),
            im_chat: meta
                .channel_info
                .as_ref()
                .map(|channel| (channel.account_id.clone(), channel.chat_id.clone())),
        }
    }

    /// Persist or update the set of conditional skills activated for a session.
    /// Returns the actually-new activations (after diffing against DB).
    pub fn insert_skill_activations(
        &self,
        session_id: &str,
        skill_names: &[String],
    ) -> Result<Vec<String>> {
        if skill_names.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let now = chrono::Utc::now().to_rfc3339();
        let mut added = Vec::new();
        for name in skill_names {
            let changed = conn.execute(
                "INSERT OR IGNORE INTO session_skill_activation (session_id, skill_name, activated_at)
                 VALUES (?1, ?2, ?3)",
                params![session_id, name, now],
            )?;
            if changed > 0 {
                added.push(name.clone());
            }
        }
        Ok(added)
    }

    /// Load the set of activated conditional skills for a session.
    pub fn load_skill_activations(&self, session_id: &str) -> Result<Vec<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt =
            conn.prepare("SELECT skill_name FROM session_skill_activation WHERE session_id = ?1")?;
        let rows = stmt.query_map(params![session_id], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Persist deferred tools activated through `tool_search`. This is not an
    /// authorization grant: every request and execution re-applies the live
    /// dispatcher/permission filters before exposing or calling the tool.
    pub fn insert_tool_activations(
        &self,
        session_id: &str,
        tool_names: &[String],
    ) -> Result<Vec<String>> {
        if tool_names.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let now = chrono::Utc::now().to_rfc3339();
        let mut added = Vec::new();
        for name in tool_names {
            let changed = conn.execute(
                "INSERT OR IGNORE INTO session_tool_activation (session_id, tool_name, activated_at)
                 VALUES (?1, ?2, ?3)",
                params![session_id, name, now],
            )?;
            if changed > 0 {
                added.push(name.clone());
            }
        }
        Ok(added)
    }

    pub fn load_tool_activations(&self, session_id: &str) -> Result<Vec<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT tool_name FROM session_tool_activation
             WHERE session_id = ?1 ORDER BY activated_at, tool_name",
        )?;
        let rows = stmt.query_map(params![session_id], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn clear_tool_activations(&self, session_id: &str) -> Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        Ok(conn.execute(
            "DELETE FROM session_tool_activation WHERE session_id = ?1",
            params![session_id],
        )?)
    }

    pub fn get_memory_policy(&self, session_id: &str) -> Result<SessionMemoryPolicy> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let session_exists = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)",
            params![session_id],
            |row| row.get::<_, bool>(0),
        )?;
        if !session_exists {
            anyhow::bail!("session not found: {session_id}");
        }
        let row = conn
            .query_row(
                "SELECT use_memories, contribute_to_memories
                 FROM session_memory_policy WHERE session_id = ?1",
                params![session_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        Ok(row.map_or_else(
            SessionMemoryPolicy::default,
            |(use_memories, contribute)| SessionMemoryPolicy {
                use_memories: SessionMemoryPolicyValue::parse(&use_memories),
                contribute_to_memories: SessionMemoryPolicyValue::parse(&contribute),
            },
        ))
    }

    pub fn set_memory_policy(
        &self,
        session_id: &str,
        policy: SessionMemoryPolicy,
    ) -> Result<SessionMemoryPolicy> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let changed = conn.execute(
            "INSERT INTO session_memory_policy (
                session_id, use_memories, contribute_to_memories, updated_at
             ) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(session_id) DO UPDATE SET
                use_memories = excluded.use_memories,
                contribute_to_memories = excluded.contribute_to_memories,
                updated_at = excluded.updated_at",
            params![
                session_id,
                policy.use_memories.as_str(),
                policy.contribute_to_memories.as_str(),
                chrono::Utc::now().to_rfc3339(),
            ],
        )?;
        if changed == 0 {
            anyhow::bail!("session not found: {session_id}");
        }
        Ok(policy)
    }

    /// Compatibility convenience wrapper. It still performs a revision CAS;
    /// callers racing a newer turn receive an error instead of overwriting it.
    pub fn save_context(&self, session_id: &str, context_json: &str) -> Result<()> {
        let (_, revision) = self.load_context_with_revision(session_id)?;
        self.save_context_at_revision(session_id, revision, context_json, None)?;
        Ok(())
    }

    /// Revision-CAS variant used by every runtime context writer. Callers
    /// must reload the authoritative snapshot after a conflict; stale agent
    /// history is never allowed to overwrite a newer turn/compaction.
    pub fn save_context_at_revision(
        &self,
        session_id: &str,
        expected_revision: i64,
        context_json: &str,
        context_run_id: Option<&str>,
    ) -> Result<i64> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        crate::personal_assistant::research::check_context_write(
            &conn,
            session_id,
            context_run_id,
        )?;
        let changed = conn.execute(
            "UPDATE sessions
             SET context_json = ?1,
                 context_revision = context_revision + 1,
                 context_run_id = ?2,
                 updated_at = ?3
             WHERE id = ?4 AND context_revision = ?5",
            params![
                context_json,
                context_run_id,
                chrono::Utc::now().to_rfc3339(),
                session_id,
                expected_revision,
            ],
        )?;
        if changed != 1 {
            anyhow::bail!("context revision conflict for session {session_id}");
        }
        Ok(expected_revision.saturating_add(1))
    }

    /// Save context only if the DB value still matches the caller's snapshot.
    pub fn save_context_if_unchanged(
        &self,
        session_id: &str,
        expected_context_json: Option<&str>,
        context_json: &str,
    ) -> Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        crate::personal_assistant::research::check_context_write(&conn, session_id, None)?;
        let changed = if let Some(expected) = expected_context_json {
            conn.execute(
                "UPDATE sessions
                 SET context_json = ?1,
                     context_revision = context_revision + 1,
                     context_run_id = NULL
                 WHERE id = ?2 AND context_json = ?3",
                params![context_json, session_id, expected],
            )?
        } else {
            conn.execute(
                "UPDATE sessions
                 SET context_json = ?1,
                     context_revision = context_revision + 1,
                     context_run_id = NULL
                 WHERE id = ?2 AND context_json IS NULL",
                params![context_json, session_id],
            )?
        };

        Ok(changed > 0)
    }

    /// Pre-provenance side contexts cannot safely distinguish inherited items
    /// during compaction. Fail closed there; idle learning still uses own rows.
    pub fn context_supports_memory_flush(&self, session_id: &str) -> Result<bool> {
        if self.assistant_research_context(session_id)? {
            return Ok(false);
        }
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        conn.query_row(
            "SELECT kind <> 'side' OR side_snapshot_context_version = 1 FROM sessions WHERE id = ?1",
            params![session_id], |row| row.get(0),
        ).map_err(Into::into)
    }

    /// Side-chat learning uses its own transcript, never inherited provider
    /// history (including summaries that may mix parent and side content).
    /// `None` leaves ordinary sessions on their existing provider-history path.
    pub fn load_side_chat_memory_history(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Option<Vec<serde_json::Value>>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let kind: String = conn.query_row(
            "SELECT kind FROM sessions WHERE id = ?1",
            params![session_id],
            |row| row.get(0),
        )?;
        if kind != SessionKind::Side.as_str() {
            return Ok(None);
        }
        let mut stmt = conn.prepare(
            "SELECT role, content FROM assistant_visible_messages AS messages
              WHERE session_id = ?1 AND is_side_snapshot = 0
                AND role IN ('user', 'assistant') AND TRIM(content) <> ''
              ORDER BY id DESC LIMIT ?2",
        )?;
        let mut messages = stmt
            .query_map(params![session_id, limit.clamp(1, 64) as i64], |row| {
                Ok(serde_json::json!({
                    "role": row.get::<_, String>(0)?,
                    "content": row.get::<_, String>(1)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        messages.reverse();
        Ok(Some(messages))
    }

    /// Load the agent's conversation_history JSON for a session.
    /// Returns None if the session has no saved context.
    pub fn load_context(&self, session_id: &str) -> Result<Option<String>> {
        if self.assistant_research_context(session_id)? {
            return Ok(None);
        }
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare("SELECT context_json FROM sessions WHERE id = ?1")?;
        let result = stmt
            .query_row(params![session_id], |row| row.get::<_, Option<String>>(0))
            .ok()
            .flatten();
        Ok(result)
    }

    /// List the ids of every session assigned to `project_id` (any status /
    /// kind). Used by project deletion to cancel each session's in-flight async
    /// jobs *before* the sessions are unassigned — afterwards there's no
    /// `project_id` link to find them and they would run on orphaned. Epic E
    /// (DELETE-6).
    pub fn session_ids_in_project(&self, project_id: &str) -> Result<Vec<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare("SELECT id FROM sessions WHERE project_id = ?1")?;
        let rows = stmt.query_map(params![project_id], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Get a single session's metadata.
    pub fn get_session(&self, session_id: &str) -> Result<Option<SessionMeta>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        Self::get_session_on(&conn, session_id)
    }

    fn get_session_on(conn: &Connection, session_id: &str) -> Result<Option<SessionMeta>> {
        let sql = format!("{} WHERE s.id = ?1", session_meta_select());
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query_map(params![session_id], Self::row_to_session_meta)?;

        match rows.next() {
            Some(Ok(meta)) => Ok(Some(meta)),
            Some(Err(e)) => Err(anyhow::anyhow!("DB error: {}", e)),
            None => Ok(None),
        }
    }

    /// Count unread regular conversations across the whole database.
    ///
    /// This is the authoritative aggregate used by the conversation entry and
    /// the app/Dock badge. It counts sessions, never message rows, and excludes
    /// only the conversation the frontend confirms is actually being read.
    pub fn regular_unread_total(&self, active_session_id: Option<&str>) -> Result<i64> {
        let conn = self.read_conn()?;
        let active_session_id = active_session_id.unwrap_or("");
        let sql = format!(
            "SELECT COUNT(*) FROM sessions s
              WHERE s.id != ?1 AND {}",
            regular_unread_predicate_sql("s")
        );
        let total = conn.query_row(&sql, params![active_session_id], |row| row.get(0))?;
        Ok(total)
    }

    /// Return the first unread regular conversation in the sidebar's visual
    /// order, plus its position inside that session group. The cross-project
    /// pinned group renders first, followed by active projects, archived
    /// projects, and finally unassigned sessions.
    pub fn next_regular_unread_session(
        &self,
        active_session_id: Option<&str>,
    ) -> Result<Option<UnreadSessionTarget>> {
        let conn = self.read_conn()?;
        let active_session_id = active_session_id.unwrap_or("");
        let sql = format!(
            "WITH sidebar_sessions AS (
                 SELECT s.id, s.project_id, s.pinned_at, s.updated_at,
                        {} AS is_unread
                   FROM sessions s
                  WHERE s.is_cron = 0
                    AND s.archived_at IS NULL
                    AND s.kind NOT IN ('side', 'knowledge', 'eval_fixture', 'personal_assistant','personal_assistant_im','personal_assistant_research')
                    AND (
                        (s.project_id IS NULL
                         AND s.parent_session_id IS NULL
                         AND (s.incognito = 0 OR s.id = ?1))
                        OR
                        (s.project_id IS NOT NULL AND s.incognito = 0)
                    )
             ), ranked AS (
                 SELECT id, project_id, pinned_at, is_unread,
                        CASE WHEN pinned_at IS NOT NULL THEN
                            ROW_NUMBER() OVER (
                                PARTITION BY (pinned_at IS NOT NULL)
                                ORDER BY pinned_at DESC, updated_at DESC, id ASC
                            ) - 1
                        ELSE
                            ROW_NUMBER() OVER (
                                PARTITION BY project_id, (pinned_at IS NULL)
                                ORDER BY updated_at DESC, id ASC
                            ) - 1
                        END AS list_offset
                   FROM sidebar_sessions
             )
             SELECT r.id, r.project_id, r.pinned_at IS NOT NULL, r.list_offset
               FROM ranked r
               LEFT JOIN projects p ON p.id = r.project_id
              WHERE r.id != ?1 AND r.is_unread = 1
              ORDER BY CASE
                           WHEN r.pinned_at IS NOT NULL THEN 0
                           WHEN r.project_id IS NULL THEN 3
                           WHEN COALESCE(p.archived, 0) = 0 THEN 1
                           ELSE 2
                       END ASC,
                       CASE WHEN r.pinned_at IS NULL THEN p.sort_order END ASC,
                       CASE WHEN r.pinned_at IS NULL THEN p.updated_at END DESC,
                       r.list_offset ASC,
                       r.id ASC
              LIMIT 1",
            regular_unread_predicate_sql("s")
        );
        conn.query_row(&sql, params![active_session_id], |row| {
            Ok(UnreadSessionTarget {
                session_id: row.get(0)?,
                project_id: row.get(1)?,
                pinned: row.get(2)?,
                list_offset: row.get(3)?,
            })
        })
        .optional()
        .map_err(Into::into)
    }

    /// Mark all messages in a session as read by updating last_read_message_id
    /// to the current maximum message id.
    pub fn mark_session_read(&self, session_id: &str) -> Result<()> {
        self.mark_session_read_through(session_id, None)
    }

    /// Advance a session's read watermark through the last message the caller
    /// actually rendered. `None` preserves the explicit "mark all" behavior.
    /// The session-local MAX guard rejects unrelated/global message ids and the
    /// outer MAX prevents stale clients from moving the watermark backwards.
    pub fn mark_session_read_through(
        &self,
        session_id: &str,
        through_message_id: Option<i64>,
    ) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let unread_domain = unread_domain_for_session(&conn, session_id)?;
        conn.execute(
            "UPDATE sessions
                SET last_read_message_id = MAX(
                    COALESCE(last_read_message_id, 0),
                    (
                        SELECT COALESCE(MAX(id), 0)
                        FROM assistant_visible_messages AS messages
                        WHERE session_id = ?1
                          AND (?2 IS NULL OR id <= ?2)
                    )
                )
              WHERE id = ?1",
            params![session_id, through_message_id],
        )?;
        drop(conn);
        if let Some(domain) = unread_domain {
            emit_unread_changed(Some(session_id), Some(domain));
        }
        crate::pet::emit_activity_changed();
        Ok(())
    }

    /// Mark all messages in multiple sessions as read.
    pub fn mark_session_read_batch(&self, session_ids: &[String]) -> Result<()> {
        if session_ids.is_empty() {
            return Ok(());
        }
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "UPDATE sessions SET last_read_message_id = (SELECT COALESCE(MAX(id), 0) FROM assistant_visible_messages AS messages WHERE session_id = ?1) WHERE id = ?1"
        )?;
        for id in session_ids {
            stmt.execute(params![id])?;
        }
        drop(stmt);
        drop(conn);
        emit_unread_changed(None, None);
        crate::pet::emit_activity_changed();
        Ok(())
    }

    /// Mark every regular chat session in a project as read.
    pub fn mark_project_sessions_read(&self, project_id: &str) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let sql = format!(
            "UPDATE sessions AS s
                SET last_read_message_id = (
                    SELECT COALESCE(MAX(id), 0)
                    FROM assistant_visible_messages AS messages
                    WHERE messages.session_id = s.id
                )
              WHERE s.project_id = ?1 AND {}",
            regular_session_scope_sql("s")
        );
        conn.execute(&sql, params![project_id])?;
        drop(conn);
        emit_unread_changed(None, Some(UnreadDomain::Regular));
        crate::pet::emit_activity_changed();
        Ok(())
    }

    /// Mark all regular desktop conversations as read. Channel, cron,
    /// sub-agent, incognito, knowledge-space, and other dedicated kinds retain
    /// their independent read state.
    pub fn mark_all_sessions_read(&self) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let sql = format!(
            "UPDATE sessions AS s
                SET last_read_message_id = (
                    SELECT COALESCE(MAX(id), 0) FROM assistant_visible_messages AS messages
                     WHERE messages.session_id = s.id
                )
              WHERE {}",
            regular_session_scope_sql("s")
        );
        conn.execute(&sql, [])?;
        drop(conn);
        emit_unread_changed(None, Some(UnreadDomain::Regular));
        crate::pet::emit_activity_changed();
        Ok(())
    }

    // ── Cron timeline / unread (cron panel "conversations" view) ─────────────

    /// Batch-fetch `(title, unread_flag, archived)` for the given Scheduled
    /// session ids — used to hydrate `cron_run_timeline`.
    /// Returns a map `session_id -> (title, unread, archived)`; ids whose
    /// session row is missing (purged) are simply absent, and the caller falls
    /// back to the job name / 0. The unread flag projects the same
    /// `last_read_message_id` used by ordinary Chat; no second receipt exists.
    pub fn cron_session_read_state(
        &self,
        session_ids: &[String],
    ) -> Result<std::collections::HashMap<String, (Option<String>, i64, bool)>> {
        use std::collections::HashMap;
        if session_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        // ids come from our own run-log page, bounded by the page limit, so the
        // IN-list stays small.
        let placeholders: Vec<String> = (1..=session_ids.len()).map(|i| format!("?{i}")).collect();
        let sql = format!(
            "SELECT s.id,
                    s.title,
                    CASE WHEN {} THEN {} ELSE 0 END AS unread,
                    s.archived_at IS NOT NULL AS archived
             FROM sessions s
             WHERE s.id IN ({})",
            scheduled_session_scope_sql("s"),
            scheduled_unread_exists_sql("s"),
            placeholders.join(",")
        );
        let mut stmt = conn.prepare(&sql)?;
        let params: Vec<&dyn rusqlite::ToSql> = session_ids
            .iter()
            .map(|s| s as &dyn rusqlite::ToSql)
            .collect();
        let mut map = HashMap::new();
        let mut rows = stmt.query(params.as_slice())?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let title: Option<String> = row.get(1)?;
            let unread: i64 = row.get(2)?;
            let archived = row.get::<_, i64>(3)? != 0;
            map.insert(id, (title, unread, archived));
        }
        Ok(map)
    }

    /// Total unread Scheduled conversations. Each Session contributes at most
    /// one, whether it is a legacy `is_cron` row or an ordinary Cron-origin row.
    pub fn cron_unread_total(&self) -> Result<i64> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let sql = format!(
            "SELECT COUNT(*) FROM sessions s WHERE {} AND {}",
            scheduled_session_scope_sql("s"),
            scheduled_unread_exists_sql("s")
        );
        let total: i64 = conn.query_row(&sql, [], |row| row.get(0))?;
        Ok(total)
    }

    /// Advance the existing read watermark for every visible Scheduled
    /// conversation. This is a bulk projection over ordinary + legacy Sessions,
    /// not a separate Scheduled read domain. Returns the number updated.
    pub fn mark_all_cron_sessions_read(&self) -> Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let sql = format!(
            "UPDATE sessions AS s
                SET last_read_message_id = (
                    SELECT COALESCE(MAX(id), 0) FROM assistant_visible_messages AS messages
                     WHERE messages.session_id = s.id
                )
              WHERE {}",
            scheduled_session_scope_sql("s")
        );
        let n = conn.execute(&sql, [])?;
        drop(conn);
        // Both generations may be updated, so every projection over the shared
        // watermark must reconcile.
        emit_unread_changed(None, None);
        crate::pet::emit_activity_changed();
        Ok(n)
    }

    // ── History Search ──────────────────────────────────────────

    /// True when a rusqlite error signals an FTS shadow-table
    /// corruption ("database disk image is malformed" / `SQLITE_CORRUPT`) — the
    /// trigger to rebuild the FTS indexes.
    fn is_fts_corruption(e: &rusqlite::Error) -> bool {
        match e {
            rusqlite::Error::SqliteFailure(f, msg) => {
                f.code == rusqlite::ErrorCode::DatabaseCorrupt
                    || msg
                        .as_deref()
                        .is_some_and(|m| m.contains("malformed") || m.contains("corrupt"))
            }
            _ => false,
        }
    }

    /// Rebuild message FTS indexes via the writer connection. The open-time rebuild
    /// now runs only once (gated by the `user_version` sentinel), so this is the
    /// on-demand recovery path for corruption that develops afterward — invoked
    /// from the read path when a query hits `SQLITE_CORRUPT`. Cheaper than the
    /// old unconditional every-open rebuild: it fires only on real corruption,
    /// and uses the writer because the read pool is `READ_ONLY`.
    fn rebuild_fts(&self) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        conn.execute_batch(
            "INSERT INTO messages_fts(messages_fts) VALUES('rebuild');
             INSERT INTO messages_trigram_fts(messages_trigram_fts) VALUES('rebuild');",
        )?;
        Ok(())
    }

    /// Search message history using FTS5 full-text search.
    ///
    /// Returns matching messages with session context and a highlighted snippet
    /// (containing `<mark>...</mark>` tags around matched terms).
    ///
    /// `session_id` scopes the search to a single session (used by in-session
    /// "find in page" search). `None` means "all sessions".
    ///
    /// `types` filters by session type (regular / cron / subagent / channel);
    /// `None` means "all types".
    pub fn search_messages(
        &self,
        query: &str,
        agent_id: Option<&str>,
        session_id: Option<&str>,
        types: Option<&[SessionTypeFilter]>,
        limit: usize,
    ) -> Result<Vec<SessionSearchResult>> {
        self.search_messages_inner(query, agent_id, session_id, types, limit, true, false, None)
    }

    /// Search persisted chat message content only.
    ///
    /// This shares the same FTS/trigram implementation as `search_messages`,
    /// but intentionally omits title matches for consumers that anchor every
    /// hit to a real message row (for example `sessions_search` context windows).
    pub fn search_message_content(
        &self,
        query: &str,
        agent_id: Option<&str>,
        session_id: Option<&str>,
        types: Option<&[SessionTypeFilter]>,
        limit: usize,
    ) -> Result<Vec<SessionSearchResult>> {
        self.search_messages_inner(
            query, agent_id, session_id, types, limit, false, false, None,
        )
    }

    /// Model-facing history search excludes imported and private assistant
    /// transcripts while owner UI search remains able to find them.
    pub fn search_message_content_for_model(
        &self,
        query: &str,
        agent_id: Option<&str>,
        session_id: Option<&str>,
        types: Option<&[SessionTypeFilter]>,
        limit: usize,
    ) -> Result<Vec<SessionSearchResult>> {
        self.search_messages_inner(query, agent_id, session_id, types, limit, false, true, None)
    }

    pub(crate) fn search_message_content_from_model_source(
        &self,
        query: &str,
        session_id: Option<&str>,
        types: Option<&[SessionTypeFilter]>,
        limit: usize,
        source: &super::ModelHistorySource,
    ) -> Result<Vec<SessionSearchResult>> {
        if let Some(target) = session_id {
            if !source.may_read_window(&*self.read_conn()?, target, false)? {
                anyhow::bail!("Requested session history is unavailable to this source");
            }
        }
        self.search_messages_inner(
            query,
            None,
            session_id,
            types,
            limit,
            false,
            true,
            Some(source),
        )
    }

    // Shared owner UI/model query builder; the source is sealed backend context,
    // not another public filter that a caller can use to widen model access.
    #[allow(clippy::too_many_arguments)]
    fn search_messages_inner(
        &self,
        query: &str,
        agent_id: Option<&str>,
        session_id: Option<&str>,
        types: Option<&[SessionTypeFilter]>,
        limit: usize,
        include_title_matches: bool,
        exclude_imported: bool,
        model_source: Option<&super::ModelHistorySource>,
    ) -> Result<Vec<SessionSearchResult>> {
        if limit == 0 {
            return Ok(Vec::new());
        }

        let fts_query = sanitize_fts_query(query);
        let trigram_query = sanitize_trigram_query(query);
        let like_pattern = build_search_like_pattern(query);
        if fts_query.is_empty() && trigram_query.is_empty() && like_pattern.is_none() {
            return Ok(Vec::new());
        }

        // Build dynamic WHERE / params. Each concrete query binds its match
        // parameter first, then appends these shared filters.
        let mut where_clauses: Vec<String> = vec!["s.kind <> 'personal_assistant_research' AND NOT EXISTS(SELECT 1 FROM assistant_research_runs research WHERE research.session_id=s.id)".to_owned()];
        let mut filter_params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

        if exclude_imported {
            // Shared by FTS, trigram, and any title query, before LIMIT.
            // Owner UI calls never enter this model-only branch.
            let private_filter = if let Some(source) = model_source {
                source.private_filter(&*self.read_conn()?, session_id)?
            } else {
                Some(super::model_search::NONPRIVATE_SEARCH_SQL)
            };
            if let Some(filter) = private_filter {
                where_clauses.push(format!("({filter})"));
            }
            where_clauses.push(
                "NOT EXISTS (SELECT 1 FROM session_import_sources src WHERE src.session_id = s.id)"
                    .to_string(),
            );
        }

        if let Some(aid) = agent_id {
            where_clauses.push("s.agent_id = ?".to_string());
            filter_params.push(Box::new(aid.to_string()));
        }

        if let Some(sid) = session_id {
            where_clauses.push("m.session_id = ?".to_string());
            filter_params.push(Box::new(sid.to_string()));
        } else {
            // Global FTS path: hide incognito sessions + knowledge-space
            // conversations (the latter have their own KB-panel history search).
            // The in-session search path (Some(sid)) already scopes to one
            // session and is allowed to search its content while it is open.
            where_clauses.push("s.incognito = 0".to_string());
            where_clauses.push(
                "s.kind NOT IN ('side','knowledge','design','eval_fixture','personal_assistant','personal_assistant_im','personal_assistant_research')"
                    .to_string(),
            );
            where_clauses.push("s.archived_at IS NULL".to_string());
        }

        // Session type filter — channel presence is detected via LEFT JOIN.
        if let Some(type_list) = types {
            if !type_list.is_empty() {
                let mut type_clauses: Vec<String> = Vec::new();
                for t in type_list {
                    match t {
                        SessionTypeFilter::Regular => type_clauses.push(
                            "(s.is_cron = 0 AND s.parent_session_id IS NULL AND cc.channel_id IS NULL AND s.kind NOT IN ('side','knowledge','design','eval_fixture','personal_assistant','personal_assistant_im','personal_assistant_research'))".to_string(),
                        ),
                        SessionTypeFilter::Cron => {
                            type_clauses.push("s.is_cron = 1".to_string())
                        }
                        SessionTypeFilter::Subagent => {
                            type_clauses.push("s.parent_session_id IS NOT NULL".to_string())
                        }
                        SessionTypeFilter::Channel => {
                            type_clauses.push("cc.channel_id IS NOT NULL".to_string())
                        }
                    }
                }
                where_clauses.push(format!("({})", type_clauses.join(" OR ")));
            }
        }

        let and_where_sql = if where_clauses.is_empty() {
            String::new()
        } else {
            format!(" AND {}", where_clauses.join(" AND "))
        };
        let plain_where_sql = if where_clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", where_clauses.join(" AND "))
        };

        // STX/ETX (U+0002/U+0003) — never valid in user text — so the frontend
        // can split without HTML escape/unescape that could reintroduce an
        // attribute-level XSS from user-authored `<mark onclick=…>`.
        let fts_sql = format!(
            "SELECT m.id, m.session_id, m.role,
                    snippet(messages_fts, 0, '\x02', '\x03', '…', 16) AS snippet,
                    m.timestamp,
                    s.title, s.agent_id, s.is_cron, s.parent_session_id, s.project_id,
                    cc.channel_id, cc.chat_type,
                    fts.rank
             FROM messages_fts fts
             JOIN assistant_visible_messages m ON m.id = fts.rowid
             JOIN sessions s ON s.id = m.session_id
             LEFT JOIN channel_conversations cc ON cc.session_id = s.id
             WHERE messages_fts MATCH ?
               AND m.role IN ('user', 'assistant'){}
             ORDER BY fts.rank
             LIMIT {}",
            and_where_sql, limit
        );

        let trigram_sql = format!(
            "SELECT m.id, m.session_id, m.role,
                    snippet(messages_trigram_fts, 0, '\x02', '\x03', '…', 16) AS snippet,
                    m.timestamp,
                    s.title, s.agent_id, s.is_cron, s.parent_session_id, s.project_id,
                    cc.channel_id, cc.chat_type,
                    tri.rank
             FROM messages_trigram_fts tri
             JOIN assistant_visible_messages m ON m.id = tri.rowid
             JOIN sessions s ON s.id = m.session_id
             LEFT JOIN channel_conversations cc ON cc.session_id = s.id
             WHERE messages_trigram_fts MATCH ?
               AND m.role IN ('user', 'assistant'){}
             ORDER BY tri.rank
             LIMIT {}",
            and_where_sql, limit
        );

        // Run the FTS query on a read-pool connection. FTS shadow-table
        // corruption surfaces while *stepping* the virtual table, so it is
        // propagated (not swallowed like benign per-row errors) to drive the
        // rebuild-and-retry below.
        let run_fts = |conn: &Connection| -> rusqlite::Result<Vec<SessionSearchResult>> {
            let mut stmt = conn.prepare(&fts_sql)?;
            let mut param_refs: Vec<&dyn rusqlite::types::ToSql> =
                Vec::with_capacity(filter_params.len() + 1);
            param_refs.push(&fts_query);
            param_refs.extend(filter_params.iter().map(|p| p.as_ref()));
            let rows = stmt.query_map(param_refs.as_slice(), |row| {
                Ok(SessionSearchResult {
                    message_id: row.get(0)?,
                    session_id: row.get(1)?,
                    message_role: row.get(2)?,
                    content_snippet: row.get(3)?,
                    timestamp: row.get(4)?,
                    session_title: row.get(5)?,
                    agent_id: row.get(6)?,
                    is_cron: row.get::<_, i64>(7).unwrap_or(0) != 0,
                    parent_session_id: row.get(8)?,
                    project_id: row.get(9)?,
                    channel_type: row.get(10)?,
                    channel_chat_type: row.get(11)?,
                    relevance_rank: row.get::<_, f64>(12).unwrap_or(0.0),
                    match_kind: SEARCH_MATCH_KIND_MESSAGE.to_string(),
                })
            })?;
            let mut results = Vec::new();
            for r in rows {
                match r {
                    Ok(item) => results.push(item),
                    // Corruption → propagate so the caller can rebuild + retry.
                    Err(e) if Self::is_fts_corruption(&e) => return Err(e),
                    // Benign per-row decode error → skip, matching the prior
                    // `filter_map(|r| r.ok())` behavior.
                    Err(_) => {}
                }
            }
            Ok(results)
        };

        let run_trigram = |conn: &Connection| -> rusqlite::Result<Vec<SessionSearchResult>> {
            let mut stmt = conn.prepare(&trigram_sql)?;
            let mut param_refs: Vec<&dyn rusqlite::types::ToSql> =
                Vec::with_capacity(filter_params.len() + 1);
            param_refs.push(&trigram_query);
            param_refs.extend(filter_params.iter().map(|p| p.as_ref()));
            let rows = stmt.query_map(param_refs.as_slice(), |row| {
                Ok(SessionSearchResult {
                    message_id: row.get(0)?,
                    session_id: row.get(1)?,
                    message_role: row.get(2)?,
                    content_snippet: row.get(3)?,
                    timestamp: row.get(4)?,
                    session_title: row.get(5)?,
                    agent_id: row.get(6)?,
                    is_cron: row.get::<_, i64>(7).unwrap_or(0) != 0,
                    parent_session_id: row.get(8)?,
                    project_id: row.get(9)?,
                    channel_type: row.get(10)?,
                    channel_chat_type: row.get(11)?,
                    relevance_rank: row.get::<_, f64>(12).unwrap_or(1_000_000.0) + 1_000_000.0,
                    match_kind: SEARCH_MATCH_KIND_MESSAGE.to_string(),
                })
            })?;
            let mut results = Vec::new();
            for r in rows {
                match r {
                    Ok(item) => results.push(item),
                    Err(e) if Self::is_fts_corruption(&e) => return Err(e),
                    Err(_) => {}
                }
            }
            Ok(results)
        };

        let mut results = Vec::new();
        let mut seen_message_ids: HashSet<i64> = HashSet::new();

        // Global sidebar search should find sessions by title too. Keep
        // in-session Cmd/Ctrl+F message-only so navigation always lands on a
        // visible bubble.
        if include_title_matches && session_id.is_none() {
            if let Some(pattern) = like_pattern.as_deref() {
                let title_sql = format!(
                    "SELECT COALESCE(lm.id, 0), s.id, 'title',
                            COALESCE(s.title, '') AS snippet_source,
                            COALESCE(lm.timestamp, s.updated_at) AS hit_timestamp,
                            s.title, s.agent_id, s.is_cron, s.parent_session_id, s.project_id,
                            cc.channel_id, cc.chat_type
                     FROM sessions s
                     LEFT JOIN channel_conversations cc ON cc.session_id = s.id
                     LEFT JOIN assistant_visible_messages lm ON lm.id = (
                         SELECT MAX(m2.id) FROM assistant_visible_messages m2 WHERE m2.session_id = s.id
                     )
                     {}
                     {} COALESCE(s.title, '') LIKE ? ESCAPE '\\'
                     ORDER BY s.updated_at DESC
                     LIMIT {}",
                    plain_where_sql,
                    if plain_where_sql.is_empty() {
                        "WHERE"
                    } else {
                        "AND"
                    },
                    limit
                );
                let conn = self.read_conn()?;
                let mut stmt = conn.prepare(&title_sql)?;
                let mut param_refs: Vec<&dyn rusqlite::types::ToSql> =
                    Vec::with_capacity(filter_params.len() + 1);
                param_refs.extend(filter_params.iter().map(|p| p.as_ref()));
                param_refs.push(&pattern);
                let rows = stmt.query_map(param_refs.as_slice(), |row| {
                    let title: String = row.get(3)?;
                    Ok(SessionSearchResult {
                        message_id: row.get(0)?,
                        session_id: row.get(1)?,
                        message_role: row.get(2)?,
                        content_snippet: highlighted_search_snippet(&title, query, 80),
                        timestamp: row.get(4)?,
                        session_title: row.get(5)?,
                        agent_id: row.get(6)?,
                        is_cron: row.get::<_, i64>(7).unwrap_or(0) != 0,
                        parent_session_id: row.get(8)?,
                        project_id: row.get(9)?,
                        channel_type: row.get(10)?,
                        channel_chat_type: row.get(11)?,
                        relevance_rank: -1_000_000.0,
                        match_kind: SEARCH_MATCH_KIND_TITLE.to_string(),
                    })
                })?;
                for row in rows {
                    if results.len() >= limit {
                        break;
                    }
                    if let Ok(hit) = row {
                        results.push(hit);
                    }
                }
            }
        }

        if !fts_query.is_empty() && results.len() < limit {
            // FTS search is a hot read (Cmd+F + /sessions) — route to the read pool.
            let conn = self.read_conn()?;
            let fts_results = match run_fts(&conn) {
                Ok(results) => results,
                Err(e) if Self::is_fts_corruption(&e) => {
                    // The one-time open gate means the every-open rebuild no longer
                    // self-heals corruption that develops later, and the read pool
                    // is READ_ONLY. Recover on demand: rebuild via the writer, then
                    // retry once on a fresh read connection.
                    drop(conn);
                    app_warn!(
                        "session",
                        "db",
                        "search_messages hit FTS corruption ({}); rebuilding index and retrying",
                        e
                    );
                    self.rebuild_fts()?;
                    let conn = self.read_conn()?;
                    run_fts(&conn)
                        .map_err(|e| anyhow::anyhow!("FTS search failed after rebuild: {}", e))?
                }
                Err(e) => return Err(anyhow::anyhow!("FTS search failed: {}", e)),
            };
            for hit in fts_results {
                seen_message_ids.insert(hit.message_id);
                if results.len() < limit {
                    results.push(hit);
                }
            }
        }

        // FTS is token-based and misses common substring cases (partial English
        // words, many CJK substrings). Use the trigram side index for those
        // substring hits instead of falling back to a full `messages LIKE '%q%'`
        // scan on every global search.
        if !trigram_query.is_empty() && results.len() < limit {
            let conn = self.read_conn()?;
            let trigram_results = match run_trigram(&conn) {
                Ok(results) => results,
                Err(e) if Self::is_fts_corruption(&e) => {
                    drop(conn);
                    app_warn!(
                        "session",
                        "db",
                        "search_messages hit trigram FTS corruption ({}); rebuilding index and retrying",
                        e
                    );
                    self.rebuild_fts()?;
                    let conn = self.read_conn()?;
                    run_trigram(&conn).map_err(|e| {
                        anyhow::anyhow!("trigram FTS search failed after rebuild: {}", e)
                    })?
                }
                Err(e) => return Err(anyhow::anyhow!("trigram FTS search failed: {}", e)),
            };
            for hit in trigram_results {
                if results.len() >= limit {
                    break;
                }
                if seen_message_ids.insert(hit.message_id) {
                    results.push(hit);
                }
            }
        }

        Ok(results)
    }

    /// FTS5 search that returns up to `limit` *distinct* sessions (best-rank
    /// snippet per session). Unlike `search_messages`, the limit is applied
    /// at session granularity, so a single chatty session can't crowd out
    /// other matching sessions in the results.
    ///
    /// Used by the `/sessions <query>` picker so a common term doesn't lose
    /// matches just because one session has dozens of hits. Excludes
    /// incognito and imported sessions before LIMIT so IM pickers never
    /// surface local-only transcript text or lose eligible results.
    pub fn search_distinct_session_snippets(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<(String, String)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }

        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;

        let fts_query = sanitize_fts_query(query);
        let trigram_query = sanitize_trigram_query(query);
        let like_pattern = build_search_like_pattern(query);
        if fts_query.is_empty() && trigram_query.is_empty() && like_pattern.is_none() {
            return Ok(Vec::new());
        }

        let mut results: Vec<(String, String)> = Vec::new();
        let mut seen_session_ids: HashSet<String> = HashSet::new();

        if let Some(pattern) = like_pattern.as_deref() {
            let title_sql = format!(
                "SELECT s.id, COALESCE(s.title, '') AS title
                 FROM sessions s
                 WHERE s.incognito = 0
                   AND s.archived_at IS NULL
                   AND s.kind NOT IN ('side','knowledge','design','eval_fixture','personal_assistant','personal_assistant_im','personal_assistant_research')
                   AND NOT EXISTS (SELECT 1 FROM personal_assistant_private_sessions pa WHERE pa.session_id = s.id)
                   AND NOT EXISTS (SELECT 1 FROM session_import_sources src WHERE src.session_id = s.id)
                   AND COALESCE(s.title, '') LIKE ?1 ESCAPE '\\'
                 ORDER BY s.updated_at DESC
                 LIMIT {}",
                limit
            );
            let mut stmt = conn.prepare(&title_sql)?;
            let rows = stmt.query_map(params![pattern], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                if results.len() >= limit {
                    break;
                }
                if let Ok((session_id, title)) = row {
                    if seen_session_ids.insert(session_id.clone()) {
                        results.push((session_id, highlighted_search_snippet(&title, query, 80)));
                    }
                }
            }
        }

        // Materialize the FTS-only projection before windowing: SQLite FTS5
        // cannot evaluate snippet() in the window-function context. The window
        // then keeps one best-ranked hit per session before LIMIT, so a chatty
        // session cannot crowd out other matching sessions.
        if !fts_query.is_empty() && results.len() < limit {
            let sql = format!(
                "WITH matching AS MATERIALIZED (
                     SELECT m.session_id AS session_id,
                            snippet(messages_fts, 0, '\x02', '\x03', '…', 16) AS snippet,
                            fts.rank AS rank
                     FROM messages_fts fts
                     JOIN assistant_visible_messages m ON m.id = fts.rowid
                     JOIN sessions s ON s.id = m.session_id
                     WHERE messages_fts MATCH ?1
                       AND m.role IN ('user', 'assistant')
                       AND s.incognito = 0
                       AND s.archived_at IS NULL
                       AND s.kind NOT IN ('side','knowledge','design','eval_fixture','personal_assistant','personal_assistant_im','personal_assistant_research')
                       AND NOT EXISTS (SELECT 1 FROM personal_assistant_private_sessions pa WHERE pa.session_id = s.id)
                       AND NOT EXISTS (SELECT 1 FROM session_import_sources src WHERE src.session_id = s.id)
                 )
                 SELECT session_id, snippet FROM (
                     SELECT session_id, snippet, rank,
                            ROW_NUMBER() OVER (PARTITION BY session_id ORDER BY rank) AS rn
                     FROM matching
                 ) WHERE rn = 1
                 ORDER BY rank
                 LIMIT {}",
                limit
            );

            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![fts_query], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                if results.len() >= limit {
                    break;
                }
                if let Ok((session_id, snippet)) = row {
                    if seen_session_ids.insert(session_id.clone()) {
                        results.push((session_id, snippet));
                    }
                }
            }
        }

        if !trigram_query.is_empty() && results.len() < limit {
            let trigram_sql = format!(
                "WITH matching AS MATERIALIZED (
                     SELECT m.session_id AS session_id,
                            snippet(messages_trigram_fts, 0, '\x02', '\x03', '…', 16) AS snippet,
                            tri.rank AS rank
                     FROM messages_trigram_fts tri
                     JOIN assistant_visible_messages m ON m.id = tri.rowid
                     JOIN sessions s ON s.id = m.session_id
                     WHERE messages_trigram_fts MATCH ?1
                       AND m.role IN ('user', 'assistant')
                       AND s.incognito = 0
                       AND s.archived_at IS NULL
                       AND s.kind NOT IN ('side','knowledge','design','eval_fixture','personal_assistant','personal_assistant_im','personal_assistant_research')
                       AND NOT EXISTS (SELECT 1 FROM personal_assistant_private_sessions pa WHERE pa.session_id = s.id)
                       AND NOT EXISTS (SELECT 1 FROM session_import_sources src WHERE src.session_id = s.id)
                 )
                 SELECT session_id, snippet FROM (
                     SELECT session_id, snippet, rank,
                            ROW_NUMBER() OVER (PARTITION BY session_id ORDER BY rank) AS rn
                     FROM matching
                 ) WHERE rn = 1
                 ORDER BY rank
                 LIMIT {}",
                limit
            );
            let mut stmt = conn.prepare(&trigram_sql)?;
            let rows = stmt.query_map(params![trigram_query], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                if results.len() >= limit {
                    break;
                }
                if let Ok((session_id, snippet)) = row {
                    if seen_session_ids.insert(session_id.clone()) {
                        results.push((session_id, snippet));
                    }
                }
            }
        }

        Ok(results)
    }

    /// Load a window of messages around a target message id.
    ///
    /// Returns `(messages_in_asc_order, total_count, has_more_before,
    /// has_more_after)`. The window contains up to `before` messages with
    /// `id <= target_message_id` (inclusive of the target) and up to `after`
    /// messages with `id > target_message_id`. The `before` side is aligned
    /// to a user-row boundary; the `after` side is returned as-is (mid-turn
    /// truncation on the trailing side is acceptable since the target itself
    /// anchors the view).
    pub fn load_session_messages_around(
        &self,
        session_id: &str,
        target_message_id: i64,
        before: u32,
        after: u32,
    ) -> Result<(Vec<SessionMessage>, u32, bool, bool)> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;

        Self::load_session_messages_around_with_conn(
            &conn,
            session_id,
            target_message_id,
            before,
            after,
        )
    }

    fn load_session_messages_around_with_conn(
        conn: &Connection,
        session_id: &str,
        target_message_id: i64,
        before: u32,
        after: u32,
    ) -> Result<(Vec<SessionMessage>, u32, bool, bool)> {
        let total: u32 = conn.query_row(
            "SELECT COUNT(*) FROM assistant_visible_messages AS messages WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        )?;

        // Load `before` messages with id <= target (DESC, then reverse).
        let mut before_stmt = conn.prepare(
            "SELECT id, session_id, role, content, timestamp,
                    attachments_meta, model, tokens_in, tokens_out, reasoning_effort,
                    tool_call_id, tool_name, tool_arguments, tool_result,
                    tool_duration_ms, is_error, thinking, ttft_ms, tokens_in_last,
                    tokens_cache_creation, tokens_cache_read, tool_metadata, stream_status, persistence_run_id
             FROM assistant_visible_messages AS messages
             WHERE session_id = ?1 AND id <= ?2
             ORDER BY id DESC
             LIMIT ?3",
        )?;
        let before_rows = before_stmt
            .query_map(params![session_id, target_message_id, before], |row| {
                Self::row_to_session_message(row)
            })?;
        let mut before_msgs = Vec::new();
        for row in before_rows {
            before_msgs.push(row?);
        }
        before_msgs.reverse();

        Self::align_window_to_user_boundary(&conn, session_id, &mut before_msgs)?;

        // Load `after` messages with id > target (ASC).
        let mut after_stmt = conn.prepare(
            "SELECT id, session_id, role, content, timestamp,
                    attachments_meta, model, tokens_in, tokens_out, reasoning_effort,
                    tool_call_id, tool_name, tool_arguments, tool_result,
                    tool_duration_ms, is_error, thinking, ttft_ms, tokens_in_last,
                    tokens_cache_creation, tokens_cache_read, tool_metadata, stream_status, persistence_run_id
             FROM assistant_visible_messages AS messages
             WHERE session_id = ?1 AND id > ?2
             ORDER BY id ASC
             LIMIT ?3",
        )?;
        let after_rows = after_stmt
            .query_map(params![session_id, target_message_id, after], |row| {
                Self::row_to_session_message(row)
            })?;
        let mut after_msgs = Vec::new();
        for row in after_rows {
            after_msgs.push(row?);
        }

        // Extend the trailing edge to the next user boundary so the around
        // page contains complete turns. Without this a hit landing inside a
        // long tool loop would split the turn and force the frontend to
        // synthesise a placeholder assistant — and the next `_after` page
        // would synthesise a second one for the leading orphans.
        let after_anchor = after_msgs.last().map(|m| m.id).unwrap_or(target_message_id);
        Self::extend_window_to_turn_end(&conn, session_id, after_anchor, &mut after_msgs)?;

        let has_more_before = match before_msgs.first() {
            Some(first) => Self::has_messages_before(&conn, session_id, first.id),
            None => false,
        };
        let has_more_after = match after_msgs.last() {
            Some(last) => Self::has_messages_after(&conn, session_id, last.id),
            None => Self::has_messages_after(&conn, session_id, target_message_id),
        };

        let mut messages = before_msgs;
        messages.extend(after_msgs);
        Ok((messages, total, has_more_before, has_more_after))
    }

    pub(crate) fn load_model_search_window(
        &self,
        source: &super::ModelHistorySource,
        hit: &SessionSearchResult,
        query: &str,
        global: bool,
        before: u32,
        after: u32,
    ) -> Result<Option<super::ModelSearchWindow>> {
        let conn = self.read_conn()?;
        let tx = conn.unchecked_transaction()?;
        if !source.may_read_window(&tx, &hit.session_id, global)? {
            return Ok(None);
        }
        let live: Option<(Option<String>,String,String,String)> = tx.query_row(
            "SELECT s.title,m.content,m.role,m.timestamp FROM assistant_visible_messages m JOIN sessions s ON s.id=m.session_id
             WHERE m.id=?1 AND m.session_id=?2", params![hit.message_id,hit.session_id],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
        ).optional()?;
        let Some((title, content, role, timestamp)) = live else {
            return Ok(None);
        };
        let (messages, total, has_more_before, has_more_after) =
            Self::load_session_messages_around_with_conn(
                &tx,
                &hit.session_id,
                hit.message_id,
                before,
                after,
            )?;
        let mut hit = hit.clone();
        hit.session_title = title;
        hit.content_snippet = highlighted_search_snippet(&content, query, 80);
        hit.message_role = role;
        hit.timestamp = timestamp;
        tx.commit()?;
        Ok(Some(super::ModelSearchWindow {
            hit,
            messages,
            total,
            has_more_before,
            has_more_after,
        }))
    }

    // ── Behavior awareness helpers ──────────────────────────────

    /// Read the per-session override JSON for behavior awareness, if any.
    pub fn get_session_awareness_config_json(&self, session_id: &str) -> Result<Option<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare("SELECT awareness_config_json FROM sessions WHERE id = ?1")?;
        let mut rows = stmt.query(params![session_id])?;
        if let Some(row) = rows.next()? {
            let val: Option<String> = row.get(0)?;
            return Ok(val.filter(|s| !s.is_empty()));
        }
        Ok(None)
    }

    /// Write (or clear with `None`) the per-session override JSON for
    /// behavior awareness.
    pub fn set_session_awareness_config_json(
        &self,
        session_id: &str,
        json: Option<&str>,
    ) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        conn.execute(
            "UPDATE sessions SET awareness_config_json = ?1 WHERE id = ?2",
            params![json, session_id],
        )?;
        Ok(())
    }

    /// Return the last user message of a session, truncated to `max_chars`.
    /// Used as a fallback preview when no SessionFacet is cached.
    pub fn last_user_message_preview(
        &self,
        session_id: &str,
        max_chars: usize,
    ) -> Result<Option<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT content FROM assistant_visible_messages AS messages
             WHERE session_id = ?1 AND role = 'user' AND length(content) > 0
             ORDER BY id DESC LIMIT 1",
        )?;
        let mut rows = stmt.query(params![session_id])?;
        if let Some(row) = rows.next()? {
            let content: String = row.get(0)?;
            let trimmed = crate::truncate_utf8(content.trim(), max_chars).to_string();
            if trimmed.is_empty() {
                return Ok(None);
            }
            return Ok(Some(trimmed));
        }
        Ok(None)
    }

    /// Whether the two most recent user messages of `session_id` are
    /// within `window_secs` of each other. Used by the auto-review trigger
    /// as a proxy for "user just corrected themselves / changed their mind"
    /// — those turns are exactly the ones where a fresh skill draft is
    /// most likely to come from a genuine learning. Returns `false` when
    /// the session has fewer than 2 user messages or the deltas can't be
    /// parsed (best-effort).
    pub fn user_messages_within(&self, session_id: &str, window_secs: u64) -> Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT timestamp FROM assistant_visible_messages AS messages
             WHERE session_id = ?1 AND role = 'user'
             ORDER BY id DESC LIMIT 2",
        )?;
        let mut rows = stmt.query(params![session_id])?;
        let first = match rows.next()? {
            Some(r) => r.get::<_, String>(0)?,
            None => return Ok(false),
        };
        let second = match rows.next()? {
            Some(r) => r.get::<_, String>(0)?,
            None => return Ok(false),
        };
        let (a, b) = match (
            chrono::DateTime::parse_from_rfc3339(&first),
            chrono::DateTime::parse_from_rfc3339(&second),
        ) {
            (Ok(a), Ok(b)) => (a, b),
            _ => return Ok(false),
        };
        let delta = (a - b).num_seconds().unsigned_abs();
        Ok(delta <= window_secs)
    }

    /// Return the last N user messages for a session within a time window.
    /// Used by awareness LLM extraction to give the model concrete recent activity.
    pub fn recent_user_messages_for_preview(
        &self,
        session_id: &str,
        since_rfc3339: &str,
        limit: u32,
        max_chars_per_msg: usize,
    ) -> Result<Vec<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!("Lock error: {}", e))?;
        let mut stmt = conn.prepare(
            "SELECT content FROM assistant_visible_messages AS messages
             WHERE session_id = ?1
               AND role = 'user'
               AND length(content) > 0
               AND timestamp >= ?2
             ORDER BY id DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![session_id, since_rfc3339, limit as i64], |row| {
            row.get::<_, String>(0)
        })?;
        let mut out = Vec::new();
        for row in rows {
            let content = row?;
            out.push(crate::truncate_utf8(content.trim(), max_chars_per_msg).to_string());
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        rewind_provider_context_before_user, SessionDB, SessionTypeFilter,
        SEARCH_MATCH_KIND_MESSAGE, SEARCH_MATCH_KIND_TITLE,
    };
    use crate::session::{
        ChatTurnStatus, CommitAssistantTurn, CreateStreamRun, NewMessage, SessionKind,
        SessionOrigin,
    };
    use rusqlite::{params, Connection, OptionalExtension};

    fn ensure_channel_conversations_table(db: &SessionDB) {
        // Mirror the production schema in `ChannelDB::migrate` (1:1 attach).
        let conn = db.conn.lock().expect("lock connection");
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS channel_conversations (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                channel_id TEXT NOT NULL,
                account_id TEXT NOT NULL,
                chat_id TEXT NOT NULL,
                thread_id TEXT,
                session_id TEXT NOT NULL,
                sender_id TEXT,
                sender_name TEXT,
                chat_type TEXT NOT NULL DEFAULT 'dm',
                source TEXT NOT NULL DEFAULT 'inbound',
                attached_at TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                FOREIGN KEY (session_id) REFERENCES sessions(id) ON DELETE CASCADE
            );",
        )
        .expect("create channel conversations table");
    }

    fn ensure_projects_table(db: &SessionDB) {
        let conn = db.conn.lock().expect("lock connection");
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS projects (
                id TEXT PRIMARY KEY,
                updated_at INTEGER NOT NULL DEFAULT 0,
                archived INTEGER NOT NULL DEFAULT 0,
                sort_order INTEGER NOT NULL DEFAULT 0
            );",
        )
        .expect("create projects table");
    }

    fn temp_db_path(name: &str) -> std::path::PathBuf {
        let unique = format!(
            "{}-{}-{}.sqlite3",
            name,
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        );
        std::env::temp_dir().join(unique)
    }

    #[test]
    fn model_preference_read_does_not_require_optional_channel_tables() {
        let db_path = temp_db_path("session-model-preference");
        let db = SessionDB::open(&db_path).expect("open session db");
        let parent = db.create_session("ha-main").expect("create parent");
        let child = db
            .create_session_with_parent("ha-main", Some(&parent.id))
            .expect("create child");
        db.update_session_model(&parent.id, Some("provider"), None, Some("selected"))
            .expect("select parent model");
        db.update_session_model(&child.id, None, None, None)
            .expect("clear child model");

        assert_eq!(
            db.get_session_model_preference(&parent.id)
                .expect("read parent model"),
            Some(("provider".into(), "selected".into()))
        );
        assert!(db
            .get_session_model_preference(&child.id)
            .expect("read child model")
            .is_none());
        assert!(db
            .get_session_model_preference("missing")
            .expect("read missing session")
            .is_none());

        drop(db);
        let _ = std::fs::remove_file(db_path);
    }

    #[test]
    fn provider_context_rewind_removes_the_edited_turn_suffix() {
        let context = serde_json::json!([
            {"role": "user", "content": "earlier"},
            {"role": "assistant", "content": "earlier answer"},
            {"role": "user", "content": [{"type": "input_text", "text": "edit me"}]},
            {"role": "assistant", "content": "discard me"}
        ])
        .to_string();

        let rewound = rewind_provider_context_before_user(&context, "edit me", false)
            .expect("rewind context");
        let value: serde_json::Value = serde_json::from_str(&rewound).expect("parse rewound");
        assert_eq!(value.as_array().map(Vec::len), Some(2));
        assert_eq!(value[1]["content"], "earlier answer");
    }

    #[test]
    fn provider_context_rewind_preserves_a_merged_previous_user_prompt() {
        let context = serde_json::json!([
            {"role": "user", "content": "earlier\n\nedit me"},
            {"role": "assistant", "content": "discard me"}
        ])
        .to_string();

        let rewound = rewind_provider_context_before_user(&context, "edit me", false)
            .expect("rewind merged context");
        let value: serde_json::Value = serde_json::from_str(&rewound).expect("parse rewound");
        assert_eq!(value.as_array().map(Vec::len), Some(1));
        assert_eq!(value[0]["content"], "earlier");
    }

    #[test]
    fn ephemeral_test_open_does_not_change_production_durability() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sessions.db");

        {
            let db = SessionDB::open_ephemeral_for_test(&path).expect("open ephemeral db");
            let conn = db.conn.lock().expect("lock ephemeral db");
            let journal: String = conn
                .query_row("PRAGMA journal_mode", [], |row| row.get(0))
                .expect("read journal mode");
            let synchronous: i64 = conn
                .query_row("PRAGMA synchronous", [], |row| row.get(0))
                .expect("read synchronous mode");
            let temp_store: i64 = conn
                .query_row("PRAGMA temp_store", [], |row| row.get(0))
                .expect("read temp store mode");
            assert_eq!(journal, "memory");
            assert_eq!(synchronous, 0);
            assert_eq!(temp_store, 2);
        }

        let db = SessionDB::open(&path).expect("reopen durable db");
        let conn = db.conn.lock().expect("lock durable db");
        let journal: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .expect("read durable journal mode");
        let synchronous: i64 = conn
            .query_row("PRAGMA synchronous", [], |row| row.get(0))
            .expect("read durable synchronous mode");
        assert_eq!(journal, "wal");
        assert_eq!(synchronous, 2);
    }

    #[test]
    fn fixed_message_watermark_excludes_a_later_completed_turn() {
        let path = temp_db_path("attach-watermark");
        let db = SessionDB::open_ephemeral_for_test(&path).expect("open db");
        let session = db.create_session("ha-main").expect("create session");
        db.append_message(&session.id, &NewMessage::user("u1"))
            .expect("append u1");
        let a1 = db
            .append_message(&session.id, &NewMessage::assistant("a1"))
            .expect("append a1");
        let watermark = db
            .latest_session_message_id(&session.id)
            .expect("read watermark")
            .expect("watermark");
        assert_eq!(watermark, a1);

        db.append_message(&session.id, &NewMessage::user("u2"))
            .expect("append u2");
        db.append_message(&session.id, &NewMessage::assistant("a2"))
            .expect("append a2");

        let captured = db
            .load_session_messages_latest_through(&session.id, watermark, 50)
            .expect("load fixed snapshot");
        assert!(captured.iter().all(|message| message.id <= watermark));
        assert_eq!(
            captured
                .iter()
                .rev()
                .find(|message| matches!(message.role, crate::session::MessageRole::Assistant))
                .map(|message| message.content.as_str()),
            Some("a1")
        );
    }

    #[test]
    fn injection_user_append_rolls_back_on_touch_failure_and_stays_idempotent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sessions.db");
        let db = SessionDB::open_ephemeral_for_test(&path).expect("open db");
        let session = db.create_session("ha-main").expect("create session");

        {
            let conn = db.conn.lock().expect("lock connection");
            conn.execute_batch(
                "CREATE TRIGGER fail_injection_session_touch
                 BEFORE UPDATE OF updated_at ON sessions
                 BEGIN
                   SELECT RAISE(ABORT, 'forced session touch failure');
                 END;",
            )
            .expect("install failure trigger");
        }

        let failed_run = "injection-atomic-failure";
        let mut failed = NewMessage::user("failed injection");
        failed.attachments_meta =
            Some(serde_json::json!({ "subagent_result": { "run_id": failed_run } }).to_string());
        assert!(db
            .append_injection_user_msg_if_missing(&session.id, failed_run, &failed)
            .is_err());
        assert!(!db
            .has_injection_user_msg(&session.id, failed_run)
            .expect("read rolled-back marker"));

        {
            let conn = db.conn.lock().expect("lock connection");
            conn.execute_batch("DROP TRIGGER fail_injection_session_touch;")
                .expect("remove failure trigger");
        }

        let delivered_run = "injection-atomic-idempotent";
        let mut delivered = NewMessage::user("delivered injection");
        delivered.attachments_meta =
            Some(serde_json::json!({ "subagent_result": { "run_id": delivered_run } }).to_string());
        assert!(db
            .append_injection_user_msg_if_missing(&session.id, delivered_run, &delivered)
            .expect("append first copy"));
        assert!(!db
            .append_injection_user_msg_if_missing(&session.id, delivered_run, &delivered)
            .expect("skip duplicate copy"));
        assert!(db
            .has_injection_user_msg(&session.id, delivered_run)
            .expect("read delivered marker"));
        let delivered_id = db
            .injection_user_message_id(&session.id, delivered_run)
            .expect("read injection anchor")
            .expect("injection anchor");
        assert_eq!(
            db.get_message(delivered_id)
                .expect("read anchored message")
                .expect("anchored message")
                .content,
            "delivered injection"
        );
    }

    fn set_session_updated_at(db: &SessionDB, session_id: &str, updated_at: &str) {
        let conn = db.conn.lock().expect("lock connection");
        conn.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            rusqlite::params![updated_at, session_id],
        )
        .expect("update session timestamp");
    }

    #[test]
    fn archived_session_leaves_active_surfaces_and_can_be_restored() {
        let db_path = temp_db_path("session-archive-lifecycle");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let session = db.create_session("ha-main").expect("create session");
        db.append_message(&session.id, &NewMessage::user("hello"))
            .expect("append user message");
        db.append_message(&session.id, &NewMessage::assistant("hi"))
            .expect("append assistant message");
        db.set_session_pinned(&session.id, true)
            .expect("pin session");

        assert_eq!(db.regular_unread_total(None).expect("unread total"), 1);
        assert_eq!(db.list_sessions(None).expect("active list").len(), 1);

        db.set_session_archived(&session.id, true)
            .expect("archive session");

        let archived_meta = db
            .get_session(&session.id)
            .expect("get archived session")
            .expect("archived session exists");
        assert!(archived_meta.archived_at.is_some());
        assert!(archived_meta.pinned_at.is_none());
        assert!(db.list_sessions(None).expect("active list").is_empty());
        assert_eq!(db.regular_unread_total(None).expect("unread total"), 0);
        let (archived, total) = db
            .list_archived_sessions_paged(None, None)
            .expect("archive list");
        assert_eq!(total, 1);
        assert_eq!(archived[0].id, session.id);

        db.set_session_archived(&session.id, false)
            .expect("restore session");

        let restored = db.list_sessions(None).expect("restored active list");
        assert_eq!(restored.len(), 1);
        assert!(restored[0].archived_at.is_none());
        assert_eq!(db.regular_unread_total(None).expect("unread total"), 0);
        assert!(db
            .list_archived_sessions_paged(None, None)
            .expect("archive list")
            .0
            .is_empty());

        let _ = std::fs::remove_file(&db_path);
    }

    /// Sidebar countdown source: only pending rows with a real, still-future
    /// timeout participate; NULL / 0 / expired / answered rows are excluded.
    /// The `created_at` in the result must come from the row that supplied
    /// `MIN(timeout_at)` (SQLite bare-column-with-MIN semantics).
    #[test]
    fn min_pending_ask_user_deadline_filters_and_picks_min_row() {
        let db_path = temp_db_path("ask-user-min-deadline");
        let db = SessionDB::open(&db_path).expect("open session db");
        let s1 = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create s1")
            .id;
        let s2 = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create s2")
            .id;
        let now = chrono::Utc::now().timestamp();
        {
            let conn = db.conn.lock().expect("lock connection");
            let insert = |rid: &str,
                          sid: &str,
                          status: &str,
                          timeout_at: Option<i64>,
                          created_offset_secs: i64| {
                conn.execute(
                    "INSERT INTO ask_user_questions
                        (request_id, session_id, payload, status, timeout_at, created_at)
                     VALUES (?1, ?2, '{}', ?3, ?4, datetime('now', ?5 || ' seconds'))",
                    rusqlite::params![rid, sid, status, timeout_at, created_offset_secs],
                )
                .expect("insert ask_user row");
            };
            // s1: two future deadlines → min row (and ITS created_at) wins.
            insert("r-later", &s1, "pending", Some(now + 600), -30);
            insert("r-min", &s1, "pending", Some(now + 120), -60);
            // s1: rows that must not participate in the deadline.
            insert("r-null", &s1, "pending", None, -10);
            insert("r-zero", &s1, "pending", Some(0), -10);
            insert("r-expired", &s1, "pending", Some(now - 5), -300);
            insert("r-answered", &s1, "answered", Some(now + 30), -10);
            // s2: nothing eligible → absent from the map entirely.
            insert("r-s2-null", &s2, "pending", None, -10);
        }

        let map = db
            .min_pending_ask_user_deadline_per_session()
            .expect("query min deadlines");
        let (deadline, created) = map.get(&s1).copied().expect("s1 present");
        assert_eq!(deadline, now + 120);
        // created_at belongs to r-min (~60s ago), not r-later (~30s ago).
        let created_age = now - created;
        assert!(
            (55..=65).contains(&created_age),
            "created_at should come from the min row (age {created_age}s)"
        );
        assert!(!map.contains_key(&s2), "no eligible rows → no entry");
    }

    #[test]
    fn session_sandbox_mode_round_trips() {
        let db_path = temp_db_path("session-sandbox-mode");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);
        let session = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create session");

        assert_eq!(
            db.get_session_sandbox_mode(&session.id)
                .expect("read default sandbox mode"),
            Some(crate::permission::SandboxMode::Off)
        );

        db.update_session_sandbox_mode(&session.id, crate::permission::SandboxMode::Workspace)
            .expect("update sandbox mode");

        assert_eq!(
            db.get_session_sandbox_mode(&session.id)
                .expect("read updated sandbox mode"),
            Some(crate::permission::SandboxMode::Workspace)
        );
        assert_eq!(
            db.get_session(&session.id)
                .expect("get session")
                .expect("session exists")
                .sandbox_mode,
            crate::permission::SandboxMode::Workspace
        );

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn session_execution_mode_round_trips() {
        let db_path = temp_db_path("session-execution-mode");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);
        let session = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create session");

        assert_eq!(
            db.get_session_execution_mode(&session.id)
                .expect("read default execution mode"),
            Some(crate::execution_mode::ExecutionMode::Off)
        );

        db.update_session_execution_mode(&session.id, crate::execution_mode::ExecutionMode::Deep)
            .expect("update execution mode");

        assert_eq!(
            db.get_session_execution_mode(&session.id)
                .expect("read updated execution mode"),
            Some(crate::execution_mode::ExecutionMode::Deep)
        );
        assert_eq!(
            db.get_session(&session.id)
                .expect("get session")
                .expect("session exists")
                .execution_mode,
            crate::execution_mode::ExecutionMode::Deep
        );

        assert_eq!(
            db.get_session_workflow_mode(&session.id)
                .expect("read default workflow mode"),
            Some(crate::workflow_mode::WorkflowMode::Off)
        );

        db.update_session_workflow_mode(&session.id, crate::workflow_mode::WorkflowMode::Ultracode)
            .expect("update workflow mode");

        assert_eq!(
            db.get_session_workflow_mode(&session.id)
                .expect("read updated workflow mode"),
            Some(crate::workflow_mode::WorkflowMode::Ultracode)
        );
        assert_eq!(
            db.get_session(&session.id)
                .expect("get session")
                .expect("session exists")
                .workflow_mode,
            crate::workflow_mode::WorkflowMode::Ultracode
        );

        assert!(db
            .update_session_execution_mode(
                "missing-session",
                crate::execution_mode::ExecutionMode::Deep,
            )
            .expect_err("missing session execution mode update should fail")
            .to_string()
            .contains("Session not found"));
        assert!(
            db.update_session_workflow_mode(
                "missing-session",
                crate::workflow_mode::WorkflowMode::On,
            )
            .expect_err("missing session workflow mode update should fail")
            .to_string()
            .contains("Session not found")
        );

        let incognito_session = db
            .create_session_with_project(crate::agent_loader::DEFAULT_AGENT_ID, None, Some(true))
            .expect("create incognito session");
        assert!(db
            .update_session_workflow_mode(
                &incognito_session.id,
                crate::workflow_mode::WorkflowMode::On,
            )
            .expect_err("incognito workflow mode enable should fail")
            .to_string()
            .contains("incognito session"));
        db.update_session_workflow_mode(
            &incognito_session.id,
            crate::workflow_mode::WorkflowMode::Off,
        )
        .expect("turning workflow mode off remains allowed for incognito");

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn sessions_table_includes_incognito_column() {
        let db_path = temp_db_path("session-incognito-schema");
        let db = SessionDB::open(&db_path).expect("open session db");
        let conn = db.conn.lock().expect("lock connection");

        let mut stmt = conn
            .prepare("PRAGMA table_info(sessions)")
            .expect("prepare table info");
        let columns: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .expect("query table info")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect columns");

        assert!(
            columns.iter().any(|c| c == "incognito"),
            "expected incognito column in sessions table, got {:?}",
            columns
        );

        drop(stmt);
        drop(conn);
        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn list_recent_regular_chats_filters_regular_sessions_before_limit() {
        let db_path = temp_db_path("session-recent-regular");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let regular_old = db.create_session("ha-main").expect("regular old");
        let regular_new = db.create_session("ha-main").expect("regular new");
        let cron = db.create_session("ha-main").expect("cron session");
        db.mark_session_cron(&cron.id).expect("mark cron");
        let subagent = db
            .create_session_full("ha-main", Some(&regular_new.id), None, false)
            .expect("subagent session");
        let knowledge = db.create_session("ha-main").expect("knowledge session");
        db.set_session_kind(&knowledge.id, SessionKind::Knowledge)
            .expect("mark knowledge");
        let incognito = db
            .create_session_full("ha-main", None, None, true)
            .expect("incognito session");
        let channel = db.create_session("ha-main").expect("channel session");
        {
            let conn = db.conn.lock().expect("lock connection");
            conn.execute(
                "INSERT INTO channel_conversations
                    (channel_id, account_id, chat_id, session_id, chat_type, source, created_at, updated_at)
                 VALUES
                    ('slack', 'acct', 'chat', ?1, 'dm', 'inbound', '2026-05-01T00:00:00Z', '2026-05-01T00:00:00Z')",
                rusqlite::params![channel.id],
            )
            .expect("insert channel conversation");
        }

        set_session_updated_at(&db, &regular_old.id, "2026-05-01T00:00:00Z");
        set_session_updated_at(&db, &regular_new.id, "2026-05-02T00:00:00Z");
        set_session_updated_at(&db, &cron.id, "2026-05-10T00:00:00Z");
        set_session_updated_at(&db, &subagent.id, "2026-05-11T00:00:00Z");
        set_session_updated_at(&db, &knowledge.id, "2026-05-12T00:00:00Z");
        set_session_updated_at(&db, &incognito.id, "2026-05-13T00:00:00Z");
        set_session_updated_at(&db, &channel.id, "2026-05-14T00:00:00Z");

        let (sessions, total) = db
            .list_recent_regular_chats(5)
            .expect("list recent regular chats");

        assert_eq!(total, 2);
        assert_eq!(
            sessions.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec![regular_new.id.as_str(), regular_old.id.as_str()]
        );

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn session_mention_candidates_filter_and_dedupe_before_limit() {
        let db_path = temp_db_path("session-mention-candidates");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let chatty = db.create_session("ha-main").expect("chatty regular");
        db.update_session_title(&chatty.id, "Chatty deployment")
            .expect("set chatty title");
        for idx in 0..40 {
            let message = format!("alpha repeated {idx}");
            db.append_message(&chatty.id, &NewMessage::user(&message))
                .expect("append repeated match");
        }

        let other = db.create_session("ha-main").expect("other regular");
        db.update_session_title(&other.id, "Other deployment")
            .expect("set other title");
        db.append_message(&other.id, &NewMessage::user("alpha once"))
            .expect("append other match");

        let channel = db.create_session("ha-main").expect("channel session");
        db.append_message(&channel.id, &NewMessage::user("alpha channel"))
            .expect("append channel match");
        {
            let conn = db.conn.lock().expect("lock connection");
            let now = chrono::Utc::now().to_rfc3339();
            conn.execute(
                "INSERT INTO channel_conversations
                    (channel_id, account_id, chat_id, session_id, chat_type, source, created_at, updated_at)
                 VALUES
                    ('slack', 'acct', 'chat', ?1, 'dm', 'inbound', ?2, ?2)",
                rusqlite::params![channel.id, now],
            )
            .expect("insert channel conversation");
        }
        set_session_updated_at(&db, &chatty.id, "2026-05-01T00:00:00Z");
        set_session_updated_at(&db, &other.id, "2026-05-02T00:00:00Z");
        set_session_updated_at(&db, &channel.id, "2026-05-03T00:00:00Z");

        let imported = db.create_session("ha-main").expect("imported session");
        db.update_session_title(&imported.id, "alpha imported")
            .expect("set imported title");
        db.append_message(&imported.id, &NewMessage::user("alpha imported"))
            .expect("append imported message");
        {
            let conn = db.conn.lock().expect("lock connection");
            conn.execute(
                "INSERT INTO session_import_sources
                 (provider, source_id, session_id, content_hash, imported_at)
                 VALUES ('codex', 'mention-source', ?1, 'hash', ?2)",
                rusqlite::params![imported.id, chrono::Utc::now().to_rfc3339()],
            )
            .expect("mark imported");
        }
        set_session_updated_at(&db, &imported.id, "2026-05-04T00:00:00Z");

        let recent = db
            .list_session_mention_candidates("", Some(&other.id), 1)
            .expect("list recent mention candidates");
        assert_eq!(
            recent
                .iter()
                .map(|session| session.id.as_str())
                .collect::<Vec<_>>(),
            vec![chatty.id.as_str()]
        );

        let searched = db
            .list_session_mention_candidates("alpha", None, 2)
            .expect("search mention candidates");
        let searched_ids = searched
            .iter()
            .map(|session| session.id.as_str())
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(searched_ids.len(), 2, "got {searched_ids:?}");
        assert!(searched_ids.contains(chatty.id.as_str()));
        assert!(searched_ids.contains(other.id.as_str()));
        assert!(!searched_ids.contains(channel.id.as_str()));
        assert!(!searched_ids.contains(imported.id.as_str()));

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn list_recent_regular_chats_for_project_is_scoped_and_user_facing() {
        let db_path = temp_db_path("session-recent-project-regular");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let older = db.create_session("ha-main").expect("older project chat");
        let newer = db.create_session("ha-main").expect("newer project chat");
        let other_project = db.create_session("ha-main").expect("other project chat");
        let subagent = db
            .create_session_full("ha-main", Some(&newer.id), None, false)
            .expect("project subagent");
        let incognito = db
            .create_session_full("ha-main", None, None, true)
            .expect("project incognito");

        for session_id in [&older.id, &newer.id, &subagent.id, &incognito.id] {
            db.set_session_project(session_id, Some("project-a"))
                .expect("bind project-a");
        }
        db.set_session_project(&other_project.id, Some("project-b"))
            .expect("bind project-b");

        set_session_updated_at(&db, &older.id, "2026-05-01T00:00:00Z");
        set_session_updated_at(&db, &newer.id, "2026-05-02T00:00:00Z");
        set_session_updated_at(&db, &other_project.id, "2026-05-03T00:00:00Z");
        set_session_updated_at(&db, &subagent.id, "2026-05-04T00:00:00Z");
        set_session_updated_at(&db, &incognito.id, "2026-05-05T00:00:00Z");

        let (sessions, total) = db
            .list_recent_regular_chats_for_project("project-a", 5)
            .expect("list project chats");

        assert_eq!(total, 2);
        assert_eq!(
            sessions.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec![newer.id.as_str(), older.id.as_str()]
        );

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn imported_session_cannot_be_assigned_to_project_or_enter_coding_scope() {
        let temp = tempfile::tempdir().expect("tempdir");
        let db = SessionDB::open_ephemeral_for_test(&temp.path().join("sessions.db"))
            .expect("open test db");
        ensure_channel_conversations_table(&db);
        let imported = db.create_session("ha-main").expect("imported session");
        let live = db.create_session("ha-main").expect("live session");
        db.set_session_project(&live.id, Some("project-a"))
            .expect("assign live session");
        db.with_conn_for_test(|conn| {
            conn.execute(
                "INSERT INTO session_import_sources
                 (provider, source_id, session_id, content_hash, imported_at)
                 VALUES ('codex', 'project-source', ?1, 'hash', '2026-01-01T00:00:00Z')",
                params![imported.id],
            )?;
            Ok(())
        })
        .expect("mark imported session");

        assert!(db
            .set_session_project(&imported.id, Some("project-a"))
            .expect_err("imported session cannot join a project")
            .to_string()
            .contains("read-only"));
        assert_eq!(
            db.get_session(&imported.id)
                .expect("read imported session")
                .expect("imported session exists")
                .project_id,
            None
        );

        // An earlier version may already have assigned a project before the guard existed.
        db.with_conn_for_test(|conn| {
            conn.execute(
                "UPDATE sessions SET project_id = 'project-a' WHERE id = ?1",
                params![imported.id],
            )?;
            Ok(())
        })
        .expect("simulate prior project assignment");
        let scope = db
            .resolve_coding_report_scope(&live.id, None)
            .expect("live coding scope");
        assert_eq!(scope.session_ids, vec![live.id]);
        assert!(db
            .resolve_coding_report_scope(&imported.id, None)
            .err()
            .expect("imported session cannot start coding report")
            .to_string()
            .contains("read-only"));
    }

    #[test]
    fn search_messages_regular_filter_excludes_non_regular_sessions() {
        let db_path = temp_db_path("session-search-regular-filter");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let regular = db.create_session("ha-main").expect("regular session");
        let cron = db.create_session("ha-main").expect("cron session");
        db.mark_session_cron(&cron.id).expect("mark cron");
        let subagent = db
            .create_session_full("ha-main", Some(&regular.id), None, false)
            .expect("subagent session");
        let knowledge = db.create_session("ha-main").expect("knowledge session");
        db.set_session_kind(&knowledge.id, SessionKind::Knowledge)
            .expect("mark knowledge");
        let channel = db.create_session("ha-main").expect("channel session");
        {
            let conn = db.conn.lock().expect("lock connection");
            let now = chrono::Utc::now().to_rfc3339();
            conn.execute(
                "INSERT INTO channel_conversations
                    (channel_id, account_id, chat_id, session_id, chat_type, source, created_at, updated_at)
                 VALUES
                    ('slack', 'acct', 'chat', ?1, 'dm', 'inbound', ?2, ?2)",
                rusqlite::params![channel.id, now],
            )
            .expect("insert channel conversation");
        }

        for sid in [
            &regular.id,
            &cron.id,
            &subagent.id,
            &knowledge.id,
            &channel.id,
        ] {
            db.append_message(sid, &NewMessage::user("regular-filter-needle"))
                .expect("append message");
        }

        let results = db
            .search_messages(
                "regular-filter-needle",
                None,
                None,
                Some(&[SessionTypeFilter::Regular]),
                20,
            )
            .expect("search");
        let session_ids: std::collections::HashSet<_> =
            results.iter().map(|hit| hit.session_id.as_str()).collect();

        assert_eq!(session_ids.len(), 1, "got hits from {:?}", session_ids);
        assert!(session_ids.contains(regular.id.as_str()));

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn search_messages_global_matches_session_titles() {
        let db_path = temp_db_path("session-search-title");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let regular = db.create_session("ha-main").expect("regular session");
        db.update_session_title(&regular.id, "Roadmap Draft")
            .expect("set title");
        db.append_message(&regular.id, &NewMessage::user("body without the query"))
            .expect("append message");

        let incognito = db
            .create_session_full("ha-main", None, None, true)
            .expect("incognito session");
        db.update_session_title(&incognito.id, "Roadmap Private")
            .expect("set incognito title");
        db.append_message(&incognito.id, &NewMessage::user("body without the query"))
            .expect("append incognito message");

        let knowledge = db.create_session("ha-main").expect("knowledge session");
        db.set_session_kind(&knowledge.id, SessionKind::Knowledge)
            .expect("mark knowledge");
        db.update_session_title(&knowledge.id, "Roadmap Knowledge")
            .expect("set knowledge title");
        db.append_message(&knowledge.id, &NewMessage::user("body without the query"))
            .expect("append knowledge message");

        let results = db
            .search_messages(
                "Roadmap",
                None,
                None,
                Some(&[SessionTypeFilter::Regular]),
                20,
            )
            .expect("search");

        assert_eq!(results.len(), 1, "got hits from {:?}", results);
        let hit = &results[0];
        assert_eq!(hit.session_id, regular.id);
        assert_eq!(hit.match_kind, SEARCH_MATCH_KIND_TITLE);
        assert!(hit.content_snippet.contains('\u{0002}'));

        let scoped = db
            .search_messages("Roadmap", None, Some(&regular.id), None, 20)
            .expect("scoped search");
        assert!(
            scoped.is_empty(),
            "in-session search should stay message-only: {:?}",
            scoped
        );

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn search_message_content_excludes_title_hits_without_starving_messages() {
        let db_path = temp_db_path("session-search-message-only");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        for idx in 0..3 {
            let title_only = db.create_session("ha-main").expect("title-only session");
            db.update_session_title(&title_only.id, &format!("Roadmap Title {}", idx))
                .expect("set title");
            db.append_message(&title_only.id, &NewMessage::user("body without the query"))
                .expect("append title-only message");
        }

        let message_match = db.create_session("ha-main").expect("message session");
        db.update_session_title(&message_match.id, "Unrelated title")
            .expect("set title");
        db.append_message(
            &message_match.id,
            &NewMessage::user("Roadmap in the message body"),
        )
        .expect("append matching message");

        let results = db
            .search_message_content(
                "Roadmap",
                None,
                None,
                Some(&[SessionTypeFilter::Regular]),
                1,
            )
            .expect("search");

        assert_eq!(results.len(), 1, "got hits from {:?}", results);
        let hit = &results[0];
        assert_eq!(hit.session_id, message_match.id);
        assert_eq!(hit.match_kind, SEARCH_MATCH_KIND_MESSAGE);
        assert_ne!(hit.message_id, 0);

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn search_messages_uses_trigram_body_substring() {
        let db_path = temp_db_path("session-search-substring");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let session = db.create_session("ha-main").expect("session");
        db.append_message(
            &session.id,
            &NewMessage::user("tokenized-prefix-xxalphabeta-suffix"),
        )
        .expect("append message");

        let results = db
            .search_messages("alpha", None, None, Some(&[SessionTypeFilter::Regular]), 20)
            .expect("search");

        assert_eq!(results.len(), 1, "got hits from {:?}", results);
        let hit = &results[0];
        assert_eq!(hit.session_id, session.id);
        assert_eq!(hit.match_kind, SEARCH_MATCH_KIND_MESSAGE);
        assert!(hit.content_snippet.contains('\u{0002}'));

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn unread_count_excludes_cron_sessions() {
        // §3 regression: cron runs persist assistant rows with source="cron"
        // (previously "channel", which silently rode the `!= 'channel'` unread
        // suppressor). Unread suppression for cron is now keyed on `s.is_cron = 0`
        // in the SESSION_META_SELECT subquery, independent of the source string —
        // a cron session must never accrue an unread badge while a regular
        // session still does.
        let db_path = temp_db_path("session-unread-excludes-cron");
        let db = SessionDB::open(&db_path).expect("open session db");
        // SESSION_META_SELECT LEFT JOINs channel_conversations (owned by ChannelDB);
        // create it so `get_session` can hydrate the unread subquery.
        ensure_channel_conversations_table(&db);

        let regular = db.create_session("ha-main").expect("regular session");
        db.append_message(
            &regular.id,
            &NewMessage::assistant("regular reply")
                .with_source(crate::chat_engine::ChatSource::Desktop),
        )
        .expect("append regular assistant");
        db.append_message(
            &regular.id,
            &NewMessage::assistant("regular follow-up")
                .with_source(crate::chat_engine::ChatSource::Desktop),
        )
        .expect("append second regular assistant");

        let cron = db.create_session("ha-main").expect("cron session");
        db.mark_session_cron(&cron.id).expect("mark cron");
        db.append_message(
            &cron.id,
            &NewMessage::assistant("cron output").with_source(crate::chat_engine::ChatSource::Cron),
        )
        .expect("append cron assistant");

        let regular_meta = db
            .get_session(&regular.id)
            .expect("get regular")
            .expect("regular exists");
        let cron_meta = db
            .get_session(&cron.id)
            .expect("get cron")
            .expect("cron exists");

        assert_eq!(
            regular_meta.unread_count, 1,
            "multiple assistant replies still represent one unread conversation"
        );
        assert_eq!(
            cron_meta.unread_count, 0,
            "cron output must never accrue an unread badge"
        );

        let _ = std::fs::remove_file(&db_path);
    }

    /// §3 regression: the per-session `unread_count` subquery excludes sub-agent
    /// child sessions (`parent_session_id IS NULL`) so a backend consumer that
    /// reads the field directly can't leak sub-agent internals as user unread.
    /// The IM split is carried by the separate `channel_unread_count` column:
    /// a `source = 'channel'` assistant reply lands there, never in the regular
    /// desktop `unread_count`.
    #[test]
    fn unread_count_excludes_subagent_and_splits_channel() {
        use crate::chat_engine::ChatSource;

        let db_path = temp_db_path("session-unread-subagent-channel");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        // Regular desktop reply → desktop unread, no IM unread.
        let regular = db.create_session("ha-main").expect("regular session");
        db.append_message(
            &regular.id,
            &NewMessage::assistant("desktop reply").with_source(ChatSource::Desktop),
        )
        .expect("append regular");

        // Channel-source reply → IM unread only.
        let channel = db.create_session("ha-main").expect("channel session");
        db.append_message(
            &channel.id,
            &NewMessage::assistant("im reply").with_source(ChatSource::Channel),
        )
        .expect("append channel");
        {
            let conn = db.conn.lock().expect("lock channel attach");
            conn.execute(
                "INSERT INTO channel_conversations (
                    channel_id, account_id, chat_id, session_id, created_at, updated_at
                 ) VALUES ('telegram', 'account', 'chat', ?1, '', '')",
                rusqlite::params![channel.id],
            )
            .expect("attach channel session");
        }

        // Sub-agent child session (desktop source) → excluded from BOTH counts.
        let sub = db
            .create_session_with_parent("ha-main", Some(&regular.id))
            .expect("subagent session");
        db.append_message(
            &sub.id,
            &NewMessage::assistant("subagent reply").with_source(ChatSource::Desktop),
        )
        .expect("append subagent");

        let regular_meta = db
            .get_session(&regular.id)
            .unwrap()
            .expect("regular exists");
        let channel_meta = db
            .get_session(&channel.id)
            .unwrap()
            .expect("channel exists");
        let sub_meta = db.get_session(&sub.id).unwrap().expect("subagent exists");

        assert_eq!(
            regular_meta.unread_count, 1,
            "desktop reply → desktop unread"
        );
        assert_eq!(
            regular_meta.channel_unread_count, 0,
            "desktop reply is not IM unread"
        );
        assert_eq!(
            channel_meta.unread_count, 0,
            "channel-source reply must not count as desktop unread"
        );
        assert_eq!(
            channel_meta.channel_unread_count, 1,
            "channel-source reply counts as IM unread"
        );
        assert_eq!(
            sub_meta.unread_count, 0,
            "sub-agent session is excluded from desktop unread"
        );
        assert_eq!(
            sub_meta.channel_unread_count, 0,
            "sub-agent session is excluded from IM unread too"
        );

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn regular_unread_aggregate_and_mark_all_share_the_same_scope() {
        use crate::chat_engine::ChatSource;

        let db_path = temp_db_path("regular-unread-scope");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);
        ensure_projects_table(&db);
        {
            let conn = db.conn.lock().expect("lock projects");
            conn.execute(
                "INSERT INTO projects (id, updated_at, archived, sort_order)
                 VALUES ('project-a', 0, 0, 10)",
                [],
            )
            .expect("insert project");
        }

        let regular = db.create_session("ha-main").expect("regular session");
        db.append_message(
            &regular.id,
            &NewMessage::assistant("first reply").with_source(ChatSource::Desktop),
        )
        .expect("append first regular reply");
        db.append_message(
            &regular.id,
            &NewMessage::assistant("second reply").with_source(ChatSource::Desktop),
        )
        .expect("append second regular reply");

        let project = db
            .create_session_with_project("ha-main", Some("project-a"), None)
            .expect("project session");
        db.append_message(
            &project.id,
            &NewMessage::assistant("project reply").with_source(ChatSource::Desktop),
        )
        .expect("append project reply");

        let scheduled = db
            .create_session_with_project_and_origin(
                "ha-main",
                None,
                None,
                &SessionOrigin {
                    kind: "cron".into(),
                    id: "scheduled-job".into(),
                    label: "Scheduled job".into(),
                },
            )
            .expect("ordinary scheduled session");
        db.append_message(
            &scheduled.id,
            &NewMessage::assistant("scheduled reply").with_source(ChatSource::Cron),
        )
        .expect("append scheduled reply");
        set_session_updated_at(&db, &regular.id, "2026-01-01T00:00:00Z");
        set_session_updated_at(&db, &project.id, "2026-01-02T00:00:00Z");

        let cron = db.create_session("ha-main").expect("cron session");
        db.mark_session_cron(&cron.id).expect("mark cron");
        db.append_message(
            &cron.id,
            &NewMessage::assistant("cron reply").with_source(ChatSource::Cron),
        )
        .expect("append cron reply");
        db.append_message(
            &cron.id,
            &NewMessage::assistant("cron follow-up").with_source(ChatSource::Cron),
        )
        .expect("append second cron reply");

        let knowledge = db.create_session("ha-main").expect("knowledge session");
        db.set_session_kind(&knowledge.id, SessionKind::Knowledge)
            .expect("set knowledge kind");
        db.append_message(
            &knowledge.id,
            &NewMessage::assistant("knowledge reply").with_source(ChatSource::Desktop),
        )
        .expect("append knowledge reply");

        let child = db
            .create_session_with_parent("ha-main", Some(&regular.id))
            .expect("subagent session");
        db.append_message(
            &child.id,
            &NewMessage::assistant("subagent reply").with_source(ChatSource::Desktop),
        )
        .expect("append subagent reply");

        let incognito = db
            .create_session_with_project("ha-main", None, Some(true))
            .expect("incognito session");
        db.append_message(
            &incognito.id,
            &NewMessage::assistant("private reply").with_source(ChatSource::Desktop),
        )
        .expect("append incognito reply");

        let channel = db.create_session("ha-main").expect("channel session");
        db.append_message(
            &channel.id,
            &NewMessage::assistant("channel reply").with_source(ChatSource::Channel),
        )
        .expect("append channel reply");
        {
            let conn = db.conn.lock().expect("lock channel attach");
            conn.execute(
                "INSERT INTO channel_conversations (
                    channel_id, account_id, chat_id, session_id, created_at, updated_at
                 ) VALUES ('telegram', 'account', 'chat', ?1, '', '')",
                rusqlite::params![channel.id],
            )
            .expect("attach channel session");
        }

        assert_eq!(
            db.regular_unread_total(None).expect("regular unread total"),
            3,
            "ordinary Scheduled sessions remain regular conversations"
        );
        assert_eq!(
            db.regular_unread_total(Some(&project.id))
                .expect("active-excluded total"),
            2,
            "the active conversation is excluded from every display aggregate"
        );
        let target = db
            .next_regular_unread_session(None)
            .expect("next unread query")
            .expect("unread target");
        assert_eq!(target.session_id, project.id);
        assert_eq!(target.project_id.as_deref(), Some("project-a"));
        assert!(!target.pinned);
        assert_eq!(target.list_offset, 0);
        assert_eq!(
            db.cron_unread_total().expect("cron unread total"),
            2,
            "legacy and ordinary Scheduled sessions each count once"
        );

        db.mark_all_sessions_read().expect("mark regular all read");
        assert_eq!(db.regular_unread_total(None).unwrap(), 0);
        assert_eq!(
            db.cron_unread_total().unwrap(),
            1,
            "regular mark-all clears the ordinary Scheduled watermark, not legacy Cron"
        );

        db.append_message(
            &scheduled.id,
            &NewMessage::assistant("scheduled again").with_source(ChatSource::Cron),
        )
        .expect("append another scheduled reply");
        assert_eq!(db.cron_unread_total().unwrap(), 2);
        db.set_session_archived(&scheduled.id, true)
            .expect("archive scheduled session");
        assert_eq!(
            db.cron_unread_total().unwrap(),
            1,
            "archive hides the ordinary Session from the Scheduled projection"
        );
        db.set_session_archived(&scheduled.id, false)
            .expect("restore scheduled session");
        db.set_session_pinned(&scheduled.id, true)
            .expect("pin scheduled session");
        assert_eq!(
            db.cron_unread_total().unwrap(),
            1,
            "restore does not invent unread state after archive advanced the watermark"
        );
        db.append_message(
            &scheduled.id,
            &NewMessage::assistant("scheduled after restore").with_source(ChatSource::Cron),
        )
        .expect("append scheduled reply after restore");
        assert_eq!(
            db.cron_unread_total().unwrap(),
            2,
            "pin keeps a restored Session in the Scheduled unread projection"
        );
        db.mark_all_cron_sessions_read()
            .expect("mark all Scheduled read");
        assert_eq!(db.cron_unread_total().unwrap(), 0);
        assert_eq!(
            db.regular_unread_total(None).unwrap(),
            0,
            "Scheduled mark-all advances the ordinary Session watermark too"
        );
        let channel_meta = db
            .get_session(&channel.id)
            .unwrap()
            .expect("channel session exists");
        assert_eq!(
            channel_meta.channel_unread_count, 1,
            "regular mark-all must not clear IM"
        );

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn unread_target_matches_sidebar_group_order_and_reports_exact_offset() {
        use crate::chat_engine::ChatSource;

        let db_path = temp_db_path("unread-sidebar-order");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);
        ensure_projects_table(&db);
        {
            let conn = db.conn.lock().expect("lock projects");
            conn.execute_batch(
                "INSERT INTO projects (id, updated_at, archived, sort_order)
                     VALUES ('project-first', 20, 0, 10);
                 INSERT INTO projects (id, updated_at, archived, sort_order)
                     VALUES ('project-second', 10, 0, 20);",
            )
            .expect("insert projects");
        }

        let read_pin = db
            .create_session_with_project("ha-main", Some("project-first"), None)
            .expect("read pinned project session");
        db.set_session_pinned(&read_pin.id, true)
            .expect("pin read session");

        // Pinned rows from every ownership domain render in one shared group.
        let channel_pin = db
            .create_session_with_project("ha-main", Some("project-first"), None)
            .expect("pinned project channel");
        db.set_session_pinned(&channel_pin.id, true)
            .expect("pin channel session");
        {
            let conn = db.conn.lock().expect("attach project channel");
            conn.execute(
                "INSERT INTO channel_conversations (
                    channel_id, account_id, chat_id, session_id, created_at, updated_at
                 ) VALUES ('telegram', 'account', 'project-chat', ?1, '', '')",
                rusqlite::params![channel_pin.id],
            )
            .expect("attach project channel session");
        }

        let child_pin = db
            .create_session_with_parent("ha-main", Some(&read_pin.id))
            .expect("pinned project child");
        {
            let conn = db.conn.lock().expect("assign child project");
            conn.execute(
                "UPDATE sessions SET project_id = 'project-first' WHERE id = ?1",
                rusqlite::params![child_pin.id],
            )
            .expect("assign child to project");
        }
        db.set_session_pinned(&child_pin.id, true)
            .expect("pin child session");

        let first_project_unread = db
            .create_session_with_project("ha-main", Some("project-first"), None)
            .expect("first project unread");
        db.append_message(
            &first_project_unread.id,
            &NewMessage::assistant("first project reply").with_source(ChatSource::Desktop),
        )
        .expect("append first project reply");

        let second_project_unread = db
            .create_session_with_project("ha-main", Some("project-second"), None)
            .expect("second project unread");
        db.append_message(
            &second_project_unread.id,
            &NewMessage::assistant("second project reply").with_source(ChatSource::Desktop),
        )
        .expect("append second project reply");

        let unassigned_unread = db.create_session("ha-main").expect("unassigned unread");
        db.set_session_pinned(&unassigned_unread.id, true)
            .expect("pin unassigned");
        db.append_message(
            &unassigned_unread.id,
            &NewMessage::assistant("unassigned reply").with_source(ChatSource::Desktop),
        )
        .expect("append unassigned reply");

        let target = db
            .next_regular_unread_session(None)
            .expect("locate unread")
            .expect("target");
        assert_eq!(target.session_id, unassigned_unread.id);
        assert!(target.pinned);
        let (visible_pinned_rows, _) = db
            .list_sessions_paged_for_sidebar(
                None,
                super::ProjectFilter::All,
                super::ParentSessionFilter::All,
                None,
                None,
                None,
                super::PinnedSessionFilter::Pinned,
            )
            .expect("list pinned sidebar rows");
        let pinned_visual_position = visible_pinned_rows
            .iter()
            .position(|session| session.id == target.session_id)
            .expect("target visible in pinned list") as u32;
        assert_eq!(target.list_offset, pinned_visual_position);

        db.mark_session_read(&unassigned_unread.id)
            .expect("mark pinned target read");
        let target = db
            .next_regular_unread_session(None)
            .expect("locate project unread")
            .expect("project target");
        assert_eq!(target.session_id, first_project_unread.id);
        assert_eq!(target.project_id.as_deref(), Some("project-first"));
        assert!(!target.pinned);
        let (visible_project_rows, _) = db
            .list_sessions_paged_for_sidebar(
                None,
                super::ProjectFilter::InProject("project-first"),
                super::ParentSessionFilter::All,
                None,
                None,
                None,
                super::PinnedSessionFilter::Unpinned,
            )
            .expect("list project sidebar rows");
        let visual_position = visible_project_rows
            .iter()
            .position(|session| session.id == target.session_id)
            .expect("target visible in project list") as u32;
        assert_eq!(
            target.list_offset, visual_position,
            "every visible project row must occupy the same offset as the list endpoint"
        );
        assert_eq!(target.list_offset, 0);

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn unread_target_offset_counts_visible_unassigned_channel_rows() {
        use crate::chat_engine::ChatSource;

        let db_path = temp_db_path("unread-unassigned-channel-offset");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);
        ensure_projects_table(&db);

        let channel_pin = db.create_session("ha-main").expect("channel session");
        db.set_session_pinned(&channel_pin.id, true)
            .expect("pin channel session");
        {
            let conn = db.conn.lock().expect("attach channel");
            conn.execute(
                "INSERT INTO channel_conversations (
                    channel_id, account_id, chat_id, session_id, created_at, updated_at
                 ) VALUES ('telegram', 'account', 'chat', ?1, '', '')",
                rusqlite::params![channel_pin.id],
            )
            .expect("attach channel session");
        }

        let unread = db.create_session("ha-main").expect("unread session");
        db.append_message(
            &unread.id,
            &NewMessage::assistant("reply").with_source(ChatSource::Desktop),
        )
        .expect("append unread reply");

        let target = db
            .next_regular_unread_session(None)
            .expect("locate unread")
            .expect("target");
        let (visible_rows, _) = db
            .list_sessions_paged_for_sidebar(
                None,
                super::ProjectFilter::Unassigned,
                super::ParentSessionFilter::Root,
                None,
                None,
                None,
                super::PinnedSessionFilter::Unpinned,
            )
            .expect("list unassigned sidebar rows");
        let visual_position = visible_rows
            .iter()
            .position(|session| session.id == target.session_id)
            .expect("target visible in flat list") as u32;

        assert_eq!(target.session_id, unread.id);
        assert!(!target.pinned);
        assert_eq!(target.list_offset, visual_position);
        assert_eq!(target.list_offset, 0);

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn mark_session_read_through_never_clears_unrendered_messages() {
        use crate::chat_engine::ChatSource;

        let db_path = temp_db_path("session-read-through");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let session = db.create_session("ha-main").expect("regular session");
        let first = db
            .append_message(
                &session.id,
                &NewMessage::assistant("rendered reply").with_source(ChatSource::Desktop),
            )
            .expect("append rendered reply");
        db.append_message(
            &session.id,
            &NewMessage::assistant("not rendered yet").with_source(ChatSource::Desktop),
        )
        .expect("append unseen reply");

        db.mark_session_read_through(&session.id, Some(first))
            .expect("mark rendered prefix read");
        assert_eq!(
            db.get_session(&session.id)
                .unwrap()
                .expect("session exists")
                .unread_count,
            1,
            "a newer unrendered assistant row must remain unread"
        );

        db.mark_session_read_through(&session.id, Some(first.saturating_sub(1)))
            .expect("ignore stale watermark");
        let watermark: i64 = db
            .conn
            .lock()
            .expect("lock session")
            .query_row(
                "SELECT last_read_message_id FROM sessions WHERE id = ?1",
                rusqlite::params![session.id],
                |row| row.get(0),
            )
            .expect("read watermark");
        assert_eq!(
            watermark, first,
            "stale clients must not move the watermark backwards"
        );

        db.mark_session_read(&session.id).expect("mark all read");
        assert_eq!(
            db.get_session(&session.id)
                .unwrap()
                .expect("session exists")
                .unread_count,
            0
        );

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn fork_session_copies_transcript_to_message_boundary_as_regular_read_session() {
        let db_path = temp_db_path("session-fork-boundary");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let source = db.create_session("ha-main").expect("source session");
        db.update_session_title_with_source(
            &source.id,
            "Original task",
            crate::session_title::TITLE_SOURCE_LLM,
        )
        .expect("title");
        db.append_message(&source.id, &NewMessage::user("first prompt"))
            .expect("append user");
        let boundary = db
            .append_message(&source.id, &NewMessage::assistant("first answer"))
            .expect("append assistant");
        db.append_message(&source.id, &NewMessage::user("second prompt"))
            .expect("append later user");

        let forked = db
            .fork_session(&source.id, Some(boundary))
            .expect("fork session");

        assert_ne!(forked.id, source.id);
        // Title dedup: source already holds "Original task" → fork gets a sequence.
        assert_eq!(forked.title.as_deref(), Some("Original task (1)"));
        assert_eq!(
            forked.forked_from_session_id.as_deref(),
            Some(source.id.as_str())
        );
        assert_eq!(forked.forked_from_message_id, Some(boundary));
        assert_eq!(
            forked.forked_from_session_title.as_deref(),
            Some("Original task")
        );
        assert!(forked.parent_session_id.is_none());
        assert_eq!(forked.message_count, 2);
        assert_eq!(forked.unread_count, 0, "copied history starts as read");

        let forked_messages = db
            .load_session_messages(&forked.id)
            .expect("load forked messages");
        assert_eq!(forked_messages.len(), 2);
        assert_eq!(forked_messages[0].content, "first prompt");
        assert_eq!(forked_messages[1].content, "first answer");

        let original_messages = db
            .load_session_messages(&source.id)
            .expect("load original messages");
        assert_eq!(
            original_messages.len(),
            3,
            "source transcript stays untouched"
        );

        let (visible, _) = db
            .list_sessions_paged_for_sidebar(
                None,
                super::ProjectFilter::All,
                super::ParentSessionFilter::All,
                None,
                None,
                None,
                super::PinnedSessionFilter::All,
            )
            .expect("list sessions");
        assert!(
            visible.iter().any(|session| session.id == forked.id),
            "forked session must remain a first-class sidebar session"
        );

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn edit_resend_atomically_replaces_turn_and_restores_exact_base_context() {
        let db_path = temp_db_path("session-edit-rewind");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let session = db.create_session("ha-main").expect("session");
        db.append_message(&session.id, &NewMessage::user("earlier prompt"))
            .expect("append earlier user");
        // Deliberately end on a user item: provider adapters merge the next
        // prompt into this item, so stripping the final top-level user would
        // incorrectly discard "earlier prompt". The run's exact base context
        // is the safe rewind boundary.
        let pre_turn_context =
            serde_json::json!([{"role": "user", "content": "earlier prompt"}]).to_string();
        db.save_context(&session.id, &pre_turn_context)
            .expect("save pre-turn context");

        let user_message_id = db
            .append_message(&session.id, &NewMessage::user("edit this prompt"))
            .expect("append edited user");
        let turn_id = "edit-rewind-turn";
        db.create_chat_turn_with_id(
            turn_id,
            &session.id,
            crate::chat_engine::ChatSource::Desktop.as_str(),
            None,
            Some(user_message_id),
        )
        .expect("create turn");
        let run_id = "4f189f25-9a54-41c3-b2f3-2fd3311ae50f";
        let registration = db
            .create_stream_run(&CreateStreamRun {
                run_id: run_id.to_string(),
                session_id: session.id.clone(),
                source: crate::chat_engine::ChatSource::Desktop.as_str().to_string(),
                stream_id: None,
                turn_id: Some(turn_id.to_string()),
                provider_shape: Some("openai_responses".to_string()),
            })
            .expect("create stream run");
        db.begin_stream_attempt(run_id, 1, Some("provider"), Some("model"), None)
            .expect("begin stream attempt");
        let snapshot_name = format!(
            "context-snapshot-run_{}-resource_ref_{}",
            uuid::Uuid::parse_str(run_id).expect("run UUID").simple(),
            uuid::Uuid::new_v4().simple()
        );
        db.register_typed_resource_snapshots(
            run_id,
            &session.id,
            std::slice::from_ref(&snapshot_name),
        )
        .expect("register typed snapshot owner");
        let checkpoint = serde_json::json!([
            {"role": "user", "content": "earlier prompt\n\nexpanded provider prompt"}
        ])
        .to_string();
        let checkpoint_revision = db
            .checkpoint_stream_context(
                run_id,
                1,
                registration.context_revision,
                &checkpoint,
                0,
                crate::session::Tier3RecoveryCommit::Unchanged,
            )
            .expect("checkpoint user boundary");
        let final_context = serde_json::json!([
            {"role": "user", "content": "earlier prompt\n\nexpanded provider prompt"},
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "discarded answer"}]}
        ])
        .to_string();
        db.commit_assistant_turn(&CommitAssistantTurn {
            run_id: Some(run_id.to_string()),
            attempt_no: 1,
            session_id: session.id.clone(),
            assistant: NewMessage::assistant("discarded answer")
                .with_source(crate::chat_engine::ChatSource::Desktop),
            trailing_placeholder_id: None,
            context_json: final_context,
            expected_context_revision: checkpoint_revision,
            turn_id: Some(turn_id.to_string()),
            usage: None,
            final_seq: 0,
            tier3_recovery: crate::session::Tier3RecoveryCommit::Unchanged,
            request_plan: crate::session::RequestPlanCommit::None,
        })
        .expect("commit assistant turn");
        db.append_message(&session.id, &NewMessage::event("discarded trailing event"))
            .expect("append trailing event");

        // Edit-resend enters the durable FIFO as a fresh direct turn: the shell
        // settles the previous turn and reserves an admission before replacing
        // the message, and the replacement consumes it in the same transaction.
        db.finish_chat_turn_once(
            turn_id,
            crate::session::ChatTurnStatus::Completed,
            None,
            None,
            None,
        )
        .expect("settle the replaced turn");
        let _admission = db
            .reserve_direct_turn_admission(
                &session.id,
                "replacement-turn",
                crate::session::QueuedTurnMessageSource::Desktop,
                None,
            )
            .expect("reserve direct admission")
            .expect("direct admission granted");

        let replacement_id = db
            .replace_last_user_message_for_edit(
                &session.id,
                user_message_id,
                &NewMessage::user("replacement prompt")
                    .with_source(crate::chat_engine::ChatSource::Desktop),
                "replacement-turn",
                crate::chat_engine::ChatSource::Desktop.as_str(),
                Some(crate::pet::ChatUiSurface::MainChat),
                None,
                None,
                None,
            )
            .expect("replace latest turn");
        let remaining = db
            .load_session_messages(&session.id)
            .expect("load remaining messages");
        assert_eq!(
            remaining
                .iter()
                .map(|message| message.content.as_str())
                .collect::<Vec<_>>(),
            vec!["earlier prompt", "replacement prompt"]
        );
        assert_eq!(
            remaining.last().map(|message| message.id),
            Some(replacement_id)
        );
        assert_eq!(
            db.load_context(&session.id)
                .expect("load context")
                .as_deref(),
            Some(pre_turn_context.as_str())
        );
        assert!(db.get_chat_turn(turn_id).expect("load turn").is_none());
        let replacement_turn = db
            .get_chat_turn("replacement-turn")
            .expect("load replacement turn")
            .expect("replacement turn exists");
        assert_eq!(replacement_turn.user_message_id, Some(replacement_id));
        assert_eq!(replacement_turn.status, ChatTurnStatus::Running);
        assert_eq!(
            replacement_turn.ui_surface,
            Some(crate::pet::ChatUiSurface::MainChat)
        );
        assert!(db
            .latest_stream_run(&session.id)
            .expect("load latest stream run")
            .is_none());
        let pending_snapshot_cleanup = db
            .pending_typed_resource_snapshot_cleanups(10)
            .expect("edit cleanup ledger");
        assert_eq!(pending_snapshot_cleanup.len(), 1);
        assert_eq!(pending_snapshot_cleanup[0].run_id, run_id);
        assert_eq!(pending_snapshot_cleanup[0].snapshot_name, snapshot_name);

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn edit_resend_rejects_non_latest_user_message_without_mutation() {
        let db_path = temp_db_path("session-edit-rewind-not-latest");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);
        let session = db.create_session("ha-main").expect("session");
        let first = db
            .append_message(&session.id, &NewMessage::user("first"))
            .expect("first user");
        db.append_message(&session.id, &NewMessage::user("second"))
            .expect("second user");

        // Hold a valid admission so the rejection below proves the not-latest
        // guard, not the FIFO fence in front of it.
        let _admission = db
            .reserve_direct_turn_admission(
                &session.id,
                "replacement-turn",
                crate::session::QueuedTurnMessageSource::Desktop,
                None,
            )
            .expect("reserve direct admission")
            .expect("direct admission granted");

        let error = db
            .replace_last_user_message_for_edit(
                &session.id,
                first,
                &NewMessage::user("replacement"),
                "replacement-turn",
                crate::chat_engine::ChatSource::Desktop.as_str(),
                None,
                None,
                None,
                None,
            )
            .expect_err("older user message must be rejected");
        assert!(error.to_string().contains("latest user message"));
        assert_eq!(
            db.load_session_messages(&session.id)
                .expect("messages remain")
                .len(),
            2
        );

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn edit_resend_rolls_back_old_branch_when_replacement_insert_fails() {
        let db_path = temp_db_path("session-edit-resend-rollback");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let session = db.create_session("ha-main").expect("session");
        let user_id = db
            .append_message(&session.id, &NewMessage::user("original prompt"))
            .expect("append user");
        let assistant_id = db
            .append_message(&session.id, &NewMessage::assistant("original answer"))
            .expect("append assistant");
        db.create_chat_turn_with_id(
            "original-turn",
            &session.id,
            crate::chat_engine::ChatSource::Desktop.as_str(),
            None,
            Some(user_id),
        )
        .expect("create original turn");
        db.finish_chat_turn_once(
            "original-turn",
            ChatTurnStatus::Completed,
            None,
            None,
            Some(assistant_id),
        )
        .expect("finish original turn");

        let other = db.create_session("ha-main").expect("other session");
        db.create_chat_turn_with_id(
            "duplicate-replacement-turn",
            &other.id,
            crate::chat_engine::ChatSource::Desktop.as_str(),
            None,
            None,
        )
        .expect("create conflicting turn id");

        db.replace_last_user_message_for_edit(
            &session.id,
            user_id,
            &NewMessage::user("replacement prompt"),
            "duplicate-replacement-turn",
            crate::chat_engine::ChatSource::Desktop.as_str(),
            None,
            None,
            None,
            None,
        )
        .expect_err("duplicate turn id must fail the transaction");

        let messages = db
            .load_session_messages(&session.id)
            .expect("load original transcript");
        assert_eq!(
            messages
                .iter()
                .map(|message| message.content.as_str())
                .collect::<Vec<_>>(),
            vec!["original prompt", "original answer"]
        );
        assert!(db
            .get_chat_turn("original-turn")
            .expect("load original turn")
            .is_some());

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn fork_session_before_user_message_excludes_prompt_and_allows_empty_history() {
        let db_path = temp_db_path("session-fork-before-user");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let source = db.create_session("ha-main").expect("source session");
        db.update_session_title_with_source(
            &source.id,
            "Original task",
            crate::session_title::TITLE_SOURCE_LLM,
        )
        .expect("title");
        let first_user = db
            .append_message(&source.id, &NewMessage::user("first prompt"))
            .expect("append first user");
        let first_answer = db
            .append_message(&source.id, &NewMessage::assistant("first answer"))
            .expect("append first answer");
        let second_user = db
            .append_message(&source.id, &NewMessage::user("second prompt"))
            .expect("append second user");

        let from_second = db
            .fork_session_before_message(&source.id, second_user)
            .expect("fork before second prompt");
        let copied = db
            .load_session_messages(&from_second.id)
            .expect("load forked messages");
        assert_eq!(
            copied
                .iter()
                .map(|message| message.content.as_str())
                .collect::<Vec<_>>(),
            vec!["first prompt", "first answer"]
        );
        assert_eq!(from_second.forked_from_message_id, Some(first_answer));

        let from_first = db
            .fork_session_before_message(&source.id, first_user)
            .expect("fork before first prompt");
        assert_eq!(from_first.message_count, 0);
        assert_eq!(from_first.forked_from_message_id, None);
        assert!(db
            .load_session_messages(&from_first.id)
            .expect("load empty fork")
            .is_empty());

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn fork_session_before_user_message_returns_new_session_owned_draft_attachments() {
        let db_path = temp_db_path("session-fork-user-draft-attachments");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let source = db.create_session("ha-main").expect("source session");
        let source_dir = crate::paths::attachments_dir(&source.id).expect("source attachments dir");
        std::fs::create_dir_all(&source_dir).expect("create source attachments dir");
        let source_path = source_dir.join("prompt-image.png");
        std::fs::write(&source_path, b"png bytes").expect("write source attachment");

        let mut prompt = NewMessage::user("");
        prompt.attachments_meta = Some(
            serde_json::json!([{
                "name": "prompt-image.png",
                "mime_type": "image/png",
                "size": 9,
                "path": source_path,
                "source": "upload"
            }])
            .to_string(),
        );
        let prompt_id = db
            .append_message(&source.id, &prompt)
            .expect("append attachment-only prompt");

        let forked = db
            .fork_session_before_message_with_draft(&source.id, prompt_id)
            .expect("fork before attachment prompt");
        assert_eq!(forked.session.message_count, 0);
        let draft_meta: serde_json::Value = serde_json::from_str(
            forked
                .draft_attachments_meta
                .as_deref()
                .expect("fork draft attachment metadata"),
        )
        .expect("parse fork draft metadata");
        let forked_path = std::path::PathBuf::from(
            draft_meta[0]["path"]
                .as_str()
                .expect("forked draft attachment path"),
        );
        let forked_dir =
            crate::paths::attachments_dir(&forked.session.id).expect("fork attachments dir");
        assert!(forked_path.starts_with(&forked_dir));
        assert_eq!(
            std::fs::read(&forked_path).expect("read forked draft attachment"),
            b"png bytes"
        );

        db.delete_session(&source.id)
            .expect("delete source session");
        assert!(
            forked_path.exists(),
            "fork draft must not depend on source files"
        );
        db.delete_session(&forked.session.id)
            .expect("delete fork session");
        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn fork_session_normalizes_orphaned_assistant_rows_to_recovered() {
        let db_path = temp_db_path("session-fork-orphaned-status");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let source = db.create_session("ha-main").expect("source session");
        db.append_message(&source.id, &NewMessage::user("prompt"))
            .expect("append user");
        let mut interrupted = NewMessage::assistant("partial answer");
        interrupted.stream_status = Some("orphaned".to_string());
        let boundary = db
            .append_message(&source.id, &interrupted)
            .expect("append interrupted assistant");

        let forked = db
            .fork_session(&source.id, Some(boundary))
            .expect("fork interrupted assistant");
        let messages = db
            .load_session_messages(&forked.id)
            .expect("load fork messages");
        assert_eq!(
            messages
                .last()
                .and_then(|message| message.stream_status.as_deref()),
            Some("recovered")
        );

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn sidebar_pagination_filters_project_parent_and_pin_before_limit() {
        let db_path = temp_db_path("sidebar-filtered-pagination");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let root = db.create_session("agent-a").expect("root session");
        let child = db
            .create_session_with_parent("agent-a", Some(&root.id))
            .expect("child session");
        let pinned_root = db.create_session("agent-a").expect("pinned root session");
        db.set_session_pinned(&pinned_root.id, true)
            .expect("pin root session");
        for _ in 0..3 {
            db.create_session_with_project("agent-a", Some("project-a"), None)
                .expect("project session");
        }

        let (roots, root_total) = db
            .list_sessions_paged_for_sidebar(
                Some("agent-a"),
                super::ProjectFilter::Unassigned,
                super::ParentSessionFilter::Root,
                Some(1),
                Some(0),
                None,
                super::PinnedSessionFilter::All,
            )
            .expect("list root sidebar sessions");
        assert_eq!(root_total, 2);
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].id, pinned_root.id);

        let (children, child_total) = db
            .list_sessions_paged_for_sidebar(
                Some("agent-a"),
                super::ProjectFilter::Unassigned,
                super::ParentSessionFilter::Child,
                Some(1),
                Some(0),
                None,
                super::PinnedSessionFilter::All,
            )
            .expect("list child sidebar sessions");
        assert_eq!(child_total, 1);
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].id, child.id);

        let (unpinned_roots, unpinned_root_total) = db
            .list_sessions_paged_for_sidebar(
                Some("agent-a"),
                super::ProjectFilter::Unassigned,
                super::ParentSessionFilter::Root,
                Some(1),
                Some(0),
                None,
                super::PinnedSessionFilter::Unpinned,
            )
            .expect("list unpinned root sidebar sessions");
        assert_eq!(unpinned_root_total, 1);
        assert_eq!(unpinned_roots[0].id, root.id);

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn fork_session_rejects_incognito_source() {
        let db_path = temp_db_path("session-fork-incognito");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let source = db
            .create_session_with_project("ha-main", None, Some(true))
            .expect("incognito session");
        db.append_message(&source.id, &NewMessage::user("private prompt"))
            .expect("append user");

        let err = db
            .fork_session(&source.id, None)
            .expect_err("incognito fork should fail");
        assert!(
            err.to_string().contains("incognito"),
            "unexpected error: {err}"
        );

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn side_chat_memory_history_excludes_snapshots_after_compaction_and_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let db = SessionDB::open_ephemeral_for_test(&path).unwrap();
        ensure_channel_conversations_table(&db);
        let source = db.create_session("ha-main").unwrap();
        db.append_message(&source.id, &NewMessage::user("parent-only fact"))
            .unwrap();
        let side = db.create_side_chat(&source.id).unwrap();
        assert!(db.context_supports_memory_flush(&source.id).unwrap());
        assert!(db.context_supports_memory_flush(&side.id).unwrap());
        db.with_conn_for_test(|conn| {
            conn.execute(
                "UPDATE sessions SET side_snapshot_context_version = 0 WHERE id = ?1",
                [&side.id],
            )?;
            Ok(())
        })
        .unwrap();
        assert!(!db.context_supports_memory_flush(&side.id).unwrap());
        assert_eq!(
            db.load_side_chat_memory_history(&source.id, 6).unwrap(),
            None
        );
        assert_eq!(
            db.load_side_chat_memory_history(&side.id, 64).unwrap(),
            Some(vec![])
        );
        for i in 0..8 {
            db.append_message(&side.id, &NewMessage::user(&format!("own question {i}")))
                .unwrap();
            db.append_message(&side.id, &NewMessage::assistant(&format!("own answer {i}")))
                .unwrap();
        }
        db.append_message(&side.id, &NewMessage::event("/status"))
            .unwrap();
        db.save_context(
            &side.id,
            r#"[{"role":"user","content":"[Previous conversation summary] parent-only fact"}]"#,
        )
        .unwrap();
        drop(db);
        let db = SessionDB::open_ephemeral_for_test(&path).unwrap();
        let idle = db
            .load_side_chat_memory_history(&side.id, 6)
            .unwrap()
            .unwrap();
        assert_eq!(idle.len(), 6);
        assert_eq!(idle[0]["content"], "own question 5");
        assert_eq!(idle[5]["content"], "own answer 7");
        let compact = db
            .load_side_chat_memory_history(&side.id, 64)
            .unwrap()
            .unwrap();
        assert_eq!(compact.len(), 16);
        assert!(!serde_json::to_string(&compact)
            .unwrap()
            .contains("parent-only"));
        assert!(db.load_side_chat_memory_history("deleted", 6).is_err());
    }

    #[test]
    fn side_chat_is_parent_scoped_and_hidden_from_regular_lists() {
        let db_path = temp_db_path("session-side-chat-scope");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let source = db.create_session("ha-main").expect("source session");
        db.update_session_temperature(&source.id, Some(0.42))
            .expect("set source temperature");
        db.append_message(&source.id, &NewMessage::user("stable question"))
            .expect("append user");
        db.append_message(&source.id, &NewMessage::assistant("stable answer"))
            .expect("append assistant");
        let source_context = serde_json::json!([
            {"role": "user", "content": "stable question"},
            {
                "role": "assistant",
                "content": [
                    {"type": "tool_use", "id": "tool-1", "name": "read_file"},
                    {"type": "text", "text": "stable answer"}
                ]
            }
        ])
        .to_string();
        db.save_context(&source.id, &source_context)
            .expect("save source provider context");
        let source_memory_policy = crate::session::SessionMemoryPolicy {
            use_memories: crate::session::SessionMemoryPolicyValue::Deny,
            contribute_to_memories: crate::session::SessionMemoryPolicyValue::Deny,
        };
        db.set_memory_policy(&source.id, source_memory_policy)
            .expect("restrict source memory policy");
        let source_awareness = r#"{"enabled":false,"mode":"structured","maxSessions":2}"#;
        db.set_session_awareness_config_json(&source.id, Some(source_awareness))
            .expect("set source awareness override");

        let side = db.create_side_chat(&source.id).expect("create side chat");
        assert_eq!(side.kind, SessionKind::Side);
        assert_eq!(side.temperature, Some(0.42));
        assert!(side.runtime_defaults_initialized);
        let side_history: Vec<serde_json::Value> =
            serde_json::from_str(&db.load_context(&side.id).unwrap().unwrap()).unwrap();
        assert!(side_history
            .iter()
            .all(crate::context_compact::is_side_snapshot));
        assert_eq!(
            crate::context_compact::prepare_messages_for_api(&side_history),
            serde_json::from_str::<Vec<serde_json::Value>>(&source_context).unwrap()
        );
        assert_eq!(
            db.get_memory_policy(&side.id)
                .expect("load side memory policy"),
            source_memory_policy
        );
        assert_eq!(
            db.get_session_awareness_config_json(&side.id)
                .expect("load side awareness override")
                .as_deref(),
            Some(source_awareness)
        );
        assert_eq!(
            side.forked_from_session_id.as_deref(),
            Some(source.id.as_str())
        );
        let copied = db
            .load_session_messages(&side.id)
            .expect("load side messages");
        assert_eq!(copied.len(), 2);
        db.append_message(&side.id, &NewMessage::user("side-only question"))
            .expect("append side-only message");
        let side_title =
            crate::session::ensure_first_message_title(&db, &side.id, "side-only question", None)
                .expect("set title from first side-only message");
        assert_eq!(side_title.as_deref(), Some("side-only question"));
        let titled_side = db
            .get_session(&side.id)
            .expect("get titled side chat")
            .expect("side chat exists");
        assert_eq!(
            titled_side.title_source,
            crate::session_title::TITLE_SOURCE_FIRST_MESSAGE
        );
        let analytics_flags = {
            let conn = db.conn.lock().expect("lock");
            let mut stmt = conn
                .prepare(
                    "SELECT is_side_snapshot FROM messages
                     WHERE session_id = ?1 ORDER BY id ASC",
                )
                .expect("prepare analytics flags");
            stmt.query_map(params![side.id], |row| row.get::<_, i64>(0))
                .expect("query analytics flags")
                .collect::<std::result::Result<Vec<_>, _>>()
                .expect("collect analytics flags")
        };
        assert_eq!(analytics_flags, vec![1, 1, 0]);

        let scoped = db.list_side_chats(&source.id).expect("list side chats");
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].id, side.id);
        let regular = db.list_sessions(None).expect("list regular sessions");
        assert!(regular.iter().all(|session| session.id != side.id));

        {
            let conn = db.conn.lock().expect("lock");
            conn.execute(
                "INSERT INTO channel_conversations (
                    channel_id, account_id, chat_id, session_id, chat_type, created_at, updated_at
                 ) VALUES ('telegram', 'owner', 'chat-1', ?1, 'dm', 'now', 'now')",
                params![source.id],
            )
            .expect("bind source to channel");
        }
        assert!(db.create_side_chat(&source.id).is_err());

        let empty = db.create_session("ha-main").expect("empty source");
        let empty_side = db.create_side_chat(&empty.id).expect("empty side chat");
        assert_eq!(empty_side.kind, SessionKind::Side);

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn side_chat_workflow_mode_stays_off_including_legacy_rows() {
        use crate::workflow_mode::WorkflowMode;
        let dir = tempfile::tempdir().expect("temporary database directory");
        let db = SessionDB::open_ephemeral_for_test(&dir.path().join("sessions.db"))
            .expect("open session db");
        ensure_channel_conversations_table(&db);
        let source = db.create_session("ha-main").expect("source session");
        db.update_session_workflow_mode(&source.id, WorkflowMode::Ultracode)
            .expect("enable source workflow mode");
        let side = db.create_side_chat(&source.id).expect("create side chat");
        assert_eq!(side.workflow_mode, WorkflowMode::Off);
        assert!(db
            .update_session_workflow_mode(&side.id, WorkflowMode::On)
            .expect_err("side workflow mode must stay off")
            .to_string()
            .contains("side chat"));
        db.conn
            .lock()
            .expect("lock")
            .execute(
                "UPDATE sessions SET workflow_mode = 'on' WHERE id = ?1",
                params![side.id],
            )
            .expect("simulate legacy enabled side chat");
        assert_eq!(
            db.get_session_workflow_mode(&side.id).unwrap(),
            Some(WorkflowMode::Off)
        );
        assert_eq!(
            db.get_session_workflow_mode(&source.id).unwrap(),
            Some(WorkflowMode::Ultracode)
        );
        db.update_session_workflow_mode(&side.id, WorkflowMode::Off)
            .expect("allow clearing legacy mode");
    }

    #[test]
    fn side_chat_snapshots_source_capability_activations_independently() {
        let dir = tempfile::tempdir().expect("temporary database directory");
        let db = SessionDB::open_ephemeral_for_test(&dir.path().join("sessions.db"))
            .expect("open session db");
        ensure_channel_conversations_table(&db);
        let source = db.create_session("ha-main").expect("source session");
        let other = db.create_session("ha-main").expect("unrelated session");
        db.insert_skill_activations(&source.id, &["source-skill".into()])
            .expect("activate source skill");
        db.insert_tool_activations(&source.id, &["source-tool".into()])
            .expect("activate source tool");
        db.insert_skill_activations(&other.id, &["unrelated-skill".into()])
            .expect("activate unrelated skill");
        db.insert_tool_activations(&other.id, &["unrelated-tool".into()])
            .expect("activate unrelated tool");

        let side = db.create_side_chat(&source.id).expect("create side chat");
        assert_eq!(
            db.load_skill_activations(&side.id).expect("side skills"),
            vec!["source-skill"]
        );
        assert_eq!(
            db.load_tool_activations(&side.id).expect("side tools"),
            vec!["source-tool"]
        );

        // Neither later discoveries in the owner nor local changes in the side
        // session mutate the other conversation's capability ledger.
        db.insert_skill_activations(&source.id, &["later-source-skill".into()])
            .expect("activate later source skill");
        db.clear_tool_activations(&source.id)
            .expect("clear source tools");
        db.insert_tool_activations(&side.id, &["side-only-tool".into()])
            .expect("activate side tool");
        assert_eq!(
            db.load_skill_activations(&side.id)
                .expect("snapshot skills"),
            vec!["source-skill"]
        );
        let tools = db.load_tool_activations(&side.id).expect("snapshot tools");
        assert_eq!(tools.len(), 2);
        assert!(tools.iter().any(|name| name == "source-tool"));
        assert!(tools.iter().any(|name| name == "side-only-tool"));
        assert!(db
            .load_tool_activations(&source.id)
            .expect("independent owner tools")
            .is_empty());
    }

    #[test]
    fn side_chat_copies_only_source_knowledge_bindings_with_exact_access() {
        use crate::knowledge::{CreateKnowledgeBaseInput, KbAccess, KnowledgeRegistry};
        let dir = tempfile::tempdir().expect("temporary database directory");
        let db = std::sync::Arc::new(
            SessionDB::open_ephemeral_for_test(&dir.path().join("sessions.db"))
                .expect("open session db"),
        );
        ensure_channel_conversations_table(&db);
        let registry = KnowledgeRegistry::new(db.clone());
        registry.migrate().expect("initialize knowledge registry");
        let source = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("source session");
        let other = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("unrelated session");
        for (name, owner, access) in [
            ("Read reference", &source.id, KbAccess::Read),
            ("Writable notes", &source.id, KbAccess::Write),
            ("Unrelated notes", &other.id, KbAccess::Write),
        ] {
            let kb = registry
                .create(CreateKnowledgeBaseInput {
                    name: name.to_string(),
                    emoji: None,
                    root_dir: None,
                })
                .expect("create knowledge space");
            registry
                .attach_session(owner, &kb.id, access)
                .expect("attach knowledge space");
        }
        let side = db.create_side_chat(&source.id).expect("create side chat");
        let mut expected = registry
            .list_session_attachments(&source.id)
            .expect("source bindings");
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        let mut actual = registry
            .list_session_attachments(&side.id)
            .expect("side bindings");
        actual.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(actual, expected);
        assert_eq!(actual.len(), 2);
        registry
            .detach_session(&source.id, &expected[0].0)
            .expect("change source binding");
        assert_eq!(
            registry
                .list_session_attachments(&side.id)
                .expect("independent bindings")
                .len(),
            2
        );
    }

    #[test]
    fn deleting_source_cascades_active_and_archived_side_chats_only() {
        let db_path = temp_db_path("session-side-chat-owner-delete");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let source = db.create_session("ha-main").expect("source session");
        db.append_message(&source.id, &NewMessage::user("source prompt"))
            .expect("append source message");
        let ordinary_fork = db
            .fork_session(&source.id, None)
            .expect("create ordinary fork");
        let active_side = db.create_side_chat(&source.id).expect("create active side");
        let archived_side = db
            .create_side_chat(&source.id)
            .expect("create archived side");
        db.set_session_archived(&archived_side.id, true)
            .expect("archive side");
        db.append_message(&active_side.id, &NewMessage::user("side-only prompt"))
            .expect("append side message");

        db.delete_session(&source.id)
            .expect("delete source session");

        assert!(db.get_session(&source.id).expect("load source").is_none());
        assert!(db
            .get_session(&active_side.id)
            .expect("load active side")
            .is_none());
        assert!(db
            .get_session(&archived_side.id)
            .expect("load archived side")
            .is_none());
        assert!(db
            .get_session(&ordinary_fork.id)
            .expect("load ordinary fork")
            .is_some());
        assert!(db
            .load_session_messages(&active_side.id)
            .expect("load deleted side messages")
            .is_empty());

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn side_chat_excludes_the_active_turn_boundary() {
        let db_path = temp_db_path("session-side-chat-active-boundary");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let source = db.create_session("ha-main").expect("source session");
        db.append_message(&source.id, &NewMessage::user("settled question"))
            .expect("append settled user");
        let settled_assistant_id = db
            .append_message(&source.id, &NewMessage::assistant("settled answer"))
            .expect("append settled assistant");
        let active_user_id = db
            .append_message(&source.id, &NewMessage::user("currently running"))
            .expect("append active user");
        let settled_context = serde_json::json!([
            {"role": "user", "content": "settled question"},
            {"role": "assistant", "content": "settled answer"}
        ])
        .to_string();
        let in_flight_context = serde_json::json!([
            {"role": "user", "content": "settled question"},
            {"role": "assistant", "content": "settled answer"},
            {"role": "user", "content": "currently running"}
        ])
        .to_string();
        db.save_context(&source.id, &in_flight_context)
            .expect("save in-flight source context");
        {
            let conn = db.conn.lock().expect("lock");
            let now = chrono::Utc::now().to_rfc3339();
            conn.execute(
                "INSERT INTO chat_turns (
                    id, session_id, source, status, user_message_id, started_at, updated_at
                 ) VALUES (?1, ?2, 'desktop', 'running', ?3, ?4, ?4)",
                params!["turn-side-active", source.id, active_user_id, now],
            )
            .expect("insert active turn");
            conn.execute(
                "INSERT INTO chat_stream_runs (
                    run_id, session_id, source, turn_id, status, base_context_json, started_at
                 ) VALUES (?1, ?2, 'desktop', ?3, 'running', ?4, ?5)",
                params![
                    "run-side-active",
                    source.id,
                    "turn-side-active",
                    settled_context,
                    now
                ],
            )
            .expect("insert active stream boundary");
        }

        let side = db
            .create_side_chat(&source.id)
            .expect("create while main runs");
        let copied = db
            .load_session_messages(&side.id)
            .expect("load copied messages");
        assert_eq!(copied.len(), 2);
        assert_eq!(copied[0].content, "settled question");
        assert_eq!(copied[1].content, "settled answer");
        assert_eq!(side.forked_from_message_id, Some(settled_assistant_id));
        let side_history: Vec<serde_json::Value> =
            serde_json::from_str(&db.load_context(&side.id).unwrap().unwrap()).unwrap();
        assert!(side_history
            .iter()
            .all(crate::context_compact::is_side_snapshot));
        assert_eq!(
            crate::context_compact::prepare_messages_for_api(&side_history),
            serde_json::from_str::<Vec<serde_json::Value>>(&settled_context).unwrap()
        );

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn incognito_purge_cascades_owned_side_chats() {
        crate::session::design_hooks::ensure_test_stub();
        let db_path = temp_db_path("session-incognito-purge-side-chats");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let source = db.create_session("ha-main").expect("source session");
        db.append_message(&source.id, &NewMessage::user("source prompt"))
            .expect("append source message");
        let active_side = db.create_side_chat(&source.id).expect("create active side");
        let archived_side = db
            .create_side_chat(&source.id)
            .expect("create archived side");
        db.set_session_archived(&archived_side.id, true)
            .expect("archive side");
        db.append_message(&active_side.id, &NewMessage::user("private side prompt"))
            .expect("append side message");

        db.update_session_incognito(&source.id, true)
            .expect("enable incognito after side chat creation");
        assert!(db
            .purge_session_if_incognito(&source.id)
            .expect("purge incognito owner"));

        for deleted_id in [&source.id, &active_side.id, &archived_side.id] {
            assert!(db
                .get_session(deleted_id)
                .expect("load purged session")
                .is_none());
            assert!(db
                .load_session_messages(deleted_id)
                .expect("load purged messages")
                .is_empty());
        }

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn fork_session_copies_owned_attachments_and_survives_source_deletion() {
        let db_path = temp_db_path("session-fork-attachments");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let source = db.create_session("ha-main").expect("source session");
        let source_dir = crate::paths::attachments_dir(&source.id).expect("source attachments dir");
        std::fs::create_dir_all(&source_dir).expect("create source attachments dir");
        let upload_path = source_dir.join("uploaded-note.txt");
        let tool_path = source_dir.join("generated-report.txt");
        std::fs::write(&upload_path, b"uploaded content").expect("write upload");
        std::fs::write(&tool_path, b"generated content").expect("write tool output");

        let mut user = NewMessage::user("review these files");
        user.attachments_meta = Some(
            serde_json::json!({
                "goal_trigger": true,
                "user_attachments": [{
                    "name": "uploaded-note.txt",
                    "mime_type": "text/plain",
                    "size": 16,
                    "path": upload_path,
                    "source": "upload"
                }]
            })
            .to_string(),
        );
        db.append_message(&source.id, &user)
            .expect("append user attachment");

        let mut tool = NewMessage::tool(
            "call-fork-media",
            "send_attachment",
            r#"{"path":"generated-report.txt"}"#,
            "",
            None,
            false,
        );
        tool.attachments_meta =
            crate::session::build_tool_media_items_attachments_meta(&serde_json::json!([{
                "url": format!(
                    "/api/attachments/{}/generated-report.txt",
                    source.id
                ),
                "localPath": tool_path,
                "name": "generated-report.txt",
                "mimeType": "text/plain",
                "sizeBytes": 17,
                "kind": "file"
            }]));
        // `NewMessage::tool` models an in-flight engine row by default. This
        // fixture represents a settled tool result that is safe to fork.
        tool.stream_status = Some("completed".to_string());
        db.append_message(&source.id, &tool)
            .expect("append tool attachment");

        let forked = db
            .fork_session(&source.id, None)
            .expect("fork session with attachments");
        let forked_dir = crate::paths::attachments_dir(&forked.id).expect("forked attachments dir");
        let messages = db
            .load_session_messages(&forked.id)
            .expect("load forked messages");

        let user_meta: serde_json::Value = serde_json::from_str(
            messages[0]
                .attachments_meta
                .as_deref()
                .expect("forked user metadata"),
        )
        .expect("parse user metadata");
        let forked_upload_path = std::path::PathBuf::from(
            user_meta["user_attachments"][0]["path"]
                .as_str()
                .expect("forked upload path"),
        );
        assert!(forked_upload_path.starts_with(&forked_dir));

        let tool_meta: serde_json::Value = serde_json::from_str(
            messages[1]
                .attachments_meta
                .as_deref()
                .expect("forked tool metadata"),
        )
        .expect("parse tool metadata");
        let forked_tool_path = std::path::PathBuf::from(
            tool_meta["tool_media_items"][0]["localPath"]
                .as_str()
                .expect("forked tool path"),
        );
        assert!(forked_tool_path.starts_with(&forked_dir));
        assert_eq!(
            tool_meta["tool_media_items"][0]["url"].as_str(),
            Some(format!("/api/attachments/{}/generated-report.txt", forked.id).as_str())
        );

        db.delete_session(&source.id)
            .expect("delete source session");
        assert_eq!(
            std::fs::read(&forked_upload_path).expect("read copied upload"),
            b"uploaded content"
        );
        assert_eq!(
            std::fs::read(&forked_tool_path).expect("read copied tool output"),
            b"generated content"
        );

        db.delete_session(&forked.id)
            .expect("delete forked session");
        let _ = std::fs::remove_file(&db_path);
    }

    /// Forking a design-space thread keeps `kind='design'` and rebuilds the
    /// `design_chat_threads` anchor so the design tool still resolves the source
    /// project (regression: without the anchor the fork falls to a draft project).
    #[test]
    fn fork_session_on_design_thread_keeps_kind_and_rebuilds_anchor() {
        let db_path = temp_db_path("session-fork-design");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let project_id = "design-proj-1";
        let source = db
            .create_session_with_project("ha-main", Some(project_id), Some(false))
            .expect("design source session");
        db.set_session_kind(&source.id, SessionKind::Design)
            .expect("mark design");
        {
            let conn = db.conn.lock().expect("lock");
            conn.execute(
                "INSERT INTO design_chat_threads (session_id, project_id, created_at)
                 VALUES (?1, ?2, ?3)",
                rusqlite::params![source.id, project_id, 1_i64],
            )
            .expect("insert source anchor");
        }
        db.update_session_title_with_source(
            &source.id,
            "配色方案",
            crate::session_title::TITLE_SOURCE_LLM,
        )
        .expect("title");
        db.append_message(&source.id, &NewMessage::user("探索暖色方向"))
            .expect("append user");
        db.append_message(&source.id, &NewMessage::assistant("方案 A"))
            .expect("append assistant");

        let forked = db
            .fork_session(&source.id, None)
            .expect("fork design session");

        let forked_meta = db.get_session(&forked.id).unwrap().expect("forked exists");
        assert_eq!(
            forked_meta.kind,
            SessionKind::Design,
            "forked design thread stays kind='design'"
        );
        assert_eq!(
            forked.forked_from_session_id.as_deref(),
            Some(source.id.as_str()),
            "lineage recorded"
        );
        let anchor_pid: Option<String> = {
            let conn = db.conn.lock().expect("lock");
            conn.query_row(
                "SELECT project_id FROM design_chat_threads WHERE session_id = ?1",
                rusqlite::params![forked.id],
                |r| r.get(0),
            )
            .optional()
            .expect("query forked anchor")
        };
        assert_eq!(
            anchor_pid.as_deref(),
            Some(project_id),
            "forked design thread must rebuild its project anchor"
        );
        assert_eq!(
            forked.title.as_deref(),
            Some("配色方案 (1)"),
            "duplicate title gets a sequence suffix"
        );

        let _ = std::fs::remove_file(&db_path);
    }

    /// Forking a session no longer duplicates the title verbatim — it appends
    /// `(1)`/`(2)`/… and continues the series when forking an already-numbered one.
    #[test]
    fn fork_session_appends_sequence_to_duplicate_titles() {
        let db_path = temp_db_path("session-fork-title-seq");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let source = db.create_session("ha-main").expect("source session");
        db.update_session_title_with_source(
            &source.id,
            "配色方案",
            crate::session_title::TITLE_SOURCE_LLM,
        )
        .expect("title");
        db.append_message(&source.id, &NewMessage::user("hi"))
            .expect("append user");

        let f1 = db.fork_session(&source.id, None).expect("fork 1");
        assert_eq!(f1.title.as_deref(), Some("配色方案 (1)"));

        let f2 = db.fork_session(&source.id, None).expect("fork 2");
        assert_eq!(f2.title.as_deref(), Some("配色方案 (2)"));

        // Forking the already-numbered f1 continues the base series (no nesting).
        let f3 = db.fork_session(&f1.id, None).expect("fork 3");
        assert_eq!(f3.title.as_deref(), Some("配色方案 (3)"));

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn open_migrates_legacy_sessions_without_pinned_at() {
        let db_path = temp_db_path("session-legacy-no-pinned-at");
        let legacy_conn = Connection::open(&db_path).expect("open legacy db");
        legacy_conn
            .execute_batch(
                "CREATE TABLE sessions (
                    id TEXT PRIMARY KEY,
                    title TEXT,
                    agent_id TEXT NOT NULL DEFAULT 'ha-main',
                    provider_id TEXT,
                    provider_name TEXT,
                    model_id TEXT,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    context_json TEXT,
                    last_read_message_id INTEGER DEFAULT 0,
                    is_cron INTEGER NOT NULL DEFAULT 0,
                    parent_session_id TEXT
                );
                INSERT INTO sessions (id, title, agent_id, created_at, updated_at)
                VALUES ('legacy-session', 'Legacy', 'ha-main', '2026-05-23T00:00:00Z', '2026-05-23T00:00:00Z');",
            )
            .expect("create legacy schema");
        drop(legacy_conn);

        let db = SessionDB::open(&db_path).expect("open migrated session db");
        let conn = db.conn.lock().expect("lock connection");

        assert!(
            conn.prepare("SELECT pinned_at FROM sessions LIMIT 1")
                .is_ok(),
            "expected pinned_at column to be added before pinned index creation"
        );
        assert!(
            conn.prepare("SELECT archived_at FROM sessions LIMIT 1")
                .is_ok(),
            "expected archived_at column to be added before archived index creation"
        );
        assert!(
            conn.prepare("SELECT sandbox_mode FROM sessions LIMIT 1")
                .is_ok(),
            "expected sandbox_mode column to be added during migration"
        );
        assert!(
            conn.prepare("SELECT execution_mode FROM sessions LIMIT 1")
                .is_ok(),
            "expected execution_mode column to be added during migration"
        );
        assert!(
            conn.prepare("SELECT workflow_mode FROM sessions LIMIT 1")
                .is_ok(),
            "expected workflow_mode column to be added during migration"
        );
        assert!(
            conn.prepare(
                "SELECT forked_from_session_id, forked_from_message_id FROM sessions LIMIT 1"
            )
            .is_ok(),
            "expected session fork columns to be added before their index"
        );

        let mut stmt = conn
            .prepare("PRAGMA index_list(sessions)")
            .expect("prepare index list");
        let indexes: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .expect("query index list")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect indexes");
        assert!(
            indexes
                .iter()
                .any(|index| index == "idx_sessions_pinned_at"),
            "expected pinned_at index after migration, got {:?}",
            indexes
        );
        assert!(
            indexes
                .iter()
                .any(|index| index == "idx_sessions_archived_at"),
            "expected archived_at index after migration, got {:?}",
            indexes
        );
        assert!(
            indexes
                .iter()
                .any(|index| index == "idx_sessions_forked_from"),
            "expected fork lineage index after migration, got {:?}",
            indexes
        );

        drop(stmt);
        drop(conn);
        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn read_pool_is_readonly_and_sees_committed_writes() {
        let db_path = temp_db_path("session-read-pool");
        let db = SessionDB::open(&db_path).expect("open session db");
        let session = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create session");

        // read_conn must hand out READ_ONLY connections — a write fails.
        let probe = db
            .read_conn()
            .expect("read conn")
            .execute("CREATE TABLE __readpool_probe (x)", []);
        assert!(
            probe.is_err(),
            "read_conn must reject writes (read-only pool)"
        );

        // A committed write on the writer is visible to a subsequent read-pool
        // read (WAL gives readers the latest committed snapshot).
        let tool = crate::session::NewMessage::tool("call-rp", "noop", "{}", "", None, false);
        db.append_message(&session.id, &tool).expect("append");
        let msgs = db
            .load_session_messages(&session.id)
            .expect("read via pool");
        assert_eq!(msgs.len(), 1, "read pool must see the committed append");
    }

    #[test]
    fn orphaned_recovery_queue_only_tracks_unrecovered_current_turn_rows() {
        let db_path = temp_db_path("session-orphaned-recovered");
        let db = SessionDB::open(&db_path).expect("open session db");
        let session = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create session");

        db.append_message(&session.id, &crate::session::NewMessage::user("old turn"))
            .expect("append old user");
        let mut old_orphan = crate::session::NewMessage::text_block("old partial");
        old_orphan.stream_status = Some("orphaned".to_string());
        db.append_message(&session.id, &old_orphan)
            .expect("append old orphan");
        db.append_message(
            &session.id,
            &crate::session::NewMessage::user("current turn"),
        )
        .expect("append current user");

        assert!(
            db.sessions_with_orphaned_rows()
                .expect("list orphan sessions")
                .is_empty(),
            "orphaned rows before the latest user should not re-trigger startup finalize"
        );

        let mut current_orphan = crate::session::NewMessage::text_block("current partial");
        current_orphan.stream_status = Some("orphaned".to_string());
        db.append_message(&session.id, &current_orphan)
            .expect("append current orphan");

        assert_eq!(
            db.sessions_with_orphaned_rows()
                .expect("list orphan sessions"),
            vec![session.id.clone()]
        );
        assert_eq!(
            db.mark_current_turn_orphaned_rows_recovered(&session.id)
                .expect("mark recovered"),
            1
        );
        assert!(db
            .sessions_with_orphaned_rows()
            .expect("list orphan sessions after recover")
            .is_empty());

        let rows = db
            .load_current_turn_tail(&session.id)
            .expect("load current tail");
        assert_eq!(
            rows.iter()
                .find(|row| row.content == "current partial")
                .and_then(|row| row.stream_status.as_deref()),
            Some("recovered")
        );
        assert!(
            rows.iter().all(|row| row.content != "old partial"),
            "old-turn rows are outside load_current_turn_tail"
        );

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn current_turn_orphaned_has_later_event_detects_existing_finalize_notice() {
        let db_path = temp_db_path("session-orphaned-later-event");
        let db = SessionDB::open(&db_path).expect("open session db");
        let session = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create session");

        db.append_message(&session.id, &crate::session::NewMessage::user("hello"))
            .expect("append user");
        let mut orphan = crate::session::NewMessage::text_block("partial");
        orphan.stream_status = Some("orphaned".to_string());
        db.append_message(&session.id, &orphan)
            .expect("append orphan");

        let notice = "上次会话异常中断,已保留中断前的内容";
        assert!(!db
            .current_turn_orphaned_has_later_event(&session.id, notice)
            .expect("detect before event"));

        db.append_message(
            &session.id,
            &crate::session::NewMessage::error_event(notice),
        )
        .expect("append event");

        assert!(db
            .current_turn_orphaned_has_later_event(&session.id, notice)
            .expect("detect after event"));

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn tool_media_items_persist_in_attachments_meta() {
        let db_path = temp_db_path("session-tool-media-items");
        let db = SessionDB::open(&db_path).expect("open session db");
        let session = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create session");
        let tool = crate::session::NewMessage::tool(
            "call-media",
            "send_attachment",
            r#"{"path":"/Users/example/report.pdf"}"#,
            "",
            None,
            false,
        );
        db.append_message(&session.id, &tool)
            .expect("append tool row");

        let media_meta =
            crate::session::build_tool_media_items_attachments_meta(&serde_json::json!([{
                "url": "/api/attachments/session/report.pdf",
                "localPath": "/Users/example/.hope-agent/attachments/session/report.pdf",
                "name": "report.pdf",
                "mimeType": "application/pdf",
                "sizeBytes": 42,
                "kind": "file"
            }]))
            .expect("media attachments meta");

        db.update_tool_result_with_side_outputs(
            &session.id,
            "call-media",
            "Sent attachment \"report.pdf\" (42 B) to the user.",
            Some(12),
            false,
            None,
            Some(&media_meta),
        )
        .expect("update tool result");

        let (messages, _, _) = db
            .load_session_messages_latest(&session.id, 20)
            .expect("load messages");
        let tool_row = messages
            .iter()
            .find(|msg| msg.tool_call_id.as_deref() == Some("call-media"))
            .expect("tool row");
        assert_eq!(
            tool_row.tool_result.as_deref(),
            Some("Sent attachment \"report.pdf\" (42 B) to the user.")
        );
        let attachments_meta = tool_row
            .attachments_meta
            .as_deref()
            .expect("attachments meta");
        assert!(attachments_meta.contains("tool_media_items"));
        assert!(attachments_meta.contains("report.pdf"));

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn side_title_ignores_control_events_before_the_first_question() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db =
            SessionDB::open_ephemeral_for_test(&dir.path().join("sessions.db")).expect("open db");
        ensure_channel_conversations_table(&db);
        let source = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create source");
        db.append_message(&source.id, &NewMessage::user("parent question"))
            .expect("append source question");
        let side = db.create_side_chat(&source.id).expect("create side");
        for command in ["/help", "/status", "/usage"] {
            crate::slash_defs::append_slash_history_events(
                &db,
                &side.id,
                command,
                Some("command result"),
                crate::chat_engine::ChatSource::Desktop,
            )
            .expect("append side command");
            assert!(db.get_session(&side.id).unwrap().unwrap().title.is_none());
        }
        db.append_message(&side.id, &NewMessage::user("side question"))
            .expect("append real question");
        // Even a command racing the turn's fallback helper must use the
        // stored conversational message rather than its own display text.
        crate::slash_defs::append_slash_history_events(
            &db,
            &side.id,
            "/status",
            Some("status"),
            crate::chat_engine::ChatSource::Desktop,
        )
        .expect("append later command");
        assert_eq!(
            db.get_session(&side.id).unwrap().unwrap().title.as_deref(),
            Some("side question")
        );
        let regular = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create regular");
        crate::slash_defs::append_slash_history_events(
            &db,
            &regular.id,
            "/goal ship feature",
            None,
            crate::chat_engine::ChatSource::Desktop,
        )
        .expect("append regular command");
        assert_eq!(
            db.get_session(&regular.id)
                .unwrap()
                .unwrap()
                .title
                .as_deref(),
            Some("ship feature")
        );
    }

    #[test]
    fn title_source_roundtrip_and_guarded_update() {
        let db_path = temp_db_path("session-title-source");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let created = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create session");
        assert_eq!(
            created.title_source,
            crate::session_title::TITLE_SOURCE_MANUAL
        );

        let fallback = crate::session::ensure_first_message_title(
            &db,
            &created.id,
            "帮我分析这个 Rust 报错",
            None,
        )
        .expect("set first message title");
        assert_eq!(fallback.as_deref(), Some("帮我分析这个 Rust 报错"));

        let first = db
            .get_session(&created.id)
            .expect("get session")
            .expect("session exists");
        assert_eq!(
            first.title_source,
            crate::session_title::TITLE_SOURCE_FIRST_MESSAGE
        );

        db.update_session_title(&created.id, "帮我分析这个 Rust 报错")
            .expect("no-op rename");
        let unchanged = db
            .get_session(&created.id)
            .expect("get unchanged session")
            .expect("session exists");
        assert_eq!(
            unchanged.title_source,
            crate::session_title::TITLE_SOURCE_FIRST_MESSAGE,
            "an unchanged title must not become a manual rename"
        );

        let changed = db
            .update_session_title_if_source(
                &created.id,
                crate::session_title::TITLE_SOURCE_FIRST_MESSAGE,
                "Rust 报错分析",
                crate::session_title::TITLE_SOURCE_LLM,
            )
            .expect("guarded update");
        assert!(changed);

        db.update_session_title(&created.id, "Manual Title")
            .expect("manual rename");
        let blocked = db
            .update_session_title_if_source(
                &created.id,
                crate::session_title::TITLE_SOURCE_FIRST_MESSAGE,
                "Should Not Win",
                crate::session_title::TITLE_SOURCE_LLM,
            )
            .expect("guarded update after manual");
        assert!(!blocked);

        let loaded = db
            .get_session(&created.id)
            .expect("get session")
            .expect("session exists");
        assert_eq!(loaded.title.as_deref(), Some("Manual Title"));
        assert_eq!(
            loaded.title_source,
            crate::session_title::TITLE_SOURCE_MANUAL
        );

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn save_context_if_unchanged_rejects_stale_snapshot() {
        let db_path = temp_db_path("session-context-cas");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let created = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create session");

        db.save_context(&created.id, r#"["old"]"#)
            .expect("seed context");
        let saved = db
            .save_context_if_unchanged(&created.id, Some(r#"["old"]"#), r#"["compact"]"#)
            .expect("guarded save");
        assert!(saved);
        assert_eq!(
            db.load_context(&created.id)
                .expect("load context")
                .as_deref(),
            Some(r#"["compact"]"#)
        );

        db.save_context(&created.id, r#"["new turn"]"#)
            .expect("simulate concurrent turn");
        let stale = db
            .save_context_if_unchanged(&created.id, Some(r#"["compact"]"#), r#"["stale"]"#)
            .expect("stale save should not error");
        assert!(!stale);
        assert_eq!(
            db.load_context(&created.id)
                .expect("load context")
                .as_deref(),
            Some(r#"["new turn"]"#)
        );

        let missing = db
            .save_context_if_unchanged("missing-session", None, "[]")
            .expect("missing row should not error");
        assert!(!missing);

        let empty = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create session without context");
        let initial = db
            .save_context_if_unchanged(&empty.id, None, r#"["initial"]"#)
            .expect("initial guarded save");
        assert!(initial);
        assert_eq!(
            db.load_context(&empty.id).expect("load context").as_deref(),
            Some(r#"["initial"]"#)
        );
        let unexpected_null = db
            .save_context_if_unchanged(&empty.id, None, r#"["overwrite"]"#)
            .expect("non-null context should not match null expectation");
        assert!(!unexpected_null);
        assert_eq!(
            db.load_context(&empty.id).expect("load context").as_deref(),
            Some(r#"["initial"]"#)
        );

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn create_and_update_session_roundtrip_incognito() {
        let db_path = temp_db_path("session-incognito-roundtrip");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let created = db
            .create_session_with_project(crate::agent_loader::DEFAULT_AGENT_ID, None, Some(true))
            .expect("create session");
        assert!(
            created.incognito,
            "created meta should reflect incognito=true"
        );

        let loaded = db
            .get_session(&created.id)
            .expect("get session")
            .expect("session exists");
        assert!(
            loaded.incognito,
            "stored session should persist incognito=true"
        );

        db.update_session_incognito(&created.id, false)
            .expect("update session incognito");
        let updated = db
            .get_session(&created.id)
            .expect("get updated session")
            .expect("updated session exists");
        assert!(
            !updated.incognito,
            "updated session should persist incognito=false"
        );

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn update_session_incognito_rejects_durable_control_plane_state() {
        let db_path = temp_db_path("session-incognito-durable-control-plane");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let workflow_mode_session = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create workflow mode session");
        db.update_session_workflow_mode(
            &workflow_mode_session.id,
            crate::workflow_mode::WorkflowMode::On,
        )
        .expect("enable workflow mode");
        assert!(db
            .update_session_incognito(&workflow_mode_session.id, true)
            .expect_err("workflow mode session should not become incognito")
            .to_string()
            .contains("Workflow Mode"));

        let goal_session = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create goal session");
        db.create_goal(crate::goal::CreateGoalInput {
            session_id: goal_session.id.clone(),
            objective: "Ship durable goal".to_string(),
            completion_criteria: "Evidence is linked".to_string(),
            domain: None,
            workflow_template_id: None,
            workflow_template_version: None,
            workflow_task_type: None,
            budget_token_limit: None,
            budget_time_limit_secs: None,
            budget_turn_limit: None,
        })
        .expect("create goal");
        assert!(db
            .update_session_incognito(&goal_session.id, true)
            .expect_err("open goal session should not become incognito")
            .to_string()
            .contains("open Goal"));

        let workflow_run_session = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create workflow run session");
        db.create_workflow_run(crate::workflow::CreateWorkflowRunInput {
            session_id: workflow_run_session.id.clone(),
            kind: "general.workflow".to_string(),
            execution_mode: "guarded".to_string(),
            script_source: "export default async function main(workflow) { await workflow.finish({ summary: 'done' }); }".to_string(),
            budget: serde_json::json!({}),
            parent_run_id: None,
            origin: None,
            goal_id: None,
            goal_criterion_id: None,
            worktree_id: None,
        })
        .expect("create workflow run");
        assert!(db
            .update_session_incognito(&workflow_run_session.id, true)
            .expect_err("workflow run session should not become incognito")
            .to_string()
            .contains("workflow run"));

        assert!(db
            .update_session_incognito("missing-session", false)
            .expect_err("missing session incognito update should fail")
            .to_string()
            .contains("Session not found"));

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn create_session_in_project_binds_and_coerces_incognito() {
        // Backs the lazy project-session flow: the first message's `chat`
        // command auto-creates the session with `project_id`. Verify the binding
        // persists and that a requested incognito is coerced off (project +
        // incognito are mutually exclusive — the single source of that rule).
        let db_path = temp_db_path("session-project-incognito-coerce");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let created = db
            .create_session_with_project(
                crate::agent_loader::DEFAULT_AGENT_ID,
                Some("proj-123"),
                Some(true),
            )
            .expect("create project session");
        assert_eq!(
            created.project_id.as_deref(),
            Some("proj-123"),
            "returned meta should carry the project binding"
        );
        assert!(
            !created.incognito,
            "a project binding must coerce incognito off"
        );

        let loaded = db
            .get_session(&created.id)
            .expect("get session")
            .expect("session exists");
        assert_eq!(loaded.project_id.as_deref(), Some("proj-123"));
        assert!(!loaded.incognito, "stored session must not be incognito");

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn update_session_working_dir_roundtrip_and_validation() {
        let db_path = temp_db_path("session-working-dir-roundtrip");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);

        let created = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create session");
        assert!(
            created.working_dir.is_none(),
            "fresh session should have no working_dir"
        );

        // Valid existing directory — use the temp dir itself for portability.
        let tmp = std::env::temp_dir();
        let tmp_str = tmp.to_string_lossy().to_string();
        let canon = db
            .update_session_working_dir(&created.id, Some(tmp_str.clone()))
            .expect("set working_dir");
        assert!(
            canon.is_some(),
            "valid directory should return canonical path"
        );

        let loaded = db
            .get_session(&created.id)
            .expect("get session")
            .expect("session exists");
        assert!(
            loaded.working_dir.is_some(),
            "stored session should persist working_dir"
        );

        // Non-existent path should error without mutating the row.
        let bad = db.update_session_working_dir(
            &created.id,
            Some("/definitely/not/a/real/path/xyz-42".to_string()),
        );
        assert!(bad.is_err(), "non-existent path should error");
        let still_set = db
            .get_session(&created.id)
            .expect("get session again")
            .expect("session exists")
            .working_dir;
        assert!(
            still_set.is_some(),
            "previous value should remain after failed update"
        );

        // Clearing with None / empty string.
        let cleared = db
            .update_session_working_dir(&created.id, None)
            .expect("clear working_dir");
        assert!(cleared.is_none(), "clearing should return None");
        let after_clear = db
            .get_session(&created.id)
            .expect("get session after clear")
            .expect("session exists");
        assert!(
            after_clear.working_dir.is_none(),
            "working_dir should be None after clear"
        );

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn legacy_runtime_defaults_are_snapshotted_once_and_null_temperature_is_explicit() {
        let db_path = temp_db_path("session-runtime-defaults");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);
        let created = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create session");
        {
            let conn = db.conn.lock().expect("lock connection");
            conn.execute(
                "UPDATE sessions SET runtime_defaults_initialized = 0, temperature = NULL, reasoning_effort = NULL WHERE id = ?1",
                rusqlite::params![created.id],
            )
            .expect("simulate legacy row");
        }

        db.initialize_session_runtime_defaults(&created.id, None, None, None, None, "high")
            .expect("snapshot defaults");
        let loaded = db
            .get_session(&created.id)
            .expect("read session")
            .expect("session exists");
        assert!(loaded.runtime_defaults_initialized);
        assert_eq!(loaded.temperature, None);
        assert_eq!(loaded.reasoning_effort.as_deref(), Some("high"));

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn ask_user_timeout_transition_is_atomic_and_reads_do_not_steal_it() {
        let db_path = temp_db_path("ask-user-timeout-transition");
        let db = SessionDB::open(&db_path).expect("open session db");
        ensure_channel_conversations_table(&db);
        let session = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create session");
        let now = chrono::Utc::now().timestamp().max(1) as u64;
        let group: crate::ask_user::AskUserQuestionGroup =
            serde_json::from_value(serde_json::json!({
                "requestId": "owner-timeout-1",
                "sessionId": session.id,
                "questions": [],
                "source": "owner",
                "timeoutAt": now - 1,
                "timeoutSecs": 1,
                "ownerResponse": { "action": "record_domain_evidence" }
            }))
            .expect("deserialize ask_user group");
        db.save_ask_user_group(&group).expect("save ask_user group");

        assert!(
            db.list_pending_ask_user_groups_for_session(&group.session_id)
                .expect("list pending groups")
                .is_empty(),
            "expired groups must not be restored to the UI"
        );
        {
            let conn = db.conn.lock().expect("lock connection");
            let status: String = conn
                .query_row(
                    "SELECT status FROM ask_user_questions WHERE request_id = ?1",
                    rusqlite::params![group.request_id],
                    |row| row.get(0),
                )
                .expect("read pending status");
            assert_eq!(
                status, "pending",
                "read paths must not consume the timeout transition"
            );
        }

        assert!(
            db.mark_ask_user_timed_out(&group.request_id)
                .expect("expire due group"),
            "the first timer must win the terminal transition"
        );
        assert!(
            !db.mark_ask_user_timed_out(&group.request_id)
                .expect("repeat timeout transition"),
            "duplicate timers must not emit a second terminal transition"
        );

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn session_memory_policy_defaults_to_inherit_and_is_session_scoped() {
        let db_path = temp_db_path("session-memory-policy");
        let db = SessionDB::open(&db_path).expect("open session db");
        let first = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create first session");
        let second = db
            .create_session(crate::agent_loader::DEFAULT_AGENT_ID)
            .expect("create second session");

        assert_eq!(
            db.get_memory_policy(&first.id).expect("default policy"),
            crate::session::SessionMemoryPolicy::default()
        );
        let saved = crate::session::SessionMemoryPolicy {
            use_memories: crate::session::SessionMemoryPolicyValue::Deny,
            contribute_to_memories: crate::session::SessionMemoryPolicyValue::Allow,
        };
        db.set_memory_policy(&first.id, saved)
            .expect("save memory policy");
        assert_eq!(db.get_memory_policy(&first.id).unwrap(), saved);
        assert_eq!(
            db.get_memory_policy(&second.id).unwrap(),
            crate::session::SessionMemoryPolicy::default()
        );
        assert!(db.get_memory_policy("missing-session").is_err());

        let conn = db.conn.lock().expect("lock connection");
        conn.execute(
            "DELETE FROM sessions WHERE id = ?1",
            rusqlite::params![first.id],
        )
        .expect("delete session row");
        let remaining: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM session_memory_policy WHERE session_id = ?1",
                rusqlite::params![first.id],
                |row| row.get(0),
            )
            .expect("count memory policy rows");
        assert_eq!(remaining, 0);
        drop(conn);

        let _ = std::fs::remove_file(&db_path);
    }
}

const SEARCH_MATCH_KIND_MESSAGE: &str = "message";
const SEARCH_MATCH_KIND_TITLE: &str = "title";

fn build_search_like_pattern(query: &str) -> Option<String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut pattern = String::with_capacity(trimmed.len() + 2);
    pattern.push('%');
    for ch in trimmed.chars() {
        match ch {
            '%' | '_' | '\\' => {
                pattern.push('\\');
                pattern.push(ch);
            }
            _ => pattern.push(ch),
        }
    }
    pattern.push('%');
    Some(pattern)
}

fn find_search_range(text: &str, query: &str) -> Option<(usize, usize)> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }

    find_one_range(text, trimmed).or_else(|| {
        trimmed
            .split_whitespace()
            .filter(|token| !token.is_empty())
            .filter_map(|token| find_one_range(text, token))
            .next()
    })
}

fn find_one_range(text: &str, needle: &str) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return None;
    }
    if let Some(start) = text.find(needle) {
        return Some((start, start + needle.len()));
    }
    if text.is_ascii() && needle.is_ascii() {
        let lower_text = text.to_ascii_lowercase();
        let lower_needle = needle.to_ascii_lowercase();
        if let Some(start) = lower_text.find(&lower_needle) {
            return Some((start, start + needle.len()));
        }
    }
    None
}

fn byte_index_before_chars(text: &str, end: usize, count: usize) -> usize {
    if count == 0 || end == 0 {
        return end;
    }
    text[..end]
        .char_indices()
        .rev()
        .nth(count.saturating_sub(1))
        .map(|(idx, _)| idx)
        .unwrap_or(0)
}

fn byte_index_after_chars(text: &str, start: usize, count: usize) -> usize {
    if count == 0 || start >= text.len() {
        return start;
    }
    text[start..]
        .char_indices()
        .nth(count)
        .map(|(idx, _)| start + idx)
        .unwrap_or(text.len())
}

fn highlighted_search_snippet(text: &str, query: &str, context_chars: usize) -> String {
    let Some((hit_start, hit_end)) = find_search_range(text, query) else {
        return crate::truncate_utf8(text.trim(), 240).to_string();
    };

    let start = byte_index_before_chars(text, hit_start, context_chars);
    let end = byte_index_after_chars(text, hit_end, context_chars);
    let mut snippet = String::new();
    if start > 0 {
        snippet.push('…');
    }
    snippet.push_str(&text[start..hit_start]);
    snippet.push('\u{0002}');
    snippet.push_str(&text[hit_start..hit_end]);
    snippet.push('\u{0003}');
    snippet.push_str(&text[hit_end..end]);
    if end < text.len() {
        snippet.push('…');
    }
    snippet
}

/// Sanitize query for FTS5 MATCH: wrap each token in double quotes for exact matching.
pub fn sanitize_fts_query(query: &str) -> String {
    let tokens: Vec<String> = query
        .split_whitespace()
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{}\"", t.replace('"', "")))
        .collect();
    tokens.join(" ")
}

/// Sanitize query for the FTS5 trigram index.
///
/// SQLite's built-in trigram tokenizer can only usefully match terms with at
/// least three Unicode scalar values. Shorter terms still go through the title
/// LIKE path and the regular token FTS path, but we do not fall back to scanning
/// every message body for them.
fn sanitize_trigram_query(query: &str) -> String {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|t| t.replace('"', ""))
        .filter(|t| t.chars().count() >= 3)
        .map(|t| format!("\"{}\"", t))
        .collect();
    tokens.join(" ")
}

/// Strip the FTS5 snippet sentinels (STX/ETX = U+0002/U+0003) emitted by
/// `snippet(..., 0, …)` calls. Frontends that render `<mark>`
/// split on these bytes; surfaces without a `<mark>` rendering pipeline
/// (slash pickers, plain-text IM replies) want the bare text instead.
/// Also collapses newlines to spaces and UTF-8-safe truncates to
/// `max_bytes`.
pub(crate) fn strip_fts_snippet_sentinels(raw: &str, max_bytes: usize) -> String {
    let cleaned = raw
        .replace(['\u{0002}', '\u{0003}'], "")
        .replace(['\n', '\r'], " ");
    crate::truncate_utf8(cleaned.trim(), max_bytes).to_string()
}

/// Filter sessions by their project assignment in `list_sessions_paged`.
#[derive(Debug, Clone, Copy)]
pub enum ProjectFilter<'a> {
    /// No project filter — include sessions regardless of project assignment.
    All,
    /// Only sessions with `project_id IS NULL` (not belonging to any project).
    Unassigned,
    /// Only sessions belonging to the given project id.
    InProject(&'a str),
}

/// Filter sessions by whether they are top-level or sub-agent child sessions.
#[derive(Debug, Clone, Copy)]
pub enum ParentSessionFilter {
    /// Include both top-level and child sessions.
    All,
    /// Only top-level sessions (`parent_session_id IS NULL`).
    Root,
    /// Only sub-agent child sessions (`parent_session_id IS NOT NULL`).
    Child,
}

/// Filter sessions by whether the user has pinned them in the sidebar.
#[derive(Debug, Clone, Copy)]
pub enum PinnedSessionFilter {
    /// Include both pinned and unpinned sessions.
    All,
    /// Only sessions with `pinned_at IS NOT NULL`.
    Pinned,
    /// Only sessions with `pinned_at IS NULL`.
    Unpinned,
}

/// Filter for `search_messages` by session type.
#[derive(Debug, Clone, Copy)]
pub enum SessionTypeFilter {
    /// Regular chat session (not cron / subagent / channel).
    Regular,
    /// Cron-triggered session (`is_cron = 1`).
    Cron,
    /// Sub-agent session (`parent_session_id IS NOT NULL`).
    Subagent,
    /// IM channel session (present in `channel_conversations`).
    Channel,
}

impl SessionTypeFilter {
    /// Parse a string (as received from commands / HTTP) into a filter.
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "regular" | "session" => Some(Self::Regular),
            "cron" => Some(Self::Cron),
            "subagent" | "sub_agent" => Some(Self::Subagent),
            "channel" => Some(Self::Channel),
            _ => None,
        }
    }
}

/// Result from searching session message history.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSearchResult {
    pub message_id: i64,
    pub session_id: String,
    pub session_title: Option<String>,
    pub agent_id: String,
    pub message_role: String,
    /// Context snippet containing `<mark>...</mark>` around matched terms.
    pub content_snippet: String,
    pub timestamp: String,
    pub relevance_rank: f64,
    pub is_cron: bool,
    pub parent_session_id: Option<String>,
    /// Project id when this hit belongs to a project-bound chat session.
    pub project_id: Option<String>,
    /// Source channel plugin id (e.g. "telegram", "wechat"), when this session
    /// originates from an IM channel.
    pub channel_type: Option<String>,
    /// IM channel chat kind (e.g. "dm", "group") when applicable.
    pub channel_chat_type: Option<String>,
    /// What matched the search query: `message` for persisted chat content,
    /// `title` for the session title row.
    pub match_kind: String,
}
