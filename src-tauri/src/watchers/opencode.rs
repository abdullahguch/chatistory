//! OpenCode session store adapter.
//!
//! Layout (see `docs/platform-parsers.md`):
//!
//! ```text
//! storage/session/<project_hash>/<session_id>.json
//! storage/message/<session_id>/<message_id>.json
//! storage/part/<message_id>/<part_id>.json
//! ```
//!
//! Message files may also carry an inline `parts` array, which is used when no
//! part files exist. `session.id` becomes `external_id`, `session.title` the
//! title and `session.directory` the workspace path.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use rusqlite::types::Value as SqlValue;
use serde_json::{Map, Value};
use walkdir::WalkDir;

use crate::error::{ChatistoryError, Result};
use crate::ingest::{
    persist_payload_assets, process_payload, AssetType, IngestAssetRef, IngestConversationPayload,
    IngestMessage, MessageRole, Platform, PreparedAsset, PreparedAssetContent, SourceType,
};
use crate::util::{decode_base64, now_millis, parse_rfc3339_millis, truncate_title};
use crate::vault::Vault;

use super::common::{table_exists, ReadOnlyDb};
use super::AdapterScan;

const MAX_PART_FILE_BYTES: u64 = 64 * 1024 * 1024;

type SqliteSeenKey = (PathBuf, String);
type SqliteSeenVal = (i64, usize);

fn sqlite_seen() -> &'static Mutex<HashMap<SqliteSeenKey, SqliteSeenVal>> {
    static SEEN: OnceLock<Mutex<HashMap<SqliteSeenKey, SqliteSeenVal>>> = OnceLock::new();
    SEEN.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_opencode_db_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    lower == "opencode.db" || lower == "opencode.db-wal" || lower == "opencode.db-shm"
}

fn db_path_for(path: &Path) -> PathBuf {
    let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
        return path.to_path_buf();
    };
    if let Some(stem) = name
        .strip_suffix("-wal")
        .or_else(|| name.strip_suffix("-shm"))
    {
        return path.with_file_name(stem);
    }
    path.to_path_buf()
}

/// Whether a filesystem path belongs to the OpenCode session store (v1.2+
/// `opencode.db` SQLite database or legacy `storage/{session,message,part}/*.json`).
pub fn is_relevant(_root: &Path, path: &Path) -> bool {
    if is_opencode_db_file(path) {
        return true;
    }
    if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
        return false;
    }
    store_location(path).is_some()
}

/// Classify a path as `storage/{session|message|part}/...`.
fn store_location(path: &Path) -> Option<(String, Vec<String>)> {
    let components: Vec<String> = path
        .components()
        .map(|component| component.as_os_str().to_string_lossy().to_string())
        .collect();
    let storage_index = components.iter().position(|part| part == "storage")?;
    let kind = components.get(storage_index + 1)?.clone();
    if !matches!(kind.as_str(), "session" | "message" | "part") {
        return None;
    }
    Some((kind, components[storage_index + 2..].to_vec()))
}

/// Resolve the session ID a changed file belongs to.
pub fn session_id_for_path(root: &Path, path: &Path) -> Option<String> {
    let (kind, rest) = store_location(path)?;
    match kind.as_str() {
        "session" => rest
            .last()
            .and_then(|name| name.strip_suffix(".json"))
            .map(str::to_string),
        "message" => Some(rest.first()?.clone()),
        "part" => {
            let message_id = rest.first()?;
            let part = read_json(path).ok()?;
            if let Some(session_id) = part
                .get("sessionID")
                .or_else(|| part.get("sessionId"))
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
            {
                return Some(session_id.to_string());
            }
            find_session_for_message(root, message_id)
        }
        _ => None,
    }
}

fn find_session_for_message(root: &Path, message_id: &str) -> Option<String> {
    let message_dir = root.join("storage").join("message");
    let entries = fs::read_dir(&message_dir).ok()?;
    for entry in entries.flatten() {
        if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            continue;
        }
        if entry.path().join(format!("{message_id}.json")).is_file() {
            if let Some(name) = entry.file_name().to_str() {
                return Some(name.to_string());
            }
        }
    }
    None
}

