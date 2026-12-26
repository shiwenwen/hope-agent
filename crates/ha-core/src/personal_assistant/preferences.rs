use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};

use super::AssistantReportStyle;
use crate::session::SessionDB;

fn saved_style(detailed: bool) -> AssistantReportStyle {
    if detailed {
        AssistantReportStyle::Detailed
    } else {
        AssistantReportStyle::Concise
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
        Ok(detailed.map(saved_style).unwrap_or_default())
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
        Ok(style)
    }
}

/// Read the current choice for an exact, live, owner-origin root execution.
/// A work session's private marker alone does not convey this preference.
pub(super) fn report_style_for_execution(
    conn: &Connection,
    execution: &str,
) -> Result<Option<AssistantReportStyle>> {
    let detailed = conn
        .query_row(
            "SELECT p.detailed FROM personal_assistant_report_preference p
             JOIN assistant_execution_contexts c ON c.execution_id=?1
             JOIN assistant_items i ON i.id=c.item_id AND i.revision=c.item_revision
             JOIN personal_assistant_requests r ON r.id=i.request_id
             JOIN chat_turns origin ON origin.id=r.source_turn_id AND origin.session_id=r.home_session_id
             JOIN sessions home ON home.id=origin.session_id
             JOIN chat_stream_runs stream ON stream.run_id=c.execution_id AND stream.session_id=r.target_session_id
             JOIN sessions work ON work.id=stream.session_id
             WHERE p.singleton=1 AND c.is_subtask=0 AND c.settled=0 AND c.closed_for_question=0
               AND stream.status='running'
               AND home.kind='personal_assistant' AND home.incognito=0
               AND origin.source IN ('desktop','http') AND work.incognito=0",
            [execution],
            |row| row.get(0),
        )
        .optional()?;
    Ok(detailed.map(saved_style))
}
