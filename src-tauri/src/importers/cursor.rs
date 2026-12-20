//! Cursor importer & shared parser.
//!
//! Cursor keeps its Composer/chat history in `state.vscdb` under
//! `<User>/globalStorage/state.vscdb` (0.45+) and legacy
//! `<User>/workspaceStorage/<hash>/state.vscdb`.
//!
//! - **0.45+** — `cursorDiskKV`: `composerData:<composerId>` rows describe the
//!   conversation (with `fullConversationHeadersOnly` giving authoritative
//!   bubble ordering) and `bubbleId:<composerId>:<bubbleId>` rows hold messages
//!   (`type`: `1` = user, `2` = assistant, `text`, `richText`, `thinking` string
//!   or `{ text }`, `toolFormerData`, `codeBlocks`, `createdAt` int or ISO string).
//! - **Older** — `ItemTable` key
//!   `workbench.panel.aichat.view.aichat.chatdata` with
//!   `{ tabs: [{ id, chatTitle, bubbles: [...] }] }`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::types::Value as SqlValue;
use serde_json::{Map, Value};
use walkdir::WalkDir;

use crate::error::{ChatistoryError, Result};
use crate::ingest::{
    IngestConversationPayload, IngestMessage, MessageRole, Platform, PreparedAsset, SourceType,
};
use crate::util::{now_millis, truncate_title};
use crate::vault::Vault;
use crate::watchers::common::{first_user_title, table_exists, time_millis, ReadOnlyDb};

use super::{ingest_payload, ImportReport};

const MAX_SCAN_DEPTH: usize = 6;
const CURSOR_CHATDATA_KEY: &str = "workbench.panel.aichat.view.aichat.chatdata";

pub fn import(path: &Path, vault: &Vault) -> Result<ImportReport> {
    let databases = find_databases(path)?;
    let mut report = ImportReport::new(Platform::Cursor, path);
    let mut seen_ids = HashSet::new();

    for database_path in databases {
        let conversations = match read_cursor_db(&database_path, SourceType::BulkImport) {
            Ok(items) => items,
            Err(error) => {
                report.record_error(format!("{}: {error}", database_path.display()));
                continue;
            }
        };

        for (payload, prepared) in conversations {
            if !seen_ids.insert(payload.external_id.clone()) {
                continue;
            }
            report.conversations_seen += 1;
            if let Err(error) = ingest_payload(vault, &payload, &prepared, &mut report) {
                report.skipped += 1;
                report.record_error(format!("{}: {error}", payload.external_id));
            }
        }
    }

    if report.conversations_seen == 0 && report.errors.is_empty() {
        return Err(ChatistoryError::NotFound(format!(
            "no Cursor chat history inside {}",
            path.display()
        )));
    }

    Ok(report)
}

/// Read all Cursor conversations inside a single `state.vscdb` file.
pub(crate) fn read_cursor_db(
    database_path: &Path,
    source_type: SourceType,
) -> Result<Vec<(IngestConversationPayload, Vec<PreparedAsset>)>> {
    let database = ReadOnlyDb::open(database_path)?;
    let modified = fs::metadata(database_path)
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or_else(now_millis);

    let mut conversations = read_disk_kv(&database, modified, source_type)?;
    if conversations.is_empty() {
        conversations = read_item_table(&database, modified, source_type)?;
    }
    Ok(conversations)
}

