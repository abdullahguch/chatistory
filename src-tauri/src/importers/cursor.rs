//! Cursor importer.
//!
//! Cursor keeps its Composer/chat history in the global-state SQLite database
//! (`<User>/globalStorage/state.vscdb`). Two generations exist:
//!
//! - **0.45+** — `cursorDiskKV`: `composerData:<composerId>` rows describe the
//!   conversation and `bubbleId:<composerId>:<bubbleId>` rows hold individual
//!   messages (`type` `1` = user, `2` = assistant, `text`, `createdAt`).
//! - **Older** — `ItemTable` key
//!   `workbench.panel.aichat.view.aichat.chatdata` with
//!   `{ tabs: [{ id, chatTitle, bubbles: [{ type, text, timingInfo }] }] }`.
//!
//! The database is opened through [`ReadOnlyDb`] so a running Cursor instance
//! never blocks on the WAL; when needed the file (and its sidecars) is copied
//! to a temporary snapshot first. Cursor exposes no export flow, so this is
//! import-only.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::types::Value as SqlValue;
use serde_json::{Map, Value};
use walkdir::WalkDir;

use crate::error::{ChatistoryError, Result};
use crate::ingest::{IngestConversationPayload, IngestMessage, MessageRole, Platform, SourceType};
use crate::util::{now_millis, truncate_title};
use crate::vault::Vault;
use crate::watchers::common::{first_user_title, table_exists, time_millis, ReadOnlyDb};

use super::{ingest_payload, ImportReport};

const MAX_SCAN_DEPTH: usize = 6;
const CURSOR_CHATDATA_KEY: &str = "workbench.panel.aichat.view.aichat.chatdata";

pub fn import(path: &Path, vault: &Vault) -> Result<ImportReport> {
    let database_path = find_database(path)?;
    let mut report = ImportReport::new(Platform::Cursor, path);
    let database = ReadOnlyDb::open(&database_path)?;
    let modified = fs::metadata(&database_path)
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or_else(now_millis);

    let mut conversations = read_disk_kv(&database, modified)?;
    if conversations.is_empty() {
        conversations = read_item_table(&database, modified)?;
    }

    for (payload, prepared) in conversations {
        report.conversations_seen += 1;
        if let Err(error) = ingest_payload(vault, &payload, &prepared, &mut report) {
            report.skipped += 1;
            report.record_error(format!("{}: {error}", payload.external_id));
        }
    }

    if report.conversations_seen == 0 && report.errors.is_empty() {
        return Err(ChatistoryError::NotFound(format!(
            "no Cursor chat history inside {}",
            database_path.display()
        )));
    }

    Ok(report)
}

fn find_database(path: &Path) -> Result<PathBuf> {
    if !path.exists() {
        return Err(ChatistoryError::NotFound(path.display().to_string()));
    }
    if path.is_file() {
        return Ok(path.to_path_buf());
    }

    let direct = path.join("User").join("globalStorage").join("state.vscdb");
    if direct.is_file() {
        return Ok(direct);
    }
    let local = path.join("globalStorage").join("state.vscdb");
    if local.is_file() {
        return Ok(local);
    }

    let mut candidates: Vec<PathBuf> = WalkDir::new(path)
        .min_depth(1)
        .max_depth(MAX_SCAN_DEPTH)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.eq_ignore_ascii_case("state.vscdb"))
        })
        .map(|entry| entry.path().to_path_buf())
        .collect();
    candidates.sort();
    candidates
        .into_iter()
        .next()
        .ok_or_else(|| ChatistoryError::NotFound(format!("state.vscdb inside {}", path.display())))
}

/// Decode a `cursorDiskKV`/`ItemTable` value, which may be TEXT or BLOB JSON.
fn sql_json(value: SqlValue) -> Option<Value> {
    match value {
        SqlValue::Text(text) => serde_json::from_str(&text).ok(),
        SqlValue::Blob(bytes) => serde_json::from_slice(&bytes).ok(),
        _ => None,
    }
}

