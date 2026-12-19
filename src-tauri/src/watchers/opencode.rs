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

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use walkdir::WalkDir;

use crate::error::{ChatistoryError, Result};
use crate::ingest::{
    persist_payload_assets, process_payload, AssetType, IngestAssetRef, IngestConversationPayload,
    IngestMessage, MessageRole, Platform, PreparedAsset, PreparedAssetContent, SourceType,
};
use crate::util::{decode_base64, now_millis, parse_rfc3339_millis, truncate_title};
use crate::vault::Vault;

use super::AdapterScan;

const MAX_PART_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Whether a filesystem path belongs to the OpenCode session store.
pub fn is_relevant(_root: &Path, path: &Path) -> bool {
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

/// Full scan of every session in an OpenCode data directory.
pub fn scan_root(vault: &Vault, root: &Path) -> AdapterScan {
    let mut scan = AdapterScan::default();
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

/// Ingest the session referenced by a single changed file.
pub fn ingest_file(vault: &Vault, root: &Path, path: &Path) -> Result<(u64, u64)> {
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
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);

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
        .max_depth(2)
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
            let local_path = url.strip_prefix("file://").unwrap_or(url);
            if let Ok(metadata) = fs::metadata(local_path) {
                if metadata.is_file() && metadata.len() <= MAX_PART_FILE_BYTES {
                    if let Ok(bytes) = fs::read(local_path) {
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
        return Some((number * 1000.0).round() as i64);
    }
    value.as_str().and_then(parse_rfc3339_millis)
}

fn pretty_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}
