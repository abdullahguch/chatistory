//! Read-side queries for the unified reader UI: a full conversation with its
//! branching message tree and attached asset metadata.

use std::collections::HashMap;

use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::error::{ChatistoryError, Result};

use super::Database;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AssetView {
    pub id: String,
    pub asset_type: String,
    pub mime_type: String,
    pub original_filename: Option<String>,
    pub relative_path: String,
    pub source_url: Option<String>,
    pub sha256: String,
    pub byte_size: i64,
    pub download_status: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MessageView {
    pub id: String,
    pub external_message_id: String,
    pub parent_message_id: Option<String>,
    pub role: String,
    pub content_markdown: String,
    pub thinking_markdown: Option<String>,
    pub model_slug: Option<String>,
    pub created_at: i64,
    pub raw_payload_json: Option<String>,
    pub assets: Vec<AssetView>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ConversationDetail {
    pub id: String,
    pub platform: String,
    pub source_type: String,
    pub external_id: String,
    pub title: String,
    pub model_slug: Option<String>,
    pub workspace_path: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub archived_at: Option<i64>,
    pub metadata: serde_json::Value,
    pub messages: Vec<MessageView>,
}

pub(super) fn get(database: &Database, conversation_id: &str) -> Result<ConversationDetail> {
    database.with_connection(|conn| {
        let conversation = conn
            .query_row(
                "SELECT id, platform, source_type, external_id, title, model_slug,
                        workspace_path, created_at, updated_at, archived_at, metadata_json
                 FROM conversations
                 WHERE id = ?1",
                params![conversation_id],
                |row| {
                    let metadata_json: String = row.get(10)?;
                    let metadata = serde_json::from_str(&metadata_json)
                        .unwrap_or_else(|_| serde_json::Value::Object(Default::default()));
                    Ok(ConversationDetail {
                        id: row.get(0)?,
                        platform: row.get(1)?,
                        source_type: row.get(2)?,
                        external_id: row.get(3)?,
                        title: row.get(4)?,
                        model_slug: row.get(5)?,
                        workspace_path: row.get(6)?,
                        created_at: row.get(7)?,
                        updated_at: row.get(8)?,
                        archived_at: row.get(9)?,
                        metadata,
                        messages: Vec::new(),
                    })
                },
            )
            .optional()?
            .ok_or_else(|| ChatistoryError::NotFound(format!("conversation {conversation_id}")))?;

        let mut assets_by_message: HashMap<String, Vec<AssetView>> = HashMap::new();
        {
            let mut statement = conn.prepare(
                "SELECT id, message_id, asset_type, mime_type, original_filename,
                        relative_path, source_url, sha256, byte_size, download_status,
                        created_at
                 FROM assets
                 WHERE conversation_id = ?1
                 ORDER BY created_at ASC, id ASC",
            )?;
            let rows = statement.query_map(params![conversation_id], |row| {
                let message_id: Option<String> = row.get(1)?;
                let asset = AssetView {
                    id: row.get(0)?,
                    asset_type: row.get(2)?,
                    mime_type: row.get(3)?,
                    original_filename: row.get(4)?,
                    relative_path: row.get(5)?,
                    source_url: row.get(6)?,
                    sha256: row.get(7)?,
                    byte_size: row.get(8)?,
                    download_status: row.get(9)?,
                    created_at: row.get(10)?,
                };
                Ok((message_id, asset))
            })?;
            for row in rows {
                let (message_id, asset) = row?;
                if let Some(message_id) = message_id {
                    assets_by_message.entry(message_id).or_default().push(asset);
                }
            }
        }

        let mut statements = conn.prepare(
            "SELECT id, external_message_id, parent_message_id, role, content_markdown,
                    thinking_markdown, model_slug, created_at, raw_payload_json
             FROM messages
             WHERE conversation_id = ?1
             ORDER BY created_at ASC, id ASC",
        )?;
        let message_rows = statements.query_map(params![conversation_id], |row| {
            let id: String = row.get(0)?;
            Ok(MessageView {
                assets: assets_by_message.remove(&id).unwrap_or_default(),
                id,
                external_message_id: row.get(1)?,
                parent_message_id: row.get(2)?,
                role: row.get(3)?,
                content_markdown: row.get(4)?,
                thinking_markdown: row.get(5)?,
                model_slug: row.get(6)?,
                created_at: row.get(7)?,
                raw_payload_json: row.get(8)?,
            })
        })?;

        let mut conversation = conversation;
        for row in message_rows {
            conversation.messages.push(row?);
        }
        Ok(conversation)
    })
}
