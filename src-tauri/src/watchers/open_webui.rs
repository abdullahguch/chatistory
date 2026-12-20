//! Open WebUI adapter (`<data dir>/webui.db`).
//!
//! Open WebUI keeps chats in a SQLite database. Recent releases store one row
//! per message in `chat_message`; older releases nest the whole tree in the
//! `chat` JSON column (`history.messages` + `parentId`). Both shapes are read
//! here and mapped onto the canonical tree.
//!
//! The database is opened read-only. When the live file is locked or needs WAL
//! recovery, a snapshot of the database plus its `-wal`/`-shm` sidecars is
//! opened instead, so Chatistory never writes to another application's data.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde_json::{Map, Value};

use crate::error::{ChatistoryError, Result};
use crate::ingest::{
    AssetType, IngestConversationPayload, IngestMessage, Platform, PreparedAsset, SourceType,
};
use crate::util::truncate_title;
use crate::vault::Vault;

use super::common::{
    first_user_title, local_file_asset, normalize_epoch_millis, render_content_with, role_from,
    table_exists, time_millis, url_asset, ReadOnlyDb, RenderedContent,
};
use super::AdapterScan;

pub const DB_NAME: &str = "webui.db";
const GENERIC_TITLES: [&str; 3] = ["new chat", "untitled", "new conversation"];

/// Conversation id → last ingested `updated_at`, so a WAL write that touches
/// one chat does not re-ingest the whole library.
static SEEN: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();

fn seen_cache() -> &'static Mutex<HashMap<String, i64>> {
    SEEN.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn is_relevant(root: &Path, path: &Path) -> bool {
    if !path.starts_with(root) {
        return false;
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| name == DB_NAME || name.starts_with(&format!("{DB_NAME}-")))
        .unwrap_or(false)
}

pub fn database_path(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    if name == DB_NAME {
        return Some(path.to_path_buf());
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        if let Some(base) = name.strip_suffix(suffix) {
            if base == DB_NAME {
                return Some(path.with_file_name(base));
            }
        }
    }
    None
}

pub fn scan_root(vault: &Vault, root: &Path) -> AdapterScan {
    let mut scan = AdapterScan::default();
    let db_path = if root.join(DB_NAME).is_file() {
        root.join(DB_NAME)
    } else if root.join("data").join(DB_NAME).is_file() {
        root.join("data").join(DB_NAME)
    } else {
        return scan;
    };
    match ingest_database(vault, &db_path, true) {
        Ok((conversations, messages)) => {
            scan.conversations = conversations;
            scan.messages = messages;
        }
        Err(error) => scan.record_error(format!("{}: {error}", db_path.display())),
    }
    scan
}

pub fn ingest_file(vault: &Vault, path: &Path) -> Result<(u64, u64)> {
    let Some(db_path) = database_path(path) else {
        return Ok((0, 0));
    };
    ingest_database(vault, &db_path, true)
}

pub fn ingest_database(vault: &Vault, db_path: &Path, only_changed: bool) -> Result<(u64, u64)> {
    let conversations = read_conversations(db_path)?;
    let data_dir = db_path.parent().unwrap_or(db_path);
    let mut ingested = 0u64;
    let mut messages = 0u64;

    for conversation in conversations {
        let key = format!(
            "{}::{}::{}::{}",
            vault.root().display(),
            db_path.display(),
            conversation.payload.external_id,
            conversation.payload.messages.len()
        );
        if only_changed {
            let seen = seen_cache()
                .lock()
                .map(|seen| seen.get(&key).copied())
                .unwrap_or(None);
            if seen == Some(conversation.updated_at) {
                continue;
            }
        }

        let outcome = crate::ingest::process_payload(vault.db(), &conversation.payload)?;
        if !conversation.prepared.is_empty() {
            crate::ingest::persist_payload_assets(
                vault,
                &conversation.payload,
                &conversation.prepared,
            )?;
        }
        if let Ok(mut seen) = seen_cache().lock() {
            seen.insert(key, conversation.updated_at);
        }
        ingested += 1;
        messages += (outcome.inserted_messages + outcome.updated_messages) as u64;
    }

    let _ = data_dir;
    Ok((ingested, messages))
}

pub struct ParsedConversation {
    pub payload: IngestConversationPayload,
    pub prepared: Vec<PreparedAsset>,
    pub updated_at: i64,
}

