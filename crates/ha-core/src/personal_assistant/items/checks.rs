//! Owner control of a single, already authorized external check.
use super::{
    emit_inbox_changed, needs_owner_input, validate_item, AssistantError, AssistantNextCheck,
};
use crate::personal_assistant::{policy, research::source_autonomy_current};
use crate::session::SessionDB;
use anyhow::{anyhow, bail, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssistantCheckChange {
    pub item_revision: i64,
    pub check_version: String,
    pub when: AssistantCheckTime,
}

#[derive(Debug, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum AssistantCheckTime {
    Now {},
    At {
        due_at: i64,
    },
    OnSourceChange {
        source_id: String,
        source_revision: i64,
    },
    ClearSource {},
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AssistantCheckSource {
    pub id: String,
    pub revision: i64,
    pub relative_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AssistantLastCheck {
    pub queued_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<AssistantCheckTrigger>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum AssistantCheckTrigger {
    Scheduled,
    Manual,
    FileChange,
}

pub(super) fn project_last_check(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Option<AssistantLastCheck>> {
    let Some(queued_at) = row.get::<_, Option<i64>>("last_check_queued_at")? else {
        return Ok(None);
    };
    let trigger = match row
        .get::<_, Option<String>>("last_check_trigger")?
        .as_deref()
    {
        Some("scheduled") => Some(AssistantCheckTrigger::Scheduled),
        Some("manual") => Some(AssistantCheckTrigger::Manual),
        Some("file_change") => Some(AssistantCheckTrigger::FileChange),
        _ => None,
    };
    Ok(Some(AssistantLastCheck { queued_at, trigger }))
}

pub(super) const LAST_CHECK_SELECT: &str = "
    last_check.queued_at AS last_check_queued_at,
    CASE WHEN last_check.trigger<>'file_change' OR last_check_source.id IS NOT NULL
         THEN last_check.trigger END AS last_check_trigger";

pub(super) const LAST_CHECK_JOIN: &str = "
    LEFT JOIN assistant_last_checks last_check ON last_check.item_id=i.id
    LEFT JOIN assistant_sources last_check_source
        ON last_check_source.id=last_check.source_id
        AND last_check_source.revision=last_check.source_revision
        AND last_check_source.session_id=r.target_session_id
        AND last_check_source.state='active' AND last_check_source.version IS NOT NULL
        AND last_check_source.expires_at>?1";

pub(super) fn record_queued(
    conn: &Connection,
    event: &str,
    item: &str,
    queued_at: i64,
    source_changed: bool,
) -> Result<()> {
    if !event.starts_with("next:") {
        return Ok(());
    }
    // Capture the trigger while the binding is still present. Transitioning
    // the follow-up out of pending removes it in the same transaction.
    // Ordinary automatic continuations also use the next: prefix. Use the
    // same external-wait selection as the owner's next check.
    conn.execute(
        &format!(
            "INSERT INTO assistant_last_checks(item_id,queued_at,trigger,source_id,source_revision)
             SELECT i.id,?1,CASE
                 WHEN ?3 THEN 'file_change'
                 WHEN f.owner_requested_check=1 THEN 'manual'
                 WHEN f.owner_requested_check=0 THEN 'scheduled' END,
                 w.source_id,w.source_revision
             FROM assistant_items i {NEXT_CHECK_JOIN}
             LEFT JOIN assistant_check_sources w ON ?3 AND w.check_id=f.id
             WHERE i.id=?4 AND f.id=?2
             ON CONFLICT(item_id) DO UPDATE SET queued_at=excluded.queued_at,
                 trigger=excluded.trigger,source_id=excluded.source_id,source_revision=excluded.source_revision"
        ),
        params![queued_at, event, source_changed, item],
    )?;
    Ok(())
}

// Both projection and mutation must select the same pending check. Owner
// supplements, answers and internal continuations have independent lifecycles.
pub(super) const NEXT_CHECK_JOIN: &str = "
    LEFT JOIN assistant_followups f ON i.state='waiting' AND i.reason='external_dependency'
    AND i.expires_at>?1 AND f.id=(
        SELECT pending.id FROM assistant_followups pending WHERE pending.item_id=i.id
        AND pending.item_revision=i.revision AND pending.state='pending'
        AND pending.id LIKE 'next:%' AND pending.due_at<i.expires_at
        ORDER BY pending.due_at,pending.id LIMIT 1
    )";

pub(super) fn migrate(conn: &Connection) -> Result<()> {
    let has_version: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('assistant_followups') WHERE name='check_version')",
        [],
        |row| row.get(0),
    )?;
    if !has_version {
        conn.execute(
            "ALTER TABLE assistant_followups ADD COLUMN check_version TEXT",
            [],
        )?;
    }
    let has_owner_request: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('assistant_followups') WHERE name='owner_requested_check')",
        [],
        |row| row.get(0),
    )?;
    if !has_owner_request {
        conn.execute(
            "ALTER TABLE assistant_followups ADD COLUMN owner_requested_check INTEGER",
            [],
        )?;
    }
    // This also covers a database last used by an older client. Never rotate a
    // version on restart: only the owner changing the plan invalidates it.
    conn.execute(
        "UPDATE assistant_followups SET check_version=lower(hex(randomblob(16)))
         WHERE state='pending' AND id LIKE 'next:%' AND check_version IS NULL",
        [],
    )?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS assistant_check_sources(
            check_id TEXT PRIMARY KEY REFERENCES assistant_followups(id) ON DELETE CASCADE,
            source_id TEXT NOT NULL REFERENCES assistant_sources(id) ON DELETE CASCADE,
            source_revision INTEGER NOT NULL,
            baseline_version TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS assistant_last_checks(
            item_id TEXT PRIMARY KEY REFERENCES assistant_items(id) ON DELETE CASCADE,
            queued_at INTEGER NOT NULL,
            trigger TEXT CHECK(trigger IN('scheduled','manual','file_change')),
            source_id TEXT REFERENCES assistant_sources(id) ON DELETE SET NULL,
            source_revision INTEGER
        );
        CREATE TRIGGER IF NOT EXISTS assistant_clear_inactive_check_source
            AFTER UPDATE OF state ON assistant_followups WHEN NEW.state<>'pending'
            BEGIN DELETE FROM assistant_check_sources WHERE check_id=NEW.id; END;",
    )?;
    Ok(())
}