fn read_disk_kv(
    database: &ReadOnlyDb,
    modified: i64,
) -> Result<Vec<(IngestConversationPayload, Vec<crate::ingest::PreparedAsset>)>> {
    if !table_exists(&database.conn, "cursorDiskKV") {
        return Ok(Vec::new());
    }

    let mut composers: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    {
        let mut statement = database
            .conn
            .prepare("SELECT key, value FROM cursorDiskKV WHERE key LIKE 'composerData:%'")
            .map_err(sql_error)?;
        let rows = statement
            .query_map([], |row| {
                let key: String = row.get(0)?;
                let value: SqlValue = row.get(1)?;
                Ok((key, value))
            })
            .map_err(sql_error)?;
        for row in rows.flatten() {
            let (key, value) = row;
            let Some(Value::Object(object)) = sql_json(value) else {
                continue;
            };
            let id = key
                .strip_prefix("composerData:")
                .map(str::to_string)
                .or_else(|| {
                    object
                        .get("composerId")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                });
            if let Some(id) = id.filter(|id| !id.trim().is_empty()) {
                composers.insert(id, object);
            }
        }
    }
    if composers.is_empty() {
        return Ok(Vec::new());
    }

    let mut bubbles: BTreeMap<String, Vec<Map<String, Value>>> = BTreeMap::new();
    {
        let mut statement = database
            .conn
            .prepare("SELECT key, value FROM cursorDiskKV WHERE key LIKE 'bubbleId:%'")
            .map_err(sql_error)?;
        let rows = statement
            .query_map([], |row| {
                let key: String = row.get(0)?;
                let value: SqlValue = row.get(1)?;
                Ok((key, value))
            })
            .map_err(sql_error)?;
        for row in rows.flatten() {
            let (key, value) = row;
            let Some(Value::Object(object)) = sql_json(value) else {
                continue;
            };
            let composer_id = key
                .strip_prefix("bubbleId:")
                .and_then(|rest| rest.split_once(':'))
                .map(|(composer_id, _)| composer_id.to_string())
                .or_else(|| {
                    object
                        .get("composerId")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                });
            if let Some(composer_id) = composer_id {
                bubbles.entry(composer_id).or_default().push(object);
            }
        }
    }

    let mut conversations = Vec::new();
    for (composer_id, composer) in composers {
        let mut raw_messages: Vec<Map<String, Value>> = Vec::new();
        if let Some(conversation) = composer.get("conversation").and_then(Value::as_array) {
            for entry in conversation {
                if let Some(entry) = entry.as_object() {
                    raw_messages.push(entry.clone());
                }
            }
        }
        if raw_messages.is_empty() {
            if let Some(entries) = bubbles.remove(&composer_id) {
                raw_messages = entries;
            }
        }
        // Bubbles are keyed by `<composerId>:<bubbleId>`; SQLite sorts keys
        // lexicographically, so order by creation time when available.
        raw_messages.sort_by_key(|message| {
            message
                .get("createdAt")
                .or_else(|| {
                    message
                        .get("timingInfo")
                        .and_then(|info| info.get("clientStartTime"))
                })
                .and_then(Value::as_i64)
                .unwrap_or(0)
        });

        if let Some(payload) = build_payload(&composer_id, composer, &raw_messages, modified) {
            conversations.push((payload, Vec::new()));
        }
    }

    Ok(conversations)
}