/// Read every chat from the database. Used by both the watcher (which filters
/// on `updated_at`) and the bulk importer (which takes everything).
pub fn read_conversations(db_path: &Path) -> Result<Vec<ParsedConversation>> {
    let db = ReadOnlyDb::open(db_path)?;
    read_from_connection(&db, db_path)
}

fn read_from_connection(db: &ReadOnlyDb, db_path: &Path) -> Result<Vec<ParsedConversation>> {
    if !table_exists(&db.conn, "chat") {
        return Err(ChatistoryError::InvalidPayload(format!(
            "{} has no `chat` table; is this an Open WebUI database?",
            db_path.display()
        )));
    }

    let data_dir = db_path.parent().unwrap_or(db_path).to_path_buf();
    let file_paths = read_file_paths(db, &data_dir);
    let has_messages_table = table_exists(&db.conn, "chat_message");
    let mut messages_by_chat: HashMap<String, Vec<StoredMessage>> = HashMap::new();
    if has_messages_table {
        messages_by_chat = read_chat_messages(db)?;
    }

    let mut statement = db
        .conn
        .prepare("SELECT id, title, chat, created_at, updated_at FROM chat")
        .map_err(sql_error)?;
    let mut rows = statement.query([]).map_err(sql_error)?;
    let mut out = Vec::new();

    while let Some(row) = rows.next().map_err(sql_error)? {
        let chat_id: String = row.get(0).map_err(sql_error)?;
        let title: Option<String> = row.get(1).ok();
        let chat_json: Option<String> = row.get(2).ok();
        let created_at: Option<i64> = row
            .get::<_, Option<i64>>(3)
            .ok()
            .flatten()
            .map(normalize_epoch_millis);
        let updated_at: Option<i64> = row
            .get::<_, Option<i64>>(4)
            .ok()
            .flatten()
            .map(normalize_epoch_millis);

        let chat_value = chat_json
            .as_deref()
            .and_then(|text| serde_json::from_str::<Value>(text).ok());
        let chat_object = chat_value.as_ref().and_then(Value::as_object);

        let stored = match messages_by_chat.remove(&chat_id) {
            Some(messages) if !messages.is_empty() => messages,
            _ => messages_from_json(chat_object),
        };
        if stored.is_empty() {
            continue;
        }

        if let Some(conversation) = build_conversation(
            &chat_id,
            title.as_deref(),
            chat_object,
            stored,
            created_at,
            updated_at,
            &file_paths,
        ) {
            out.push(conversation);
        }
    }

    Ok(out)
}

fn read_file_paths(db: &ReadOnlyDb, data_dir: &Path) -> HashMap<String, PathBuf> {
    let mut paths = HashMap::new();
    if !table_exists(&db.conn, "file") {
        return paths;
    }
    let Ok(mut statement) = db.conn.prepare("SELECT id, path, filename FROM file") else {
        return paths;
    };
    let Ok(mut rows) = statement.query([]) else {
        return paths;
    };
    while let Ok(Some(row)) = rows.next() {
        let Ok(id) = row.get::<_, String>(0) else {
            continue;
        };
        let path: Option<String> = row.get(1).ok();
        let file_name: Option<String> = row.get(2).ok();
        let resolved = path
            .as_deref()
            .map(|path| resolve_upload_path(data_dir, path))
            .or_else(|| {
                file_name
                    .as_deref()
                    .map(|name| data_dir.join("uploads").join(name))
            })
            .filter(|candidate| candidate.is_file());
        if let Some(resolved) = resolved {
            paths.insert(id, resolved);
        }
    }
    paths
}

fn resolve_upload_path(data_dir: &Path, path: &str) -> PathBuf {
    let raw = PathBuf::from(path);
    if raw.is_absolute() && raw.is_file() {
        return raw;
    }
    let normalized = path.trim_start_matches("./").trim_start_matches('/');
    let direct = data_dir.join(normalized);
    if direct.is_file() {
        return direct;
    }
    let uploads = data_dir.join("uploads").join(normalized);
    if uploads.is_file() {
        return uploads;
    }
    if let Some(base) = raw.file_name() {
        let by_base = data_dir.join("uploads").join(base);
        if by_base.is_file() {
            return by_base;
        }
        let nested_base = data_dir.join("data").join("uploads").join(base);
        if nested_base.is_file() {
            return nested_base;
        }
    }
    uploads
}