/// Full scan of every session in an OpenCode data directory (both modern
/// `opencode.db` SQLite and legacy `storage/` JSON stores).
pub fn scan_root(vault: &Vault, root: &Path) -> AdapterScan {
    let mut scan = AdapterScan::default();

    let db_path = root.join("opencode.db");
    if db_path.is_file() {
        match ingest_sqlite_db(vault, root, &db_path) {
            Ok((conversations, messages)) => {
                scan.conversations += conversations;
                scan.messages += messages;
            }
            Err(error) => scan.record_error(format!("{}: {error}", db_path.display())),
        }
    }

    let sessions_dir = root.join("storage").join("session");
    if !sessions_dir.is_dir() {
        return scan;
    }

    let mut session_ids: Vec<String> = Vec::new();
    for entry in WalkDir::new(&sessions_dir)
        .min_depth(1)
        .max_depth(3)
        .into_iter()
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
            session_ids.push(stem.to_string());
        }
    }
    session_ids.sort();
    session_ids.dedup();

    for session_id in session_ids {
        match ingest_session(vault, root, &session_id) {
            Ok((conversations, messages)) => {
                scan.conversations += conversations;
                scan.messages += messages;
            }
            Err(error) => scan.record_error(format!("session {session_id}: {error}")),
        }
    }

    scan
}

/// Ingest the session(s) referenced by a changed SQLite DB or JSON file.
pub fn ingest_file(vault: &Vault, root: &Path, path: &Path) -> Result<(u64, u64)> {
    if is_opencode_db_file(path) {
        let db_path = db_path_for(path);
        return ingest_sqlite_db(vault, root, &db_path);
    }
    let session_id = session_id_for_path(root, path).ok_or_else(|| {
        ChatistoryError::NotFound(format!("OpenCode session for {}", path.display()))
    })?;
    ingest_session(vault, root, &session_id)
}

/// Parse and ingest one OpenCode session, returning `(conversations, messages)`.
pub fn ingest_session(vault: &Vault, root: &Path, session_id: &str) -> Result<(u64, u64)> {
    let (payload, prepared) = build_payload(root, session_id)?;
    let outcome = process_payload(vault.db(), &payload)?;
    if !prepared.is_empty() {
        persist_payload_assets(vault, &payload, &prepared)?;
    }
    Ok((
        1,
        (outcome.inserted_messages + outcome.updated_messages) as u64,
    ))
}