fn read_item_table(
    database: &ReadOnlyDb,
    modified: i64,
) -> Result<Vec<(IngestConversationPayload, Vec<crate::ingest::PreparedAsset>)>> {
    if !table_exists(&database.conn, "ItemTable") {
        return Ok(Vec::new());
    }
    let raw: Option<SqlValue> = database
        .conn
        .query_row(
            "SELECT value FROM ItemTable WHERE key = ?1",
            [CURSOR_CHATDATA_KEY],
            |row| row.get(0),
        )
        .ok();
    let Some(Value::Object(chatdata)) = raw.and_then(sql_json) else {
        return Ok(Vec::new());
    };

    let mut conversations = Vec::new();
    for (index, tab) in chatdata
        .get("tabs")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .enumerate()
    {
        let Some(tab) = tab.as_object() else {
            continue;
        };
        let tab_id = tab
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("tab-{index}"));
        let raw_messages: Vec<Map<String, Value>> = tab
            .get("bubbles")
            .and_then(Value::as_array)
            .map(|bubbles| {
                bubbles
                    .iter()
                    .filter_map(Value::as_object)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if let Some(payload) = build_payload(&tab_id, tab.clone(), &raw_messages, modified) {
            conversations.push((payload, Vec::new()));
        }
    }
    Ok(conversations)
}

fn build_payload(
    external_id: &str,
    metadata: Map<String, Value>,
    raw_messages: &[Map<String, Value>],
    modified: i64,
) -> Option<IngestConversationPayload> {
    if raw_messages.is_empty() {
        return None;
    }

    let model = metadata
        .get("model")
        .or_else(|| metadata.get("modelConfig"))
        .and_then(|value| match value {
            Value::String(model) => Some(model.clone()),
            Value::Object(object) => object
                .get("modelName")
                .or_else(|| object.get("model"))
                .and_then(Value::as_str)
                .map(str::to_string),
            _ => None,
        });

    let mut messages: Vec<IngestMessage> = Vec::new();
    let mut previous: Option<String> = None;
    for (index, message) in raw_messages.iter().enumerate() {
        let text = message
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let thinking = message
            .get("thinking")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        if text.is_empty() && thinking.is_none() {
            continue;
        }

        let id = message
            .get("bubbleId")
            .or_else(|| message.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("{external_id}:msg-{index}"));
        if messages
            .iter()
            .any(|existing| existing.external_message_id == id)
        {
            continue;
        }
        let created = message
            .get("createdAt")
            .or_else(|| {
                message
                    .get("timingInfo")
                    .and_then(|info| info.get("clientStartTime"))
            })
            .and_then(time_millis)
            .unwrap_or(modified);

        messages.push(IngestMessage {
            external_message_id: id.clone(),
            external_parent_id: previous.clone(),
            role: cursor_role(message.get("type")),
            content_markdown: text.to_string(),
            thinking_markdown: thinking.map(str::to_string),
            model_slug: None,
            created_at: created,
            assets: Vec::new(),
            raw_payload_json: None,
        });
        previous = Some(id);
    }

    if messages.is_empty() {
        return None;
    }

    let first_created = messages
        .iter()
        .map(|message| message.created_at)
        .filter(|value| *value > 0)
        .min()
        .unwrap_or(modified);
    let last_created = messages
        .iter()
        .map(|message| message.created_at)
        .filter(|value| *value > 0)
        .max()
        .unwrap_or(first_created);
    let created_at = metadata
        .get("createdAt")
        .and_then(time_millis)
        .unwrap_or(first_created);
    let updated_at = metadata
        .get("lastUpdatedAt")
        .or_else(|| metadata.get("updatedAt"))
        .and_then(time_millis)
        .unwrap_or(last_created)
        .max(created_at);

    let title = metadata
        .get("name")
        .or_else(|| metadata.get("chatTitle"))
        .and_then(Value::as_str)
        .map(|title| truncate_title(title, 120))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| first_user_title(&messages, "Cursor chat"));

    let mut payload_metadata = Map::new();
    payload_metadata.insert("origin".into(), Value::from("cursor_import"));
    payload_metadata.insert("composerId".into(), Value::from(external_id));

    Some(IngestConversationPayload {
        schema_version: 1,
        platform: Platform::Cursor,
        source_type: SourceType::BulkImport,
        external_id: external_id.to_string(),
        title,
        model_slug: model,
        workspace_path: None,
        created_at,
        updated_at,
        metadata: payload_metadata,
        messages,
        replace_messages: false,
    })
}

/// Cursor bubble types: `1` = user, `2` = assistant.
fn cursor_role(value: Option<&Value>) -> MessageRole {
    match value {
        Some(Value::Number(number)) if number.as_i64() == Some(2) => MessageRole::Assistant,
        Some(Value::String(text)) => match text.trim().to_ascii_lowercase().as_str() {
            "assistant" | "ai" | "bot" => MessageRole::Assistant,
            "system" => MessageRole::System,
            "tool" => MessageRole::Tool,
            _ => MessageRole::User,
        },
        _ => MessageRole::User,
    }
}

fn sql_error(error: rusqlite::Error) -> ChatistoryError {
    ChatistoryError::InvalidPayload(format!("cursor database: {error}"))
}