struct StoredMessage {
    id: String,
    parent_id: Option<String>,
    role: String,
    content: Value,
    files: Option<Value>,
    model: Option<String>,
    created_at: Option<i64>,
}

fn read_chat_messages(db: &ReadOnlyDb) -> Result<HashMap<String, Vec<StoredMessage>>> {
    let columns = table_columns(db, "chat_message");
    // Recent versions add columns over time; only select what this database
    // actually has so an older schema still imports.
    let mut select: Vec<&str> = Vec::new();
    for column in [
        "chat_id",
        "id",
        "parent_id",
        "role",
        "content",
        "model_id",
        "created_at",
        "files",
    ] {
        if columns.contains(column) {
            select.push(column);
        }
    }
    if !select.contains(&"chat_id") || !select.contains(&"id") {
        return Ok(HashMap::new());
    }
    let sql = format!("SELECT {} FROM chat_message", select.join(", "));
    let index_of = |name: &str| select.iter().position(|column| *column == name);

    let mut statement = db.conn.prepare(&sql).map_err(sql_error)?;
    let mut rows = statement.query([]).map_err(sql_error)?;
    let mut grouped: HashMap<String, Vec<StoredMessage>> = HashMap::new();

    while let Some(row) = rows.next().map_err(sql_error)? {
        let Ok(chat_id) = row.get::<_, String>(0) else {
            continue;
        };
        let Some(id_index) = index_of("id") else {
            continue;
        };
        let Ok(id) = row.get::<_, String>(id_index) else {
            continue;
        };
        let parent_id: Option<String> = index_of("parent_id")
            .and_then(|index| row.get::<_, Option<String>>(index).ok())
            .flatten();
        let role: String = index_of("role")
            .and_then(|index| row.get::<_, Option<String>>(index).ok())
            .flatten()
            .unwrap_or_default();
        let content: Value = index_of("content")
            .and_then(|index| row.get::<_, Option<String>>(index).ok())
            .flatten()
            .map(|text| serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text)))
            .unwrap_or(Value::Null);
        let model: Option<String> = index_of("model_id")
            .and_then(|index| row.get::<_, Option<String>>(index).ok())
            .flatten();
        let created_at: Option<i64> = index_of("created_at")
            .and_then(|index| row.get::<_, Option<i64>>(index).ok())
            .flatten()
            .map(normalize_epoch_millis);
        let files: Option<Value> = index_of("files")
            .and_then(|index| row.get::<_, Option<String>>(index).ok())
            .flatten()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());

        grouped.entry(chat_id).or_default().push(StoredMessage {
            id,
            parent_id,
            role: role_from(&role).as_str().to_string(),
            content,
            files,
            model,
            created_at,
        });
    }

    Ok(grouped)
}

fn table_columns(db: &ReadOnlyDb, table: &str) -> HashSet<String> {
    let sql = format!("PRAGMA table_info({table})");
    let Ok(mut statement) = db.conn.prepare(&sql) else {
        return HashSet::new();
    };
    let Ok(mut rows) = statement.query([]) else {
        return HashSet::new();
    };
    let mut columns = HashSet::new();
    while let Ok(Some(row)) = rows.next() {
        if let Ok(name) = row.get::<_, String>(1) {
            columns.insert(name);
        }
    }
    columns
}

fn messages_from_json(chat: Option<&Map<String, Value>>) -> Vec<StoredMessage> {
    let Some(chat) = chat else {
        return Vec::new();
    };
    let history_messages = chat
        .get("history")
        .and_then(Value::as_object)
        .and_then(|history| history.get("messages"));
    let messages = history_messages.or_else(|| chat.get("messages"));

    let mut out = Vec::new();
    match messages {
        Some(Value::Object(map)) => {
            for (key, value) in map {
                if let Some(message) = stored_message_from_json(value, key) {
                    out.push(message);
                }
            }
        }
        Some(Value::Array(items)) => {
            for (index, value) in items.iter().enumerate() {
                if let Some(message) = stored_message_from_json(value, &format!("message-{index}"))
                {
                    out.push(message);
                }
            }
        }
        _ => {}
    }
    out.sort_by_key(|message| (message.created_at.unwrap_or(0), message.id.clone()));
    out
}

