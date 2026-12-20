use rusqlite::params;
use serde::Serialize;

use crate::error::Result;

use super::Database;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSummary {
    pub id: String,
    pub platform: String,
    pub source_type: String,
    pub external_id: String,
    pub title: String,
    pub model_slug: Option<String>,
    pub updated_at: i64,
    pub message_count: i64,
}

pub(super) fn list(
    database: &Database,
    limit: usize,
    offset: usize,
    platform: Option<&str>,
) -> Result<Vec<ConversationSummary>> {
    let limit = limit.clamp(1, 500) as i64;
    let offset = offset as i64;

    database.with_connection(|conn| {
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<ConversationSummary> {
            Ok(ConversationSummary {
                id: row.get(0)?,
                platform: row.get(1)?,
                source_type: row.get(2)?,
                external_id: row.get(3)?,
                title: row.get(4)?,
                model_slug: row.get(5)?,
                updated_at: row.get(6)?,
                message_count: row.get(7)?,
            })
        };

        let mut conversations = Vec::new();
        if let Some(platform) = platform {
            let mut statement = conn.prepare(
                "SELECT
                    c.id,
                    c.platform,
                    c.source_type,
                    c.external_id,
                    c.title,
                    c.model_slug,
                    c.updated_at,
                    (SELECT COUNT(*) FROM messages m WHERE m.conversation_id = c.id) AS message_count
                 FROM conversations c
                 WHERE c.platform = ?3
                 ORDER BY c.updated_at DESC, c.id DESC
                 LIMIT ?1 OFFSET ?2",
            )?;
            let rows = statement.query_map(params![limit, offset, platform], map_row)?;
            for row in rows {
                conversations.push(row?);
            }
        } else {
            let mut statement = conn.prepare(
                "SELECT
                    c.id,
                    c.platform,
                    c.source_type,
                    c.external_id,
                    c.title,
                    c.model_slug,
                    c.updated_at,
                    (SELECT COUNT(*) FROM messages m WHERE m.conversation_id = c.id) AS message_count
                 FROM conversations c
                 ORDER BY c.updated_at DESC, c.id DESC
                 LIMIT ?1 OFFSET ?2",
            )?;
            let rows = statement.query_map(params![limit, offset], map_row)?;
            for row in rows {
                conversations.push(row?);
            }
        }

        Ok(conversations)
    })
}