fn find_databases(path: &Path) -> Result<Vec<PathBuf>> {
    if !path.exists() {
        return Err(ChatistoryError::NotFound(path.display().to_string()));
    }
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }

    let mut found = Vec::new();
    let direct = path.join("User").join("globalStorage").join("state.vscdb");
    if direct.is_file() {
        found.push(direct);
    }
    let local = path.join("globalStorage").join("state.vscdb");
    if local.is_file() && !found.contains(&local) {
        found.push(local);
    }

    // Also include legacy per-workspace `workspaceStorage/<hash>/state.vscdb`.
    for entry in WalkDir::new(path)
        .min_depth(1)
        .max_depth(MAX_SCAN_DEPTH)
        .into_iter()
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.eq_ignore_ascii_case("state.vscdb"))
        {
            let candidate = entry.path().to_path_buf();
            if !found.contains(&candidate) {
                found.push(candidate);
            }
        }
    }

    if found.is_empty() {
        return Err(ChatistoryError::NotFound(format!(
            "state.vscdb inside {}",
            path.display()
        )));
    }
    found.sort();
    Ok(found)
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
    source_type: SourceType,
) -> Result<Vec<(IngestConversationPayload, Vec<PreparedAsset>)>> {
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

    let mut bubbles_by_composer: BTreeMap<String, HashMap<String, Map<String, Value>>> =
        BTreeMap::new();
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
            let Some(Value::Object(mut object)) = sql_json(value) else {
                continue;
            };
            let mut rest_parts = key.strip_prefix("bubbleId:").and_then(|r| r.split_once(':'));
            let composer_id = rest_parts
                .map(|(cid, _)| cid.to_string())
                .or_else(|| {
                    object
                        .get("composerId")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                });
            let bubble_id = rest_parts
                .take()
                .map(|(_, bid)| bid.to_string())
                .or_else(|| {
                    object
                        .get("bubbleId")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                });
            if let (Some(composer_id), Some(bubble_id)) = (composer_id, bubble_id) {
                object
                    .entry("bubbleId".to_string())
                    .or_insert_with(|| Value::String(bubble_id.clone()));
                bubbles_by_composer
                    .entry(composer_id)
                    .or_default()
                    .insert(bubble_id, object);
            }
        }
    }

    let mut conversations = Vec::new();
    for (composer_id, composer) in composers {
        let mut raw_messages: Vec<Map<String, Value>> = Vec::new();
        let composer_bubbles = bubbles_by_composer.remove(&composer_id).unwrap_or_default();

        // Cursor 0.45+ stores authoritative order in `fullConversationHeadersOnly`.
        if let Some(headers) = composer
            .get("fullConversationHeadersOnly")
            .and_then(Value::as_array)
        {
            for header in headers {
                let Some(bid) = header.get("bubbleId").and_then(Value::as_str) else {
                    continue;
                };
                if let Some(bubble) = composer_bubbles.get(bid) {
                    raw_messages.push(bubble.clone());
                }
            }
        }

        // Legacy/embedded `conversation[]` array — only use if it has real text.
        if raw_messages.is_empty() {
            if let Some(conversation) = composer.get("conversation").and_then(Value::as_array) {
                let embedded: Vec<Map<String, Value>> = conversation
                    .iter()
                    .filter_map(Value::as_object)
                    .cloned()
                    .collect();
                let has_content = embedded.iter().any(|m| {
                    m.get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|t| !t.trim().is_empty())
                        || m.get("rawText")
                            .and_then(Value::as_str)
                            .is_some_and(|t| !t.trim().is_empty())
                        || m.get("richText").is_some()
                        || m.get("toolFormerData").is_some()
                });
                if has_content {
                    raw_messages = embedded;
                }
            }
        }

        // Fallback: all `bubbleId:<composerId>:*` rows sorted by normalized timestamp.
        if raw_messages.is_empty() && !composer_bubbles.is_empty() {
            let mut entries: Vec<Map<String, Value>> = composer_bubbles.into_values().collect();
            entries.sort_by(|left, right| {
                let lt = message_timestamp(left).unwrap_or(0);
                let rt = message_timestamp(right).unwrap_or(0);
                lt.cmp(&rt).then_with(|| {
                    let li = left
                        .get("bubbleId")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let ri = right
                        .get("bubbleId")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    li.cmp(ri)
                })
            });
            raw_messages = entries;
        }

        if let Some(payload) =
            build_payload(&composer_id, composer, &raw_messages, modified, source_type)
        {
            conversations.push((payload, Vec::new()));
        }
    }

    Ok(conversations)
}

fn read_item_table(
    database: &ReadOnlyDb,
    modified: i64,
    source_type: SourceType,
) -> Result<Vec<(IngestConversationPayload, Vec<PreparedAsset>)>> {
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
        if let Some(payload) =
            build_payload(&tab_id, tab.clone(), &raw_messages, modified, source_type)
        {
            conversations.push((payload, Vec::new()));
        }
    }
    Ok(conversations)
}

fn message_timestamp(message: &Map<String, Value>) -> Option<i64> {
    message
        .get("createdAt")
        .or_else(|| {
            message
                .get("timingInfo")
                .and_then(|info| info.get("clientStartTime"))
        })
        .and_then(time_millis)
}

