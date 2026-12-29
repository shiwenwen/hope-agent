use anyhow::{bail, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

use super::{emit_inbox_changed, items::validate_item, AssistantError, AssistantReportStyle};
use crate::session::SessionDB;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantItemReportStyle {
    pub default_style: AssistantReportStyle,
    pub override_style: AssistantReportStyle,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssistantItemReportStyleChange {
    pub item_revision: i64,
    pub expected_override: AssistantReportStyle,
    pub override_style: AssistantReportStyle,
}

pub(super) const STYLE_JOINS: &str =
    "LEFT JOIN chat_turns style_origin ON style_origin.id=r.source_turn_id AND style_origin.session_id=r.home_session_id
     LEFT JOIN sessions style_home ON style_home.id=style_origin.session_id
     LEFT JOIN sessions style_target ON style_target.id=r.target_session_id
     LEFT JOIN assistant_item_report_styles item_style ON item_style.item_id=i.id
     LEFT JOIN personal_assistant_report_preference default_style ON default_style.singleton=1";

pub(super) const STYLE_ELIGIBLE: &str =
    "style_home.kind='personal_assistant' AND style_home.incognito=0
     AND style_origin.source IN ('desktop','http') AND style_target.incognito=0
     AND i.state IN ('open','waiting') AND i.expires_at>unixepoch()";

pub(super) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS assistant_item_report_styles (
            item_id TEXT PRIMARY KEY REFERENCES assistant_items(id) ON DELETE CASCADE,
            detailed INTEGER NOT NULL CHECK(detailed IN (0,1))
         );
         CREATE TRIGGER IF NOT EXISTS assistant_clear_terminal_report_style
         AFTER UPDATE OF state ON assistant_items WHEN NEW.state IN ('done','stopped')
         BEGIN
            DELETE FROM assistant_item_report_styles WHERE item_id=NEW.id;
         END;",
    )?;
    Ok(())
}

pub(super) fn saved_style(detailed: Option<bool>) -> AssistantReportStyle {
    match detailed {
        None => AssistantReportStyle::Default,
        Some(false) => AssistantReportStyle::Concise,
        Some(true) => AssistantReportStyle::Detailed,
    }
}

impl SessionDB {
    /// Owner UI only. No row is created for the default.
    pub fn personal_assistant_report_style(&self) -> Result<AssistantReportStyle> {
        let detailed = self
            .read_conn()?
            .query_row(
                "SELECT detailed FROM personal_assistant_report_preference WHERE singleton=1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(saved_style(detailed))
    }

    /// A reset deletes the stored selection instead of leaving a default row.
    pub fn update_personal_assistant_report_style(
        &self,
        style: AssistantReportStyle,
    ) -> Result<AssistantReportStyle> {
        let conn = self.conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
        match style {
            AssistantReportStyle::Default => {
                conn.execute(
                    "DELETE FROM personal_assistant_report_preference WHERE singleton=1",
                    [],
                )?;
            }
            AssistantReportStyle::Concise | AssistantReportStyle::Detailed => {
                conn.execute(
                    "INSERT INTO personal_assistant_report_preference(singleton,detailed) VALUES(1,?1)
                     ON CONFLICT(singleton) DO UPDATE SET detailed=excluded.detailed",
                    [style == AssistantReportStyle::Detailed],
                )?;
            }
        }
        drop(conn);
        emit_inbox_changed();
        Ok(style)
    }

    pub fn update_assistant_item_report_style(
        &self,
        item: &str,
        change: AssistantItemReportStyleChange,
    ) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (revision, previous): (i64, Option<bool>) = tx
            .query_row(
                &format!(
                    "SELECT i.revision,item_style.detailed FROM assistant_items i
                     JOIN personal_assistant_requests r ON r.id=i.request_id
                     {STYLE_JOINS}
                     WHERE i.id=?1 AND {STYLE_ELIGIBLE}"
                ),
                [item],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or(AssistantError::Unavailable)?;
        validate_item(&tx, item)?;
        if revision != change.item_revision {
            bail!(AssistantError::Conflict);
        }
        let previous = saved_style(previous);
        if previous == change.override_style {
            return Ok(());
        }
        if previous != change.expected_override {
            bail!(AssistantError::Conflict);
        }
        match change.override_style {
            AssistantReportStyle::Default => {
                tx.execute(
                    "DELETE FROM assistant_item_report_styles WHERE item_id=?1",
                    [item],
                )?;
            }
            style => {
                tx.execute(
                    "INSERT INTO assistant_item_report_styles(item_id,detailed) VALUES (?1,?2)
                     ON CONFLICT(item_id) DO UPDATE SET detailed=excluded.detailed",
                    params![item, style == AssistantReportStyle::Detailed],
                )?;
            }
        }
        tx.commit()?;
        drop(conn);
        emit_inbox_changed();
        Ok(())
    }
}

/// Read the current choice for an exact, live, owner-origin root execution.
/// A work session's private marker alone does not convey this preference.
pub(super) fn report_style_for_execution(
    conn: &Connection,
    execution: &str,
) -> Result<Option<AssistantReportStyle>> {
    let detailed: Option<bool> = conn
        .query_row(
            &format!(
                "SELECT COALESCE(item_style.detailed,default_style.detailed)
                 FROM assistant_execution_contexts c
                 JOIN assistant_items i ON i.id=c.item_id AND i.revision=c.item_revision
                 JOIN personal_assistant_requests r ON r.id=i.request_id
                 JOIN chat_stream_runs stream ON stream.run_id=c.execution_id AND stream.session_id=r.target_session_id
                 {STYLE_JOINS}
                 WHERE c.execution_id=?1 AND c.is_subtask=0 AND c.settled=0 AND c.closed_for_question=0
                   AND stream.status='running' AND {STYLE_ELIGIBLE}"
            ),
            [execution],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    Ok(detailed.map(|detailed| saved_style(Some(detailed))))
}