/// Normalize one OpenCode session into the canonical payload.
pub fn build_payload(
    root: &Path,
    session_id: &str,
) -> Result<(IngestConversationPayload, Vec<PreparedAsset>)> {
    let session_file = find_session_file(root, session_id).ok_or_else(|| {
        ChatistoryError::NotFound(format!(
            "OpenCode session {session_id} under {}",
            root.display()
        ))
    })?;
    let session = read_json(&session_file)?;
    let session_time = session.get("time").and_then(Value::as_object);

    let external_id = session
        .get("id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or(session_id)
        .to_string();
    let mut created_at = session_time
        .and_then(|time| time.get("created"))
        .and_then(parse_millis)
        .unwrap_or(0);
    let mut updated_at = session_time
        .and_then(|time| time.get("updated"))
        .and_then(parse_millis)
        .unwrap_or(created_at);

    let message_dir = root.join("storage").join("message").join(session_id);
    let mut message_files: Vec<PathBuf> = fs::read_dir(&message_dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("json"))
                .collect()
        })
        .unwrap_or_default();
    message_files.sort();

    struct ParsedMessage {
        message_id: String,
        parent_id: Option<String>,
        role: MessageRole,
        content: String,
        thinking: Option<String>,
        model_slug: Option<String>,
        created_at: i64,
        assets: Vec<IngestAssetRef>,
        prepared: Vec<(usize, PreparedAssetContent)>,
    }

    let mut parsed: Vec<ParsedMessage> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    for message_file in message_files {
        let message = match read_json(&message_file) {
            Ok(value) => value,
            Err(_) => continue,
        };
        let Some(object) = message.as_object() else {
            continue;
        };

        let preferred_id = object
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| message_file.file_stem().and_then(|stem| stem.to_str()))
            .unwrap_or_default()
            .trim()
            .to_string();
        if preferred_id.is_empty() {
            continue;
        }
        let message_id = if seen_ids.insert(preferred_id.clone()) {
            preferred_id.clone()
        } else {
            continue;
        };

        let role = match object.get("role").and_then(Value::as_str).unwrap_or("user") {
            "assistant" => MessageRole::Assistant,
            "system" => MessageRole::System,
            "tool" => MessageRole::Tool,
            _ => MessageRole::User,
        };

        let parts = load_parts(root, object, &message_id);
        let mut content_parts = Vec::new();
        let mut thinking_parts = Vec::new();
        let mut assets = Vec::new();
        let mut prepared = Vec::new();

        for part in parts {
            let Some(part_object) = part.as_object() else {
                continue;
            };
            let part_type = part_object
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            match part_type {
                "text" => {
                    if let Some(text) = part_object.get("text").and_then(Value::as_str) {
                        if !text.trim().is_empty() {
                            content_parts.push(text.to_string());
                        }
                    }
                }
                "reasoning" | "thinking" => {
                    if let Some(text) = part_object
                        .get("text")
                        .or_else(|| part_object.get("thinking"))
                        .and_then(Value::as_str)
                    {
                        if !text.trim().is_empty() {
                            thinking_parts.push(text.to_string());
                        }
                    }
                }
                "tool" => {
                    if let Some(rendered) = render_tool_part(part_object) {
                        content_parts.push(rendered);
                    }
                }
                "file" => {
                    if let Some((asset, prepared_content)) = file_part_asset(part_object, root) {
                        let asset_index = assets.len();
                        assets.push(asset);
                        if let Some(content) = prepared_content {
                            prepared.push((asset_index, content));
                        }
                    }
                }
                "patch" | "snapshot" | "step-start" | "step-finish" | "agent" | "compaction" => {}
                _ => {
                    if let Some(text) = part_object.get("text").and_then(Value::as_str) {
                        if !text.trim().is_empty() {
                            content_parts.push(text.to_string());
                        }
                    }
                }
            }
        }

        if content_parts.is_empty() && thinking_parts.is_empty() && assets.is_empty() {
            continue;
        }

        let parent_id = object
            .get("parentID")
            .or_else(|| object.get("parentId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty() && *value != message_id)
            .map(str::to_string);

        let model_slug = object
            .get("modelID")
            .or_else(|| object.get("modelId"))
            .or_else(|| object.get("model"))
            .and_then(|value| match value {
                Value::String(text) => Some(text.trim().to_string()),
                Value::Object(map) => map
                    .get("modelID")
                    .or_else(|| map.get("modelId"))
                    .or_else(|| map.get("id"))
                    .and_then(Value::as_str)
                    .map(|text| text.trim().to_string()),
                _ => None,
            })
            .filter(|value| !value.is_empty());

        let created = object
            .get("time")
            .and_then(|time| time.get("created"))
            .and_then(parse_millis)
            .unwrap_or(created_at);

        parsed.push(ParsedMessage {
            message_id,
            parent_id,
            role,
            content: content_parts.join("\n\n"),
            thinking: if thinking_parts.is_empty() {
                None
            } else {
                Some(thinking_parts.join("\n\n"))
            },
            model_slug,
            created_at: created,
            assets,
            prepared,
        });
    }

    // Parent IDs are resolved after all messages are known; drop links to
    // messages outside this session so validation never sees dangling cycles.
    let known_ids: HashSet<String> = parsed
        .iter()
        .map(|message| message.message_id.clone())
        .collect();
    parsed.sort_by_key(|message| message.created_at);
    for message in &mut parsed {
        let parent_is_unknown = message
            .parent_id
            .as_ref()
            .is_some_and(|parent| !known_ids.contains(parent));
        if parent_is_unknown {
            message.parent_id = None;
        }
        if message.created_at > 0 {
            created_at = if created_at == 0 {
                message.created_at
            } else {
                created_at.min(message.created_at)
            };
            updated_at = updated_at.max(message.created_at);
        }
    }

    if parsed.is_empty() {
        return Err(ChatistoryError::InvalidPayload(format!(
            "OpenCode session {session_id} has no messages"
        )));
    }

    let mut prepared_assets = Vec::new();
    let mut messages = Vec::with_capacity(parsed.len());
    for (message_index, message) in parsed.into_iter().enumerate() {
        for (asset_index, content) in message.prepared {
            prepared_assets.push(PreparedAsset {
                message_index,
                asset_index,
                content,
            });
        }
        messages.push(IngestMessage {
            external_message_id: message.message_id,
            external_parent_id: message.parent_id,
            role: message.role,
            content_markdown: message.content,
            thinking_markdown: message.thinking,
            model_slug: message.model_slug,
            created_at: if message.created_at == 0 {
                created_at
            } else {
                message.created_at
            },
            assets: message.assets,
            raw_payload_json: None,
        });
    }

    let mut title = session
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    if title.is_empty() {
        title = messages
            .iter()
            .find(|message| {
                message.role == MessageRole::User && !message.content_markdown.trim().is_empty()
            })
            .map(|message| truncate_title(&message.content_markdown, 80))
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| format!("OpenCode session {session_id}"));
    }

    let workspace_path = session
        .get("directory")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    let mut metadata = Map::new();
    metadata.insert("origin".to_string(), Value::String("opencode".to_string()));
    metadata.insert("session_id".to_string(), Value::String(external_id.clone()));
    for key in ["projectID", "version", "parentID"] {
        if let Some(value) = session.get(key).and_then(Value::as_str) {
            if !value.is_empty() {
                metadata.insert(key.to_string(), Value::String(value.to_string()));
            }
        }
    }

    let model_slug = messages
        .iter()
        .find_map(|message| message.model_slug.clone());

    if created_at == 0 {
        created_at = now_millis();
        updated_at = updated_at.max(created_at);
    }

    Ok((
        IngestConversationPayload {
            schema_version: 1,
            platform: Platform::Opencode,
            source_type: SourceType::DesktopWatcher,
            external_id,
            title,
            model_slug,
            workspace_path,
            created_at,
            updated_at: updated_at.max(created_at),
            metadata,
            messages,
            replace_messages: false,
        },
        prepared_assets,
    ))
}