fn stored_message_from_json(value: &Value, fallback_id: &str) -> Option<StoredMessage> {
    let object = value.as_object()?;
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| fallback_id.to_string());
    let mut files_val = object.get("files").cloned();
    if let Some(images) = object.get("images").and_then(Value::as_array) {
        let mut combined = match files_val.take() {
            Some(Value::Array(arr)) => arr,
            Some(other) => vec![other],
            None => Vec::new(),
        };
        for image in images {
            if let Some(url) = image.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                let mut entry = Map::new();
                entry.insert("url".to_string(), Value::String(url.to_string()));
                entry.insert("type".to_string(), Value::String("image".to_string()));
                combined.push(Value::Object(entry));
            }
        }
        if !combined.is_empty() {
            files_val = Some(Value::Array(combined));
        }
    }
    Some(StoredMessage {
        id,
        parent_id: object
            .get("parentId")
            .or_else(|| object.get("parent_id"))
            .and_then(Value::as_str)
            .map(str::to_string),
        role: role_from(object.get("role").and_then(Value::as_str).unwrap_or("user"))
            .as_str()
            .to_string(),
        content: object.get("content").cloned().unwrap_or(Value::Null),
        files: files_val,
        model: object
            .get("model")
            .or_else(|| object.get("modelName"))
            .and_then(Value::as_str)
            .map(str::to_string),
        created_at: object
            .get("timestamp")
            .or_else(|| object.get("created_at"))
            .and_then(time_millis),
    })
}

#[allow(clippy::too_many_arguments)]
fn build_conversation(
    chat_id: &str,
    title: Option<&str>,
    chat: Option<&Map<String, Value>>,
    stored: Vec<StoredMessage>,
    created_at: Option<i64>,
    updated_at: Option<i64>,
    file_paths: &HashMap<String, PathBuf>,
) -> Option<ParsedConversation> {
    let stored = order_by_parent(stored);
    let mut messages: Vec<IngestMessage> = Vec::new();
    let mut prepared: Vec<PreparedAsset> = Vec::new();
    let mut model = chat
        .and_then(|chat| chat.get("models"))
        .and_then(Value::as_array)
        .and_then(|models| models.first())
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut min_time: Option<i64> = None;
    let mut max_time: Option<i64> = None;

    for message in stored {
        let mut rendered = render_content_with(Some(&message.content), |block| {
            let id = block
                .get("id")
                .or_else(|| block.get("file_id"))
                .and_then(Value::as_str)?;
            file_paths
                .get(id)
                .and_then(|path| local_file_asset(path, AssetType::Image))
        });
        if let Some(files) = &message.files {
            append_file_assets(files, file_paths, &mut rendered);
        }
        if rendered.is_empty() {
            continue;
        }

        let timestamp = message.created_at.unwrap_or(0);
        if timestamp > 0 {
            min_time = Some(min_time.map_or(timestamp, |current| current.min(timestamp)));
            max_time = Some(max_time.map_or(timestamp, |current| current.max(timestamp)));
        }

        let role = role_from(&message.role);
        let text = if rendered.text.trim().is_empty() && rendered.thinking.is_some() {
            "*(reasoning only)*".to_string()
        } else {
            rendered.text_or_placeholder("_[image]_")
        };
        for (asset_index, content) in rendered.prepared {
            prepared.push(PreparedAsset {
                message_index: messages.len(),
                asset_index,
                content,
            });
        }
        if model.is_none() {
            model = message.model.clone();
        }

        messages.push(IngestMessage {
            external_message_id: message.id.clone(),
            // Parents outside this chat (or pruned by Open WebUI's edit tree)
            // become roots rather than dangling references.
            external_parent_id: message.parent_id.clone(),
            role,
            content_markdown: text,
            thinking_markdown: rendered.thinking,
            model_slug: None,
            created_at: timestamp.max(created_at.unwrap_or(0)),
            assets: rendered.assets,
            raw_payload_json: None,
        });
    }

    if messages.is_empty() {
        return None;
    }

    let created_at = created_at.or(min_time).unwrap_or(0);
    let updated_at = updated_at
        .or(max_time)
        .unwrap_or(created_at)
        .max(created_at);
    let title = title
        .map(str::trim)
        .filter(|title| {
            !title.is_empty() && !GENERIC_TITLES.contains(&title.to_ascii_lowercase().as_str())
        })
        .map(|title| truncate_title(title, 120))
        .unwrap_or_else(|| first_user_title(&messages, "Open WebUI chat"));

    let mut metadata = Map::new();
    metadata.insert(
        "origin".to_string(),
        Value::String("open_webui".to_string()),
    );
    metadata.insert("chat_id".to_string(), Value::String(chat_id.to_string()));

    Some(ParsedConversation {
        payload: IngestConversationPayload {
            schema_version: 1,
            platform: Platform::OpenWebUi,
            source_type: SourceType::DesktopWatcher,
            external_id: chat_id.to_string(),
            title,
            model_slug: model,
            workspace_path: None,
            created_at,
            updated_at,
            metadata,
            messages,
            replace_messages: false,
        },
        prepared,
        updated_at,
    })
}

