//! AnythingLLM desktop adapter (`<storage dir>/anythingllm.db`).
//!
//! AnythingLLM stores one row per turn in `workspace_chats`:
//!
//! ```text
//! workspace_chats(id, workspaceId, prompt, response, thread_id, createdAt, …)
//! workspaces(id, name, …)
//! workspace_threads(id, name, workspace_id, …)
//! ```
//!
//! A workspace's default conversation is the set of rows with a `NULL`
//! `thread_id`; named threads are separate conversations. `response` is a JSON
//! string (`{ "text": …, "sources": […], "metrics": … }`) but plain text is
//! accepted too.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use rusqlite::types::ValueRef;
use serde_json::{Map, Value};

use crate::error::{ChatistoryError, Result};
use crate::ingest::{
    AssetType, IngestConversationPayload, IngestMessage, Platform, PreparedAsset, SourceType,
};
use crate::vault::Vault;

use super::common::{
    clean_title, first_user_title, normalize_epoch_millis, role_from, table_exists,
    time_millis_str, url_asset,
};
use super::AdapterScan;

pub const DB_NAME: &str = "anythingllm.db";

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
    let db_path = root.join(DB_NAME);
    if !db_path.is_file() {
        return scan;
    }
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
    let vault_key = vault.root().display().to_string();
    let mut ingested = 0u64;
    let mut messages = 0u64;

    for conversation in conversations {
        let max_id = conversation
            .payload
            .messages
            .last()
            .map(|m| m.external_message_id.as_str())
            .unwrap_or_default();
        let key = format!(
            "{vault_key}::{}::{}::{}::{max_id}",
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

    Ok((ingested, messages))
}

pub struct ParsedConversation {
    pub payload: IngestConversationPayload,
    pub prepared: Vec<PreparedAsset>,
    pub updated_at: i64,
}

pub fn read_conversations(db_path: &Path) -> Result<Vec<ParsedConversation>> {
    let db = super::common::ReadOnlyDb::open(db_path)?;
    if !table_exists(&db.conn, "workspace_chats") {
        return Err(ChatistoryError::InvalidPayload(format!(
            "{} has no `workspace_chats` table; is this an AnythingLLM database?",
            db_path.display()
        )));
    }

    let has_workspaces = table_exists(&db.conn, "workspaces");
    let has_threads = table_exists(&db.conn, "workspace_threads");
    let chat_columns = columns(&db, "workspace_chats");
    let has_thread_id = chat_columns.contains("thread_id");
    let has_workspace_id = chat_columns.contains("workspaceId");

    let workspace_join = if has_workspaces && has_workspace_id {
        "LEFT JOIN workspaces AS w ON w.id = c.workspaceId"
    } else {
        ""
    };
    let workspace_column = if has_workspace_id {
        "c.workspaceId"
    } else {
        "NULL"
    };
    let thread_join = if has_threads && has_thread_id {
        "LEFT JOIN workspace_threads AS t ON t.id = c.thread_id"
    } else {
        ""
    };
    let workspace_name = if has_workspaces { "w.name" } else { "NULL" };
    let thread_name = if has_threads && has_thread_id {
        "t.name"
    } else {
        "NULL"
    };
    let thread_column = if has_thread_id { "c.thread_id" } else { "NULL" };
    let sql = format!(
        "SELECT c.id, {workspace_column}, c.prompt, c.response, c.createdAt, {thread_column}, \
         {workspace_name}, {thread_name} \
         FROM workspace_chats AS c {workspace_join} {thread_join} ORDER BY c.id"
    );

    let mut statement = db.conn.prepare(&sql).map_err(sql_error)?;
    let mut rows = statement.query([]).map_err(sql_error)?;
    let mut groups: Vec<TurnGroup> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();

    while let Some(row) = rows.next().map_err(sql_error)? {
        let chat_id: i64 = row.get(0).map_err(sql_error)?;
        let workspace_id: Option<i64> = row.get(1).ok().flatten();
        let prompt: Option<String> = row.get(2).ok().flatten();
        let response: Option<String> = row.get(3).ok().flatten();
        let created_at = read_timestamp(row, 4);
        let thread_id: Option<i64> = row.get(5).ok().flatten();
        let workspace_name: Option<String> = row.get(6).ok().flatten();
        let thread_name: Option<String> = row.get(7).ok().flatten();

        let key = match thread_id {
            Some(thread_id) if thread_id > 0 => format!("t{thread_id}"),
            _ => format!("w{}", workspace_id.unwrap_or(0)),
        };
        let position = *index.entry(key.clone()).or_insert_with(|| {
            groups.push(TurnGroup {
                key,
                workspace_id,
                thread_id,
                workspace_name,
                thread_name,
                turns: Vec::new(),
            });
            groups.len() - 1
        });
        groups[position].turns.push(Turn {
            chat_id,
            prompt: prompt.unwrap_or_default(),
            response: response.unwrap_or_default(),
            created_at,
        });
    }

    Ok(groups.into_iter().filter_map(build_conversation).collect())
}

fn columns(db: &super::common::ReadOnlyDb, table: &str) -> std::collections::HashSet<String> {
    let sql = format!("PRAGMA table_info({table})");
    let Ok(mut statement) = db.conn.prepare(&sql) else {
        return std::collections::HashSet::new();
    };
    let Ok(mut rows) = statement.query([]) else {
        return std::collections::HashSet::new();
    };
    let mut columns = std::collections::HashSet::new();
    while let Ok(Some(row)) = rows.next() {
        if let Ok(name) = row.get::<_, String>(1) {
            columns.insert(name);
        }
    }
    columns
}

fn read_timestamp(row: &rusqlite::Row<'_>, index: usize) -> Option<i64> {
    match row.get_ref(index).ok()? {
        ValueRef::Integer(value) => Some(normalize_epoch_millis(value)),
        ValueRef::Real(value) => Some(normalize_epoch_millis(value as i64)),
        ValueRef::Text(bytes) => std::str::from_utf8(bytes).ok().and_then(time_millis_str),
        _ => None,
    }
}

struct TurnGroup {
    key: String,
    workspace_id: Option<i64>,
    thread_id: Option<i64>,
    workspace_name: Option<String>,
    thread_name: Option<String>,
    turns: Vec<Turn>,
}

struct Turn {
    chat_id: i64,
    prompt: String,
    response: String,
    created_at: Option<i64>,
}

fn build_conversation(group: TurnGroup) -> Option<ParsedConversation> {
    if group.turns.is_empty() {
        return None;
    }

    let mut messages: Vec<IngestMessage> = Vec::new();
    let mut prepared: Vec<PreparedAsset> = Vec::new();
    let mut previous: Option<String> = None;
    let mut model: Option<String> = None;
    let mut created_at: Option<i64> = None;
    let mut updated_at: Option<i64> = None;

    for turn in &group.turns {
        let timestamp = turn.created_at.unwrap_or(0);
        if timestamp > 0 {
            created_at = Some(created_at.map_or(timestamp, |current| current.min(timestamp)));
            updated_at = Some(updated_at.map_or(timestamp, |current| current.max(timestamp)));
        }

        let user_id = format!("anythingllm-{}-user", turn.chat_id);
        let response = parse_response(&turn.response);
        if model.is_none() {
            model = response.model.clone();
        }
        let has_prompt = !turn.prompt.trim().is_empty();
        // When a turn has a user prompt, attach uploaded files/images to the
        // user message instead of attributing them to the assistant reply.
        let (user_assets, user_prepared, assistant_assets, assistant_prepared) = if has_prompt {
            (
                response.assets,
                response.prepared,
                Vec::new(),
                Vec::new(),
            )
        } else {
            (
                Vec::new(),
                Vec::new(),
                response.assets,
                response.prepared,
            )
        };

        if has_prompt {
            let message_index = messages.len();
            for (asset_index, content) in user_prepared {
                prepared.push(PreparedAsset {
                    message_index,
                    asset_index,
                    content,
                });
            }
            messages.push(IngestMessage {
                external_message_id: user_id.clone(),
                external_parent_id: previous.clone(),
                role: role_from("user"),
                content_markdown: turn.prompt.trim().to_string(),
                thinking_markdown: None,
                model_slug: None,
                created_at: timestamp,
                assets: user_assets,
                raw_payload_json: None,
            });
            previous = Some(user_id);
        }

        if !response.text.trim().is_empty() || !assistant_assets.is_empty() {
            let message_id = format!("anythingllm-{}-assistant", turn.chat_id);
            let message_index = messages.len();
            for (asset_index, content) in assistant_prepared {
                prepared.push(PreparedAsset {
                    message_index,
                    asset_index,
                    content,
                });
            }
            messages.push(IngestMessage {
                external_message_id: message_id.clone(),
                external_parent_id: previous.clone(),
                role: role_from("assistant"),
                content_markdown: response.text,
                thinking_markdown: None,
                model_slug: None,
                created_at: timestamp + 1,
                assets: assistant_assets,
                raw_payload_json: None,
            });
            previous = Some(message_id);
        }
    }

    if messages.is_empty() {
        return None;
    }

    let workspace = group
        .workspace_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let title = clean_title(
        group
            .thread_name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or(workspace),
        &first_user_title(&messages, "AnythingLLM chat"),
    );

    let external_id = match group.thread_id {
        Some(thread_id) if thread_id > 0 => format!("anythingllm-t{thread_id}"),
        _ => format!("anythingllm-w{}", group.workspace_id.unwrap_or(0)),
    };

    let created_at = created_at.unwrap_or(0);
    let updated_at = updated_at.unwrap_or(created_at).max(created_at);

    let mut metadata = Map::new();
    metadata.insert(
        "origin".to_string(),
        Value::String("anythingllm".to_string()),
    );
    if let Some(workspace_id) = group.workspace_id {
        metadata.insert("workspace_id".to_string(), Value::from(workspace_id));
    }
    if let Some(thread_id) = group.thread_id {
        metadata.insert("thread_id".to_string(), Value::from(thread_id));
    }
    if let Some(workspace) = workspace {
        metadata.insert(
            "workspace_name".to_string(),
            Value::String(workspace.to_string()),
        );
    }
    metadata.insert(
        "conversation_key".to_string(),
        Value::String(group.key.clone()),
    );

    Some(ParsedConversation {
        payload: IngestConversationPayload {
            schema_version: 1,
            platform: Platform::Anythingllm,
            source_type: SourceType::DesktopWatcher,
            external_id,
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

struct RenderedResponse {
    text: String,
    model: Option<String>,
    assets: Vec<crate::ingest::IngestAssetRef>,
    prepared: Vec<(usize, crate::ingest::PreparedAssetContent)>,
}

fn parse_response(raw: &str) -> RenderedResponse {
    let trimmed = raw.trim();
    let value = serde_json::from_str::<Value>(trimmed).ok();
    let Some(object) = value.as_ref().and_then(Value::as_object) else {
        return RenderedResponse {
            text: trimmed.to_string(),
            model: None,
            assets: Vec::new(),
            prepared: Vec::new(),
        };
    };

    let text = object
        .get("text")
        .and_then(Value::as_str)
        .or_else(|| object.get("content").and_then(Value::as_str))
        .unwrap_or_default()
        .to_string();
    let mut text = text;
    if text.trim().is_empty() {
        if let Some(Value::String(fallback)) = object.get("response") {
            text = fallback.clone();
        }
    }

    let mut assets = Vec::new();
    let mut prepared: Vec<(usize, crate::ingest::PreparedAssetContent)> = Vec::new();
    if let Some(attachments) = object.get("attachments").and_then(Value::as_array) {
        for attachment in attachments {
            let Some(attachment) = attachment.as_object() else {
                continue;
            };
            let url = attachment
                .get("url")
                .or_else(|| attachment.get("contentString"))
                .and_then(Value::as_str);
            let mime = attachment
                .get("mime")
                .or_else(|| attachment.get("mimeType"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let inferred_type = if !mime.is_empty() {
                AssetType::from_mime(mime)
            } else if let Some(u) = url {
                if u.starts_with("data:image/") {
                    AssetType::Image
                } else if u.starts_with("data:audio/") {
                    AssetType::Audio
                } else if u.starts_with("data:video/") {
                    AssetType::Video
                } else {
                    AssetType::Document
                }
            } else {
                AssetType::Document
            };
            if let Some(url) = url {
                if url.starts_with("data:") || url.starts_with("http") {
                    if let Some((asset, content)) = url_asset(url, assets.len(), inferred_type) {
                        let idx = assets.len();
                        assets.push(asset);
                        if let Some(content) = content {
                            prepared.push((idx, content));
                        }
                        continue;
                    }
                }
            }
            if let Some(name) = attachment.get("name").and_then(Value::as_str) {
                text.push_str(&format!("\n\n📎 {name}"));
            }
        }
    }

    if let Some(sources) = object.get("sources").and_then(Value::as_array) {
        let mut lines = Vec::new();
        for source in sources {
            let title = source
                .get("title")
                .or_else(|| source.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("source");
            let url = source.get("url").and_then(Value::as_str);
            lines.push(match url {
                Some(url) => format!("- [{title}]({url})"),
                None => format!("- {title}"),
            });
        }
        if !lines.is_empty() {
            if !text.trim().is_empty() {
                text.push_str("\n\n");
            }
            text.push_str("**Sources**\n");
            text.push_str(&lines.join("\n"));
        }
    }

    let model = object
        .get("metrics")
        .and_then(|metrics| metrics.get("model"))
        .or_else(|| object.get("model"))
        .and_then(Value::as_str)
        .map(str::to_string);

    RenderedResponse {
        text: text.trim().to_string(),
        model,
        assets,
        prepared,
    }
}

fn sql_error(error: rusqlite::Error) -> ChatistoryError {
    ChatistoryError::InvalidPayload(format!("sqlite: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn create_db(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE workspaces (id INTEGER PRIMARY KEY, name TEXT);
             CREATE TABLE workspace_threads (id INTEGER PRIMARY KEY, name TEXT, workspace_id INTEGER);
             CREATE TABLE workspace_chats (id INTEGER PRIMARY KEY, workspaceId INTEGER, prompt TEXT, response TEXT, thread_id INTEGER, createdAt TEXT);",
        )
        .unwrap();
        conn.execute("INSERT INTO workspaces VALUES (1, 'Engineering')", [])
            .unwrap();
        conn.execute(
            "INSERT INTO workspace_threads VALUES (7, 'Release checklist', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workspace_chats VALUES (1, 1, 'How do I ship?', ?, NULL, '2025-06-27 10:00:00.000 +00:00')",
            [serde_json::json!({
                "text": "Run the release workflow.",
                "sources": [{ "title": "docs/release.md" }],
                "metrics": { "model": "gpt-4o-mini" }
            })
            .to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workspace_chats VALUES (2, 1, 'And the changelog?', ?, 7, '2025-06-27 10:05:00.000 +00:00')",
            [serde_json::json!({ "text": "Update CHANGELOG.md." }).to_string()],
        )
        .unwrap();
    }

    #[test]
    fn groups_default_and_thread_rows_into_conversations() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join(DB_NAME);
        create_db(&db);

        let conversations = read_conversations(&db).unwrap();
        assert_eq!(conversations.len(), 2);

        let default = conversations
            .iter()
            .find(|conversation| conversation.payload.external_id == "anythingllm-w1")
            .unwrap();
        assert_eq!(default.payload.title, "Engineering");
        assert_eq!(default.payload.messages.len(), 2);
        assert_eq!(default.payload.model_slug.as_deref(), Some("gpt-4o-mini"));

        let thread = conversations
            .iter()
            .find(|conversation| conversation.payload.external_id == "anythingllm-t7")
            .unwrap();
        assert_eq!(thread.payload.title, "Release checklist");
        assert_eq!(thread.payload.messages.len(), 2);
    }

    #[test]
    fn renders_sources_and_plain_text_responses() {
        let rendered = parse_response(
            &serde_json::json!({
                "text": "answer",
                "sources": [{ "title": "doc", "url": "https://example.test/doc" }]
            })
            .to_string(),
        );
        assert!(rendered.text.contains("**Sources**"));
        assert!(rendered.text.contains("[doc](https://example.test/doc)"));

        let rendered = parse_response("just text");
        assert_eq!(rendered.text, "just text");
    }

    #[test]
    fn parses_prisma_datetime_strings() {
        assert_eq!(
            time_millis_str("2025-06-27 10:00:00.000 +00:00"),
            Some(1_751_018_400_000)
        );
        assert_eq!(
            time_millis_str("2025-06-27T10:00:00"),
            Some(1_751_018_400_000)
        );
    }

    #[test]
    fn detects_database_sidecars() {
        assert_eq!(
            database_path(Path::new("/tmp/storage/anythingllm.db-shm")),
            Some(PathBuf::from("/tmp/storage/anythingllm.db"))
        );
    }
}