fn find_session_file(root: &Path, session_id: &str) -> Option<PathBuf> {
    let file_name = format!("{session_id}.json");
    let sessions_dir = root.join("storage").join("session");
    WalkDir::new(&sessions_dir)
        .min_depth(1)
        .max_depth(3)
        .into_iter()
        .flatten()
        .find(|entry| {
            entry.file_type().is_file() && entry.file_name().to_str() == Some(file_name.as_str())
        })
        .map(|entry| entry.path().to_path_buf())
}

fn load_parts(root: &Path, message: &Map<String, Value>, message_id: &str) -> Vec<Value> {
    if let Some(inline) = message.get("parts").and_then(Value::as_array) {
        if !inline.is_empty() {
            return inline.clone();
        }
    }

    let parts_dir = root.join("storage").join("part").join(message_id);
    let mut files: Vec<PathBuf> = fs::read_dir(&parts_dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("json"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();

    files
        .into_iter()
        .filter_map(|path| read_json(&path).ok())
        .collect()
}

fn render_tool_part(part: &Map<String, Value>) -> Option<String> {
    let tool = part
        .get("tool")
        .and_then(Value::as_str)
        .or_else(|| part.get("name").and_then(Value::as_str))
        .unwrap_or("tool");
    let state = part.get("state").and_then(Value::as_object);

    let input = state
        .and_then(|state| state.get("input"))
        .map(pretty_json)
        .unwrap_or_else(|| "{}".to_string());
    let mut output = String::new();
    if let Some(state) = state {
        for key in ["output", "error"] {
            if let Some(value) = state.get(key) {
                let rendered = match value {
                    Value::String(text) => text.clone(),
                    other => pretty_json(other),
                };
                if !rendered.trim().is_empty() {
                    if !output.is_empty() {
                        output.push('\n');
                    }
                    output.push_str(rendered.trim());
                }
            }
        }
    }

    let mut rendered = format!("**Tool: {tool}**\n```json\n{input}\n```");
    if !output.is_empty() {
        rendered.push_str(&format!("\n```text\n{output}\n```"));
    }
    Some(rendered)
}

fn file_part_asset(
    part: &Map<String, Value>,
    _root: &Path,
) -> Option<(IngestAssetRef, Option<PreparedAssetContent>)> {
    let url = part.get("url").and_then(Value::as_str).map(str::trim);
    let mime_type = part
        .get("mime")
        .or_else(|| part.get("mimeType"))
        .or_else(|| part.get("mime_type"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("application/octet-stream")
        .to_string();
    let filename = part
        .get("filename")
        .or_else(|| part.get("name"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let asset_type = AssetType::from_mime(&mime_type);

    let mut source_url = None;
    let mut external_asset_id = None;
    let mut prepared = None;

    if let Some(url) = url.filter(|value| !value.is_empty()) {
        if let Some(encoded) = url.strip_prefix("data:") {
            if let Some((header, payload)) = encoded.split_once(',') {
                if header.ends_with(";base64") {
                    if let Some(bytes) = decode_base64(payload) {
                        prepared = Some(PreparedAssetContent::Bytes {
                            bytes,
                            mime_type: Some(mime_type.clone()),
                        });
                    }
                } else {
                    prepared = Some(PreparedAssetContent::Bytes {
                        bytes: payload.as_bytes().to_vec(),
                        mime_type: Some(mime_type.clone()),
                    });
                }
            }
        } else if url.starts_with("http://") || url.starts_with("https://") {
            source_url = Some(url.to_string());
        } else {
            let local_path = decode_file_uri(url);
            if let Ok(metadata) = fs::metadata(&local_path) {
                if metadata.is_file() && metadata.len() <= MAX_PART_FILE_BYTES {
                    if let Ok(bytes) = fs::read(&local_path) {
                        prepared = Some(PreparedAssetContent::Bytes {
                            bytes,
                            mime_type: Some(mime_type.clone()),
                        });
                    }
                }
            }
            if prepared.is_none() {
                external_asset_id = Some(url.to_string());
            }
        }
    } else if let Some(name) = &filename {
        external_asset_id = Some(name.clone());
    } else {
        return None;
    }

    Some((
        IngestAssetRef {
            external_asset_id,
            asset_type,
            mime_type,
            original_filename: filename,
            source_url,
            inline_text_content: None,
            sha256: None,
        },
        prepared,
    ))
}

fn read_json(path: &Path) -> Result<Value> {
    let contents = fs::read_to_string(path).map_err(|error| ChatistoryError::io(path, error))?;
    serde_json::from_str(&contents).map_err(ChatistoryError::from)
}

fn parse_millis(value: &Value) -> Option<i64> {
    if let Some(number) = value.as_i64() {
        return Some(if number < 100_000_000_000 {
            number * 1000
        } else {
            number
        });
    }
    if let Some(number) = value.as_f64() {
        return Some(if number < 100_000_000_000.0 {
            (number * 1000.0).round() as i64
        } else {
            number.round() as i64
        });
    }
    value.as_str().and_then(parse_rfc3339_millis)
}

fn decode_file_uri(raw: &str) -> String {
    let mut path = raw.strip_prefix("file://").unwrap_or(raw).to_string();
    // Handle Windows file:///C:/... URIs.
    if cfg!(windows) && path.starts_with('/') && path.as_bytes().get(2) == Some(&b':') {
        path.remove(0);
    }
    // Percent-decode `%20` etc.
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn table_columns(conn: &rusqlite::Connection, table: &str) -> HashSet<String> {
    let mut cols = HashSet::new();
    let pragma = format!("PRAGMA table_info(\"{}\")", table.replace('"', "\"\""));
    if let Ok(mut stmt) = conn.prepare(&pragma) {
        if let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) {
            for col in rows.flatten() {
                cols.insert(col);
            }
        }
    }
    cols
}

fn sql_to_string(value: SqlValue) -> Option<String> {
    match value {
        SqlValue::Text(text) => Some(text),
        SqlValue::Blob(bytes) => String::from_utf8(bytes).ok(),
        _ => None,
    }
}

/// Read OpenCode v1.2+ `opencode.db` SQLite store (`session`, `message`, `part`).
fn ingest_sqlite_db(vault: &Vault, root: &Path, db_path: &Path) -> Result<(u64, u64)> {
    if !db_path.is_file() {
        return Ok((0, 0));
    }
    let db = ReadOnlyDb::open(db_path)?;
    if !table_exists(&db.conn, "session") || !table_exists(&db.conn, "message") {
        return Ok((0, 0));
    }

    let s_cols = table_columns(&db.conn, "session");
    let m_cols = table_columns(&db.conn, "message");
    let has_parts = table_exists(&db.conn, "part");
    let p_cols = if has_parts {
        table_columns(&db.conn, "part")
    } else {
        HashSet::new()
    };

    // Load sessions.
    let s_title_col = if s_cols.contains("title") {
        "title"
    } else {
        "''"
    };
    let s_dir_col = if s_cols.contains("directory") {
        "directory"
    } else {
        "NULL"
    };
    let s_created_col = if s_cols.contains("time_created") {
        "time_created"
    } else {
        "0"
    };
    let s_updated_col = if s_cols.contains("time_updated") {
        "time_updated"
    } else {
        "0"
    };
    let session_sql = format!(
        "SELECT id, {s_title_col}, {s_dir_col}, {s_created_col}, {s_updated_col} FROM session"
    );

    let mut sessions: Vec<(String, String, Option<String>, i64, i64)> = Vec::new();
    {
        let mut stmt = db
            .conn
            .prepare(&session_sql)
            .map_err(|e| ChatistoryError::InvalidPayload(format!("opencode.db session: {e}")))?;
        let rows = stmt
            .query_map([], |row| {
                let id: String = row.get(0)?;
                let title: Option<String> = row.get(1)?;
                let directory: Option<String> = row.get(2)?;
                let created: i64 = row.get::<_, Option<i64>>(3)?.unwrap_or(0);
                let updated: i64 = row.get::<_, Option<i64>>(4)?.unwrap_or(created);
                Ok((id, title.unwrap_or_default(), directory, created, updated))
            })
            .map_err(|e| ChatistoryError::InvalidPayload(format!("opencode.db session: {e}")))?;
        for row in rows.flatten() {
            sessions.push(row);
        }
    }

    // Load all parts grouped by message_id.
    let mut parts_by_msg: HashMap<String, Vec<Value>> = HashMap::new();
    if has_parts && p_cols.contains("message_id") && p_cols.contains("data") {
        let order_col = if p_cols.contains("time_created") {
            "ORDER BY time_created ASC, id ASC"
        } else {
            ""
        };
        let part_sql = format!("SELECT message_id, data FROM part {order_col}");
        if let Ok(mut stmt) = db.conn.prepare(&part_sql) {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, SqlValue>(1)?))
            }) {
                for row in rows.flatten() {
                    if let Some(json_str) = sql_to_string(row.1) {
                        if let Ok(val) = serde_json::from_str::<Value>(&json_str) {
                            parts_by_msg.entry(row.0).or_default().push(val);
                        }
                    }
                }
            }
        }
    }

    // Load messages grouped by session_id.
    let mut msgs_by_session: HashMap<String, Vec<(String, i64, Value)>> = HashMap::new();
    if m_cols.contains("session_id") && m_cols.contains("data") {
        let m_created_col = if m_cols.contains("time_created") {
            "time_created"
        } else {
            "0"
        };
        let order_col = if m_cols.contains("time_created") {
            "ORDER BY time_created ASC, id ASC"
        } else {
            ""
        };
        let msg_sql =
            format!("SELECT id, session_id, {m_created_col}, data FROM message {order_col}");
        if let Ok(mut stmt) = db.conn.prepare(&msg_sql) {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    row.get::<_, SqlValue>(3)?,
                ))
            }) {
                for row in rows.flatten() {
                    if let Some(json_str) = sql_to_string(row.3) {
                        if let Ok(val) = serde_json::from_str::<Value>(&json_str) {
                            msgs_by_session
                                .entry(row.1)
                                .or_default()
                                .push((row.0, row.2, val));
                        }
                    }
                }
            }
        }
    }

    let vault_root = vault.root().to_path_buf();
    let mut ingested_convs = 0u64;
    let mut ingested_msgs = 0u64;

    for (session_id, title, directory, raw_created, raw_updated) in sessions {
        let raw_msgs = msgs_by_session.remove(&session_id).unwrap_or_default();
        if raw_msgs.is_empty() {
            continue;
        }
        let created_at = if raw_created > 0 && raw_created < 100_000_000_000 {
            raw_created * 1000
        } else {
            raw_created
        };
        let updated_at = if raw_updated > 0 && raw_updated < 100_000_000_000 {
            raw_updated * 1000
        } else {
            raw_updated
        };

        let key = (vault_root.clone(), session_id.clone());
        let stamp = (updated_at, raw_msgs.len());
        if let Ok(cache) = sqlite_seen().lock() {
            if cache.get(&key) == Some(&stamp) {
                continue;
            }
        }

        let mut messages: Vec<IngestMessage> = Vec::new();
        let mut prepared_assets: Vec<PreparedAsset> = Vec::new();
        let mut model_slug: Option<String> = None;

        for (msg_id, msg_created, data_val) in raw_msgs {
            let Some(obj) = data_val.as_object() else {
                continue;
            };
            let role = match obj
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("user")
                .to_ascii_lowercase()
                .as_str()
            {
                "assistant" => MessageRole::Assistant,
                "system" => MessageRole::System,
                "tool" => MessageRole::Tool,
                _ => MessageRole::User,
            };

            let msg_model = obj
                .get("modelID")
                .or_else(|| obj.get("modelId"))
                .or_else(|| obj.get("model"))
                .and_then(|v| match v {
                    Value::String(s) => Some(s.trim().to_string()),
                    Value::Object(m) => m
                        .get("modelID")
                        .or_else(|| m.get("modelId"))
                        .or_else(|| m.get("id"))
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_string()),
                    _ => None,
                })
                .filter(|s| !s.is_empty());
            if model_slug.is_none() {
                model_slug = msg_model.clone();
            }

            let parts = parts_by_msg
                .remove(&msg_id)
                .or_else(|| obj.get("parts").and_then(Value::as_array).cloned())
                .unwrap_or_default();

            let mut content_parts: Vec<String> = Vec::new();
            let mut thinking_parts: Vec<String> = Vec::new();
            let mut assets: Vec<IngestAssetRef> = Vec::new();
            let mut msg_prepared: Vec<(usize, PreparedAssetContent)> = Vec::new();

            for part in parts {
                let Some(pobj) = part.as_object() else {
                    continue;
                };
                match pobj.get("type").and_then(Value::as_str).unwrap_or("text") {
                    "text" => {
                        if let Some(text) = pobj.get("text").and_then(Value::as_str) {
                            if !text.trim().is_empty() {
                                content_parts.push(text.to_string());
                            }
                        }
                    }
                    "reasoning" | "thinking" => {
                        if let Some(text) = pobj.get("text").and_then(Value::as_str) {
                            if !text.trim().is_empty() {
                                thinking_parts.push(text.to_string());
                            }
                        }
                    }
                    "tool" => {
                        if let Some(rendered) = render_tool_part(pobj) {
                            content_parts.push(rendered);
                        }
                    }
                    "file" => {
                        if let Some((asset, prep)) = file_part_asset(pobj, root) {
                            let idx = assets.len();
                            assets.push(asset);
                            if let Some(prep) = prep {
                                msg_prepared.push((idx, prep));
                            }
                        }
                    }
                    "patch" | "snapshot" | "step-start" | "step-finish" | "agent"
                    | "compaction" => {}
                    _ => {
                        if let Some(text) = pobj.get("text").and_then(Value::as_str) {
                            if !text.trim().is_empty() {
                                content_parts.push(text.to_string());
                            }
                        }
                    }
                }
            }

            if content_parts.is_empty() && thinking_parts.is_empty() && assets.is_empty() {
                continue;
            }

            let parent_id = obj
                .get("parentID")
                .or_else(|| obj.get("parentId"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty() && *v != msg_id)
                .map(str::to_string);

            let ts = obj
                .get("time")
                .and_then(|t| t.get("created"))
                .and_then(parse_millis)
                .unwrap_or_else(|| {
                    if msg_created > 0 && msg_created < 100_000_000_000 {
                        msg_created * 1000
                    } else if msg_created > 0 {
                        msg_created
                    } else {
                        created_at
                    }
                });

            let message_index = messages.len();
            for (asset_index, content) in msg_prepared {
                prepared_assets.push(PreparedAsset {
                    message_index,
                    asset_index,
                    content,
                });
            }

            messages.push(IngestMessage {
                external_message_id: msg_id,
                external_parent_id: parent_id,
                role,
                content_markdown: content_parts.join("\n\n").trim().to_string(),
                thinking_markdown: if thinking_parts.is_empty() {
                    None
                } else {
                    Some(thinking_parts.join("\n\n").trim().to_string())
                },
                model_slug: msg_model,
                created_at: ts,
                assets,
                raw_payload_json: None,
            });
        }

        if messages.is_empty() {
            continue;
        }

        let resolved_title = if title.trim().is_empty() {
            messages
                .iter()
                .find(|m| m.role == MessageRole::User && !m.content_markdown.trim().is_empty())
                .map(|m| truncate_title(&m.content_markdown, 80))
                .unwrap_or_else(|| "OpenCode session".to_string())
        } else {
            truncate_title(&title, 120)
        };

        let mut metadata = Map::new();
        metadata.insert("origin".into(), Value::from("opencode_sqlite"));
        let payload = IngestConversationPayload {
            schema_version: 1,
            platform: Platform::Opencode,
            source_type: SourceType::DesktopWatcher,
            external_id: session_id,
            title: resolved_title,
            model_slug,
            workspace_path: directory.filter(|d| !d.trim().is_empty()),
            created_at: if created_at > 0 {
                created_at
            } else {
                now_millis()
            },
            updated_at: updated_at.max(created_at),
            metadata,
            messages,
            replace_messages: false,
        };

        let outcome = process_payload(vault.db(), &payload)?;
        if !prepared_assets.is_empty() {
            let _ = persist_payload_assets(vault, &payload, &prepared_assets);
        }
        if let Ok(mut cache) = sqlite_seen().lock() {
            cache.insert(key, stamp);
        }
        if outcome.created_conversation
            || outcome.inserted_messages > 0
            || outcome.updated_messages > 0
        {
            ingested_convs += 1;
            ingested_msgs += (outcome.inserted_messages + outcome.updated_messages) as u64;
        }
    }

    Ok((ingested_convs, ingested_msgs))
}

fn pretty_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}