fn append_file_assets(
    files: &Value,
    file_paths: &HashMap<String, PathBuf>,
    rendered: &mut RenderedContent,
) {
    let entries: Vec<&Value> = match files {
        Value::Array(items) => items.iter().collect(),
        Value::Object(map) => map.values().collect(),
        _ => return,
    };

    for entry in entries {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let raw_type = entry
            .get("content_type")
            .or_else(|| entry.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("image/png");
        let mime = if raw_type.contains('/') {
            raw_type
        } else if raw_type.eq_ignore_ascii_case("image") {
            "image/png"
        } else {
            "application/octet-stream"
        };
        let asset_type = if raw_type.eq_ignore_ascii_case("image") {
            AssetType::Image
        } else {
            AssetType::from_mime(mime)
        };

        if let Some(url) = entry.get("url").and_then(Value::as_str) {
            if let Some((asset, prepared)) = url_asset(url, rendered.assets.len(), asset_type) {
                rendered.push_asset(asset, prepared);
                continue;
            }
        }

        let file_id = entry
            .get("id")
            .or_else(|| entry.get("file_id"))
            .or_else(|| entry.get("file").and_then(|f| f.get("id")))
            .and_then(Value::as_str);
        if let Some(id) = file_id {
            if let Some((asset, prepared)) = file_paths
                .get(id)
                .and_then(|path| local_file_asset(path, asset_type))
            {
                rendered.push_asset(asset, prepared);
            }
        }
    }
}

/// Parents may appear after their children in the JSON map; emit parents first
/// while preserving timestamp order among siblings.
fn order_by_parent(mut messages: Vec<StoredMessage>) -> Vec<StoredMessage> {
    let ids: HashSet<String> = messages.iter().map(|message| message.id.clone()).collect();
    messages.sort_by_key(|message| (message.created_at.unwrap_or(0), message.id.clone()));

    let mut children: HashMap<String, Vec<usize>> = HashMap::new();
    let mut roots: Vec<usize> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        match message.parent_id.as_deref() {
            Some(parent) if ids.contains(parent) && parent != message.id => {
                children.entry(parent.to_string()).or_default().push(index);
            }
            _ => roots.push(index),
        }
    }

    let mut ordered = Vec::with_capacity(messages.len());
    let mut queue: VecDeque<usize> = roots.into_iter().collect();
    let mut visited = vec![false; messages.len()];
    while let Some(index) = queue.pop_front() {
        if visited[index] {
            continue;
        }
        visited[index] = true;
        ordered.push(index);
        if let Some(next) = children.get(&messages[index].id) {
            for &child in next {
                if !visited[child] {
                    queue.push_back(child);
                }
            }
        }
    }
    // Cycles or orphaned chains: keep the remaining messages in timestamp order.
    for (index, was_visited) in visited.iter().enumerate() {
        if !was_visited {
            ordered.push(index);
        }
    }

    let mut slots: Vec<Option<StoredMessage>> = messages.into_iter().map(Some).collect();
    ordered
        .into_iter()
        .filter_map(|index| slots[index].take())
        .collect()
}

fn sql_error(error: rusqlite::Error) -> ChatistoryError {
    ChatistoryError::InvalidPayload(format!("sqlite: {error}"))
}