pub(super) fn project_sources(
    conn: &Connection,
    check: &mut AssistantNextCheck,
    event: &str,
    target: &str,
    now: i64,
) -> Result<()> {
    if check.due_at <= now {
        return Ok(());
    }
    let mut stmt = conn.prepare(
        "SELECT s.id,s.revision,s.relative_path,w.check_id IS NOT NULL
         FROM assistant_sources s LEFT JOIN assistant_check_sources w
             ON w.check_id=?1 AND w.source_id=s.id AND w.source_revision=s.revision
         WHERE s.session_id=?2 AND s.state='active' AND s.expires_at>?3 AND s.version IS NOT NULL
         AND (s.error=0 OR w.check_id IS NOT NULL)
         ORDER BY s.relative_path,s.id",
    )?;
    let candidates = stmt.query_map(params![event, target, now], |row| {
        Ok((
            AssistantCheckSource {
                id: row.get(0)?,
                revision: row.get(1)?,
                relative_path: row.get(2)?,
            },
            row.get::<_, bool>(3)?,
        ))
    })?;
    for candidate in candidates {
        let (source, linked) = candidate?;
        if source_can_advance(conn, &source.id, now)? {
            if linked {
                check.linked_source_id = Some(source.id.clone());
            }
            check.source_options.push(source);
        }
    }
    Ok(())
}

pub(super) fn source_can_advance(conn: &Connection, source: &str, now: i64) -> Result<bool> {
    Ok(policy::current(conn)?
        .is_some_and(|policy| policy.settings.research_enabled && !policy.settings.paused)
        && source_autonomy_current(conn, source, now)?)
}

impl SessionDB {
    /// Edit the existing check. Only the primary coordinator can enqueue it.
    pub fn reschedule_assistant_check(&self, id: &str, change: AssistantCheckChange) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = chrono::Utc::now().timestamp();
        let (event, expires_at, old_due, target): (String, i64, i64, String) = tx
            .query_row(
                &format!(
                    "SELECT f.id,i.expires_at,f.due_at,r.target_session_id FROM assistant_items i
                      JOIN personal_assistant_requests r ON r.id=i.request_id {NEXT_CHECK_JOIN}
                      WHERE i.id=?2 AND i.revision=?3 AND f.check_version=?4"
                ),
                params![now, id, change.item_revision, change.check_version],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?
            .ok_or(AssistantError::Conflict)?;
        validate_item(&tx, id)?;
        if needs_owner_input(&tx, id)? {
            bail!(AssistantError::Conflict);
        }
        let (due_at, owner_requested) = match change.when {
            AssistantCheckTime::Now {} if old_due > now => (now, Some(true)),
            AssistantCheckTime::Now {} => bail!(AssistantError::Conflict),
            AssistantCheckTime::At { due_at } if due_at > now && due_at < expires_at => {
                (due_at, Some(false))
            }
            AssistantCheckTime::At { .. } => bail!(AssistantError::InvalidInput),
            AssistantCheckTime::OnSourceChange {
                source_id,
                source_revision,
            } if old_due > now => {
                if !source_can_advance(&tx, &source_id, now)? {
                    bail!(AssistantError::Conflict);
                }
                let changed = tx.execute(
                    "INSERT INTO assistant_check_sources(check_id,source_id,source_revision,baseline_version)
                     SELECT ?1,id,revision,version FROM assistant_sources
                     WHERE id=?2 AND revision=?3 AND session_id=?4 AND version IS NOT NULL AND error=0
                     ON CONFLICT(check_id) DO UPDATE SET source_id=excluded.source_id,
                     source_revision=excluded.source_revision,baseline_version=excluded.baseline_version",
                    params![event, source_id, source_revision, target],
                )?;
                if changed != 1 {
                    bail!(AssistantError::Conflict);
                }
                (old_due, None)
            }
            AssistantCheckTime::OnSourceChange { .. } => bail!(AssistantError::Conflict),
            AssistantCheckTime::ClearSource {} => {
                tx.execute(
                    "DELETE FROM assistant_check_sources WHERE check_id=?1",
                    [&event],
                )?;
                (old_due, None)
            }
        };
        // A version belongs to one edit, even if the time is later moved back.
        let changed = tx.execute(
            "UPDATE assistant_followups SET due_at=?2,check_version=lower(hex(randomblob(16))),
             owner_requested_check=COALESCE(?4,owner_requested_check)
             WHERE id=?1 AND state='pending' AND check_version=?3",
            params![event, due_at, change.check_version, owner_requested],
        )?;
        if changed != 1 {
            bail!(AssistantError::Conflict);
        }
        tx.execute(
            "UPDATE assistant_items SET updated_at=?2 WHERE id=?1",
            params![id, chrono::Utc::now().to_rfc3339()],
        )?;
        tx.commit()?;
        drop(conn);
        emit_inbox_changed();
        Ok(())
    }
}