fn extract_thinking(message: &Map<String, Value>) -> Option<String> {
    let raw = message.get("thinking")?;
    let text = match raw {
        Value::String(text) => text.trim().to_string(),
        Value::Object(obj) => obj
            .get("text")
            .or_else(|| obj.get("thinking"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string(),
        _ => String::new(),
    };
    (!text.is_empty()).then_some(text)
}

fn extract_lexical_text(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(obj) => {
            if let Some(text) = obj.get("text").and_then(Value::as_str) {
                if !text.is_empty() {
                    out.push(text.to_string());
                }
            }
            if let Some(Value::Array(children)) = obj.get("children") {
                for child in children {
                    extract_lexical_text(child, out);
                }
                if matches!(
                    obj.get("type").and_then(Value::as_str),
                    Some("paragraph" | "heading" | "listitem")
                ) {
                    out.push("\n".to_string());
                }
            }
            if let Some(root) = obj.get("root") {
                extract_lexical_text(root, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                extract_lexical_text(item, out);
            }
        }
        _ => {}
    }
}

fn extract_message_markdown(message: &Map<String, Value>) -> String {
    let mut parts = Vec::new();

    let mut base_text = message
        .get("text")
        .or_else(|| message.get("rawText"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();

    if base_text.is_empty() {
        if let Some(rich) = message.get("richText") {
            let parsed = match rich {
                Value::String(s) => serde_json::from_str::<Value>(s).ok(),
                other => Some(other.clone()),
            };
            if let Some(tree) = parsed {
                let mut chunks = Vec::new();
                extract_lexical_text(&tree, &mut chunks);
                base_text = chunks.join("").trim().to_string();
            }
        }
    }

    if !base_text.is_empty() {
        parts.push(base_text);
    }

    if let Some(tool) = message.get("toolFormerData").and_then(Value::as_object) {
        let name = tool
            .get("name")
            .or_else(|| tool.get("tool"))
            .and_then(Value::as_str)
            .unwrap_or("tool");
        let params = tool
            .get("params")
            .or_else(|| tool.get("rawArgs"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let result = tool
            .get("result")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let mut block = format!("**Tool: `{name}`**");
        if !params.is_empty() {
            block.push_str(&format!("\n\n```json\n{params}\n```"));
        }
        if !result.is_empty() {
            let clipped = if result.chars().count() > 8000 {
                let head: String = result.chars().take(8000).collect();
                format!("{head}\n…(truncated)")
            } else {
                result.to_string()
            };
            block.push_str(&format!("\n\n**Result**\n\n```\n{clipped}\n```"));
        }
        parts.push(block);
    }

    if let Some(blocks) = message.get("codeBlocks").and_then(Value::as_array) {
        for block in blocks {
            let Some(block) = block.as_object() else {
                continue;
            };
            let code = block
                .get("code")
                .or_else(|| block.get("content"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if code.trim().is_empty() {
                continue;
            }
            let lang = block
                .get("lang")
                .or_else(|| block.get("languageId"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !parts.iter().any(|p| p.contains(code.trim())) {
                parts.push(format!("```{lang}\n{code}\n```"));
            }
        }
    }

    parts.join("\n\n").trim().to_string()
}

fn build_payload(
    external_id: &str,
    metadata: Map<String, Value>,
    raw_messages: &[Map<String, Value>],
    modified: i64,
    source_type: SourceType,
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
        let text = extract_message_markdown(message);
        let thinking = extract_thinking(message);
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
        let created = message_timestamp(message).unwrap_or(modified);

        messages.push(IngestMessage {
            external_message_id: id.clone(),
            external_parent_id: previous.clone(),
            role: cursor_role(message.get("type")),
            content_markdown: text,
            thinking_markdown: thinking,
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
    payload_metadata.insert(
        "origin".into(),
        Value::from(match source_type {
            SourceType::DesktopWatcher => "cursor_watcher",
            _ => "cursor_import",
        }),
    );
    payload_metadata.insert("composerId".into(), Value::from(external_id));

    Some(IngestConversationPayload {
        schema_version: 1,
        platform: Platform::Cursor,
        source_type,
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