/// Debug helper used by tests and diagnostics.
pub fn summarize(conversation: &ParsedConversation) -> String {
    serde_json::json!({
        "id": conversation.payload.external_id,
        "title": conversation.payload.title,
        "messages": conversation.payload.messages.len(),
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::{Connection, OptionalExtension};

    fn create_chat_db(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE chat (id TEXT PRIMARY KEY, title TEXT, chat TEXT, created_at INTEGER, updated_at INTEGER);
             CREATE TABLE chat_message (id TEXT PRIMARY KEY, chat_id TEXT, parent_id TEXT, role TEXT, content TEXT, model_id TEXT, created_at INTEGER, files TEXT);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO chat VALUES ('c1', 'New Chat', ?, 1751012639, 1751012700)",
            [serde_json::json!({ "models": ["llama3.2"] }).to_string()],
        )
        .unwrap();
        for (id, parent, role, content, created) in [
            ("m1", None, "user", "\"Hello\"", 1751012639),
            ("m2", Some("m1"), "assistant", "\"Hi!\"", 1751012645),
        ] {
            conn.execute(
                "INSERT INTO chat_message VALUES (?1, 'c1', ?2, ?3, ?4, 'llama3.2', ?5, NULL)",
                rusqlite::params![id, parent, role, content, created],
            )
            .unwrap();
        }
    }

    #[test]
    fn reads_chat_message_tables_and_titles_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join(DB_NAME);
        create_chat_db(&db);

        let conversations = read_conversations(&db).unwrap();
        assert_eq!(conversations.len(), 1);
        let conversation = &conversations[0];
        assert_eq!(conversation.payload.title, "Hello");
        assert_eq!(conversation.payload.messages.len(), 2);
        assert_eq!(conversation.payload.messages[0].external_message_id, "m1");
        assert_eq!(
            conversation.payload.messages[1]
                .external_parent_id
                .as_deref(),
            Some("m1")
        );
        assert_eq!(
            conversation.payload.messages[0].created_at,
            1_751_012_639_000
        );
    }

    #[test]
    fn reads_legacy_json_history() {
        let chat = serde_json::json!({
            "history": {
                "messages": {
                    "b": { "id": "b", "parentId": "a", "role": "assistant", "content": "second", "timestamp": 20 },
                    "a": { "id": "a", "parentId": null, "role": "user", "content": "first", "timestamp": 10 }
                },
                "currentId": "b"
            }
        });
        let object = chat.as_object().unwrap();
        let stored = messages_from_json(Some(object));
        assert_eq!(stored.len(), 2);
        assert_eq!(stored[0].id, "a");
        assert_eq!(stored[1].parent_id.as_deref(), Some("a"));
    }

    #[test]
    fn orders_children_before_later_rows() {
        let message = |id: &str, parent: Option<&str>, at: i64| StoredMessage {
            id: id.to_string(),
            parent_id: parent.map(str::to_string),
            role: "user".to_string(),
            content: Value::Null,
            files: None,
            model: None,
            created_at: Some(at),
        };
        let ordered = order_by_parent(vec![
            message("child", Some("root"), 5),
            message("root", None, 10),
            message("later", Some("child"), 1),
        ]);
        let ids: Vec<&str> = ordered.iter().map(|message| message.id.as_str()).collect();
        assert_eq!(ids, vec!["root", "child", "later"]);
    }

    #[test]
    fn detects_sidecar_paths() {
        assert_eq!(
            database_path(Path::new("/tmp/data/webui.db-wal")),
            Some(PathBuf::from("/tmp/data/webui.db"))
        );
        assert!(is_relevant(
            Path::new("/tmp/data"),
            Path::new("/tmp/data/webui.db")
        ));
        assert!(!is_relevant(
            Path::new("/tmp/data"),
            Path::new("/tmp/data/other.db")
        ));
    }

    #[test]
    fn renders_unknown_blocks_as_json_footer() {
        // `pretty_json` keeps unexpected provider payloads readable instead of
        // silently dropping the message.
        assert!(
            crate::watchers::common::pretty_json(&serde_json::json!({ "a": 1 })).contains("\"a\"")
        );
    }

    #[test]
    fn missing_database_reports_not_found() {
        let error = ReadOnlyDb::open(Path::new("/tmp/does-not-exist-webui.db")).unwrap_err();
        assert!(matches!(error, ChatistoryError::NotFound(_)));
    }

    #[test]
    fn optional_extension_still_available() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join(DB_NAME);
        create_chat_db(&db);
        let db = ReadOnlyDb::open(&db).unwrap();
        assert!(table_exists(&db.conn, "chat"));
        let _: Option<i64> = db
            .conn
            .query_row("SELECT updated_at FROM chat LIMIT 1", [], |row| row.get(0))
            .optional()
            .unwrap();
    }
}
