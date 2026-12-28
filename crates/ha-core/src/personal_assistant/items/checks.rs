//! Owner control of a single, already authorized external check.
use super::{emit_inbox_changed, needs_owner_input, validate_item, AssistantError};
use crate::session::SessionDB;
use anyhow::{anyhow, bail, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;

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
    At { due_at: i64 },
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
    // This also covers a database last used by an older client. Never rotate a
    // version on restart: only the owner changing the plan invalidates it.
    conn.execute(
        "UPDATE assistant_followups SET check_version=lower(hex(randomblob(16)))
         WHERE state='pending' AND id LIKE 'next:%' AND check_version IS NULL",
        [],
    )?;
    Ok(())
}

impl SessionDB {
    /// Move the existing check in place. Only the primary coordinator can
    /// enqueue it, including for an immediate check. No new grant or notice.
    pub fn reschedule_assistant_check(&self, id: &str, change: AssistantCheckChange) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = chrono::Utc::now().timestamp();
        let (event, expires_at, old_due): (String, i64, i64) = tx
            .query_row(
                &format!(
                    "SELECT f.id,i.expires_at,f.due_at FROM assistant_items i {NEXT_CHECK_JOIN}
                      WHERE i.id=?2 AND i.revision=?3 AND f.check_version=?4"
                ),
                params![now, id, change.item_revision, change.check_version],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or(AssistantError::Conflict)?;
        validate_item(&tx, id)?;
        if needs_owner_input(&tx, id)? {
            bail!(AssistantError::Conflict);
        }
        let due_at = match change.when {
            AssistantCheckTime::Now {} if old_due > now => now,
            AssistantCheckTime::Now {} => bail!(AssistantError::Conflict),
            AssistantCheckTime::At { due_at } if due_at > now && due_at < expires_at => due_at,
            AssistantCheckTime::At { .. } => bail!(AssistantError::InvalidInput),
        };
        // A version belongs to one edit, even if the time is later moved back.
        let changed = tx.execute(
            "UPDATE assistant_followups SET due_at=?2,check_version=lower(hex(randomblob(16)))
             WHERE id=?1 AND state='pending' AND check_version=?3",
            params![event, due_at, change.check_version],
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
