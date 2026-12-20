//! Cherry Studio importer.
//!
//! Cherry Studio has two generations of storage:
//!
//! - **v1** — IndexedDB. Backups are ZIP archives with a `data.json` holding
//!   `indexedDB.topics`, `indexedDB.messages`/`topics[].messages` and
//!   `indexedDB.message_blocks`.
//! - **v2** — SQLite (`Data/cherrystudio.sqlite`, `cherry.db`). Backups are ZIP
//!   archives containing that database (plus `manifest.json`).
//!
//! Both are read here. Cherry Studio's renderer never exposes a stable JSON
//! export, so this is import-only; Markdown exports can go through the generic
//! importer.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use walkdir::WalkDir;

use crate::error::{ChatistoryError, Result};
use crate::ingest::{
    AssetType, IngestAssetRef, IngestConversationPayload, IngestMessage, MessageRole, Platform,
    PreparedAsset, PreparedAssetContent, SourceType,
};
use crate::util::{decode_base64, now_millis, truncate_title};
use crate::vault::Vault;
use crate::watchers::common::{
    local_file_asset, pretty_json, render_content, render_content_with, role_from, time_millis,
    ReadOnlyDb, RenderedContent,
};

use super::{ingest_payload, ImportReport};

const MAX_BACKUP_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_JSON_BYTES: u64 = 512 * 1024 * 1024;
const MAX_DATABASE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_SCAN_DEPTH: usize = 5;

pub fn import(path: &Path, vault: &Vault) -> Result<ImportReport> {
    let mut report = ImportReport::new(Platform::CherryStudio, path);
    let conversations = read_backup(path, &mut report)?;

    for (payload, prepared) in conversations {
        report.conversations_seen += 1;
        if let Err(error) = ingest_payload(vault, &payload, &prepared, &mut report) {
            report.skipped += 1;
            report.record_error(format!("{}: {error}", payload.external_id));
        }
    }

    if report.conversations_seen == 0 && report.errors.is_empty() {
        return Err(ChatistoryError::NotFound(format!(
            "no Cherry Studio conversations inside {}",
            path.display()
        )));
    }

    Ok(report)
}

fn read_backup(
    path: &Path,
    report: &mut ImportReport,
) -> Result<Vec<(IngestConversationPayload, Vec<PreparedAsset>)>> {
    if !path.exists() {
        return Err(ChatistoryError::NotFound(path.display().to_string()));
    }

    if path.is_dir() {
        let database = find_database(path).ok_or_else(|| {
            ChatistoryError::NotFound(format!(
                "cherrystudio.sqlite / cherry.db inside {}",
                path.display()
            ))
        })?;
        return read_database(&database);
    }

    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    if name.ends_with(".zip") {
        return read_zip(path, report);
    }
    if name.ends_with(".json") {
        let value = read_json_file(path)?;
        return legacy_conversations(&value);
    }
    if name.ends_with(".sqlite") || name.ends_with(".db") {
        return read_database(path);
    }

    Err(ChatistoryError::InvalidPayload(format!(
        "unsupported Cherry Studio backup {} (expected .zip, .json, .sqlite or a data folder)",
        path.display()
    )))
}

fn read_zip(
    path: &Path,
    report: &mut ImportReport,
) -> Result<Vec<(IngestConversationPayload, Vec<PreparedAsset>)>> {
    let metadata = fs::metadata(path).map_err(|error| ChatistoryError::io(path, error))?;
    if metadata.len() > MAX_BACKUP_FILE_BYTES {
        return Err(ChatistoryError::InvalidPayload(format!(
            "{} is {} bytes, above the {} byte limit",
            path.display(),
            metadata.len(),
            MAX_BACKUP_FILE_BYTES
        )));
    }

    let file = fs::File::open(path).map_err(|error| ChatistoryError::io(path, error))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|error| ChatistoryError::InvalidPayload(format!("{}: {error}", path.display())))?;

    let mut json_entry: Option<usize> = None;
    let mut database_entry: Option<usize> = None;
    for index in 0..archive.len() {
        let Ok(entry) = archive.by_index(index) else {
            continue;
        };
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().replace('\\', "/").to_ascii_lowercase();
        if name.ends_with("data.json") && json_entry.is_none() {
            json_entry = Some(index);
        } else if (name.ends_with(".sqlite") || name.ends_with(".db"))
            && !name.ends_with("-wal")
            && !name.ends_with("-shm")
            && database_entry.is_none()
        {
            database_entry = Some(index);
        }
    }

    if let Some(index) = json_entry {
        let mut contents = String::new();
        if let Ok(mut entry) = archive.by_index(index) {
            if entry.size() > MAX_JSON_BYTES {
                return Err(ChatistoryError::InvalidPayload(format!(
                    "data.json inside {} is {} bytes, above the {} byte limit",
                    path.display(),
                    entry.size(),
                    MAX_JSON_BYTES
                )));
            }
            entry
                .read_to_string(&mut contents)
                .map_err(|error| ChatistoryError::io(path, error))?;
        }
        let mut value: Value = serde_json::from_str(&contents).map_err(ChatistoryError::from)?;
        // Also hydrate external `Data/Files/*` entries bundled inside the v1 backup ZIP.
        let mut zip_files: HashMap<String, Vec<u8>> = HashMap::new();
        for idx in 0..archive.len() {
            if idx == index {
                continue;
            }
            if let Ok(mut entry) = archive.by_index(idx) {
                if entry.is_dir() {
                    continue;
                }
                let name = entry.name().to_string();
                if (name.contains("Data/Files/") || name.contains("files/"))
                    && entry.size() <= MAX_JSON_BYTES
                {
                    let mut buf = Vec::new();
                    if entry.read_to_end(&mut buf).is_ok() && !buf.is_empty() {
                        if let Some(base) = Path::new(&name).file_name().and_then(|n| n.to_str()) {
                            zip_files.insert(base.to_string(), buf);
                        }
                    }
                }
            }
        }
        if !zip_files.is_empty() {
            if let Some(files) = value
                .get_mut("indexedDB")
                .and_then(|v| v.get_mut("files"))
                .and_then(Value::as_array_mut)
            {
                for file_obj in files {
                    if let Some(obj) = file_obj.as_object_mut() {
                        if obj.get("base64").is_some() {
                            continue;
                        }
                        let candidate_name = obj
                            .get("name")
                            .or_else(|| obj.get("id"))
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        if let Some(name) = candidate_name {
                            if let Some(bytes) = zip_files.get(&name) {
                                obj.insert(
                                    "base64".to_string(),
                                    Value::String(encode_base64(bytes)),
                                );
                            }
                        }
                    }
                }
            }
        }
        return legacy_conversations(&value);
    }

    if let Some(index) = database_entry {
        let mut entry = archive.by_index(index).map_err(|error| {
            ChatistoryError::InvalidPayload(format!("{}: {error}", path.display()))
        })?;
        if entry.size() > MAX_DATABASE_BYTES {
            return Err(ChatistoryError::InvalidPayload(format!(
                "database inside {} is {} bytes, above the {} byte limit",
                path.display(),
                entry.size(),
                MAX_DATABASE_BYTES
            )));
        }
        let db_name = entry.name().to_string();
        let directory = tempfile::Builder::new()
            .prefix("chatistory-cherry-")
            .tempdir()
            .map_err(|error| ChatistoryError::io(path, error))?;
        let target = directory.path().join("cherry.db");
        let mut output =
            fs::File::create(&target).map_err(|error| ChatistoryError::io(&target, error))?;
        std::io::copy(&mut entry, &mut output)
            .map_err(|error| ChatistoryError::io(&target, error))?;
        drop(output);
        drop(entry);
        // Extract `-wal` and `-shm` sidecars if present in the backup ZIP.
        for suffix in ["-wal", "-shm"] {
            let sidecar_name = format!("{db_name}{suffix}");
            if let Ok(mut sidecar) = archive.by_name(&sidecar_name) {
                if sidecar.size() <= MAX_DATABASE_BYTES {
                    let sidecar_target = directory.path().join(format!("cherry.db{suffix}"));
                    if let Ok(mut out) = fs::File::create(&sidecar_target) {
                        let _ = std::io::copy(&mut sidecar, &mut out);
                    }
                }
            }
        }
        return read_database(&target);
    }

    report.record_error(format!(
        "{} contains neither data.json nor a Cherry Studio database",
        path.display()
    ));
    Ok(Vec::new())
}

fn find_database(root: &Path) -> Option<PathBuf> {
    for candidate in ["cherrystudio.sqlite", "cherry.db"] {
        let direct = root.join(candidate);
        if direct.is_file() {
            return Some(direct);
        }
        let nested = root.join("Data").join(candidate);
        if nested.is_file() {
            return Some(nested);
        }
    }

    WalkDir::new(root)
        .max_depth(MAX_SCAN_DEPTH)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.path().to_path_buf())
        .find(|path| {
            matches!(
                path.file_name().and_then(|name| name.to_str()),
                Some("cherrystudio.sqlite") | Some("cherry.db")
            )
        })
}

fn read_json_file(path: &Path) -> Result<Value> {
    let metadata = fs::metadata(path).map_err(|error| ChatistoryError::io(path, error))?;
    if metadata.len() > MAX_JSON_BYTES {
        return Err(ChatistoryError::InvalidPayload(format!(
            "{} is {} bytes, above the {} byte limit",
            path.display(),
            metadata.len(),
            MAX_JSON_BYTES
        )));
    }
    let contents = fs::read_to_string(path).map_err(|error| ChatistoryError::io(path, error))?;
    serde_json::from_str(&contents).map_err(ChatistoryError::from)
}

// ---------------------------------------------------------------------------
// v1 IndexedDB backup (data.json)
// ---------------------------------------------------------------------------

fn legacy_conversations(
    root: &Value,
) -> Result<Vec<(IngestConversationPayload, Vec<PreparedAsset>)>> {
    let indexed = root.get("indexedDB").or_else(|| root.get("indexed_db"));
    let Some(indexed) = indexed.and_then(Value::as_object) else {
        return Err(ChatistoryError::InvalidPayload(
            "Cherry Studio backup has no indexedDB section".to_string(),
        ));
    };

    let topics = indexed
        .get("topics")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let all_messages = indexed
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let blocks = indexed
        .get("message_blocks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let files = indexed
        .get("files")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let files_by_id: HashMap<String, Value> = files
        .into_iter()
        .filter_map(|file| {
            let id = file.get("id").and_then(Value::as_str)?.to_string();
            Some((id, file))
        })
        .collect();

    let mut blocks_by_message: HashMap<String, Vec<Value>> = HashMap::new();
    for block in blocks {
        if let Some(id) = block.get("messageId").and_then(Value::as_str) {
            blocks_by_message
                .entry(id.to_string())
                .or_default()
                .push(block);
        }
    }

    let mut out = Vec::new();
    for (index, topic) in topics.iter().enumerate() {
        let Some(topic_object) = topic.as_object() else {
            continue;
        };
        let topic_id = topic_object
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("cherry-topic-{index}"));

        let mut raw_messages: Vec<Value> = topic_object
            .get("messages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if raw_messages.is_empty() {
            raw_messages = all_messages
                .iter()
                .filter(|message| {
                    message.get("topicId").and_then(Value::as_str) == Some(topic_id.as_str())
                })
                .cloned()
                .collect();
        }
        if raw_messages.is_empty() {
            continue;
        }

        let topic_time = topic_object
            .get("createdAt")
            .and_then(time_millis)
            .or_else(|| topic_object.get("updatedAt").and_then(time_millis))
            .unwrap_or_else(now_millis);
        let updated_at = topic_object
            .get("updatedAt")
            .and_then(time_millis)
            .unwrap_or(topic_time)
            .max(topic_time);

        let mut messages: Vec<IngestMessage> = Vec::new();
        let mut prepared: Vec<PreparedAsset> = Vec::new();
        let mut previous: Option<String> = None;
        let mut model: Option<String> = None;

        for (message_index, message) in raw_messages.iter().enumerate() {
            let Some(message) = message.as_object() else {
                continue;
            };
            let message_id = message
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("{topic_id}:msg-{message_index}"));
            let role = role_from(
                message
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("user"),
            );
            if role == MessageRole::System && message.get("content").is_none() {
                continue;
            }

            // Prefer rich `message_blocks` (thinking/code/images/tools) even when
            // legacy `content` is non-empty, ordered by `message.blocks[]`.
            let mut rendered = if let Some(message_blocks) = blocks_by_message.get(&message_id) {
                let mut ordered = message_blocks.clone();
                if let Some(order) = message.get("blocks").and_then(Value::as_array) {
                    let rank: HashMap<&str, usize> = order
                        .iter()
                        .enumerate()
                        .filter_map(|(i, v)| v.as_str().map(|id| (id, i)))
                        .collect();
                    ordered.sort_by_key(|b| {
                        b.get("id")
                            .and_then(Value::as_str)
                            .and_then(|id| rank.get(id).copied())
                            .unwrap_or(usize::MAX)
                    });
                }
                let rich = render_legacy_blocks(&ordered, &files_by_id);
                if rich.is_empty() {
                    render_content(message.get("content"))
                } else {
                    rich
                }
            } else {
                render_content(message.get("content"))
            };
            append_file_refs(message.get("files"), &files_by_id, &mut rendered);

            if rendered.is_empty() {
                continue;
            }

            let created = message
                .get("createdAt")
                .and_then(time_millis)
                .unwrap_or(topic_time);
            if model.is_none() {
                model = message
                    .get("modelId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| {
                        message
                            .get("model")
                            .and_then(|model| model.get("id"))
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    });
            }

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
            messages.push(IngestMessage {
                external_message_id: message_id.clone(),
                external_parent_id: previous.clone(),
                role,
                content_markdown: text,
                thinking_markdown: rendered.thinking,
                model_slug: None,
                created_at: created,
                assets: rendered.assets,
                raw_payload_json: None,
            });
            previous = Some(message_id);
        }

        if messages.is_empty() {
            continue;
        }

        let title = topic_object
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| truncate_title(value, 120))
            .unwrap_or_else(|| {
                messages
                    .iter()
                    .find(|message| {
                        message.role == MessageRole::User
                            && !message.content_markdown.trim().is_empty()
                    })
                    .map(|message| truncate_title(&message.content_markdown, 80))
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| "Cherry Studio chat".to_string())
            });

        let mut metadata = Map::new();
        metadata.insert(
            "origin".to_string(),
            Value::String("cherry_studio".to_string()),
        );
        metadata.insert("format".to_string(), Value::String("indexeddb".to_string()));
        if let Some(assistant_id) = topic_object.get("assistantId").and_then(Value::as_str) {
            metadata.insert(
                "assistant_id".to_string(),
                Value::String(assistant_id.to_string()),
            );
        }

        out.push((
            IngestConversationPayload {
                schema_version: 1,
                platform: Platform::CherryStudio,
                source_type: SourceType::BulkImport,
                external_id: topic_id,
                title,
                model_slug: model,
                workspace_path: None,
                created_at: topic_time,
                updated_at,
                metadata,
                messages,
                replace_messages: false,
            },
            prepared,
        ));
    }

    Ok(out)
}

fn render_legacy_blocks(blocks: &[Value], files: &HashMap<String, Value>) -> RenderedContent {
    let mut text_parts: Vec<String> = Vec::new();
    let mut thinking: Vec<String> = Vec::new();
    let mut assets: Vec<IngestAssetRef> = Vec::new();
    let mut prepared: Vec<(usize, PreparedAssetContent)> = Vec::new();

    for block in blocks {
        let Some(block) = block.as_object() else {
            continue;
        };
        let block_type = block
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("main_text");
        let content = block.get("content").and_then(Value::as_str).unwrap_or("");
        match block_type {
            "main_text" | "text" => {
                if !content.trim().is_empty() {
                    text_parts.push(content.to_string());
                }
            }
            "code" => {
                if !content.trim().is_empty() {
                    let language = block.get("language").and_then(Value::as_str).unwrap_or("");
                    text_parts.push(format!("```{language}\n{}\n```", content.trim_end()));
                }
            }
            "error" => {
                if !content.trim().is_empty() {
                    text_parts.push(format!("> Error\n> {}", content.replace('\n', "\n> ")));
                }
            }
            "thinking" | "reasoning" => {
                if !content.trim().is_empty() {
                    thinking.push(content.to_string());
                }
            }
            "image" => {
                let mut rendered = RenderedContent::default();
                let block_value = Value::Object(block.clone());
                append_block_media(&block_value, files, &mut rendered);
                let base_idx = assets.len();
                assets.extend(rendered.assets);
                for (offset, content) in rendered.prepared {
                    prepared.push((base_idx + offset, content));
                }
            }
            "citation" => {
                if let Some(response) = block.get("response").and_then(Value::as_str) {
                    let citations = block
                        .get("citation")
                        .and_then(Value::as_array)
                        .map(|items| items.len())
                        .unwrap_or(0);
                    if citations > 0 {
                        text_parts.push(format!("{response}\n\n> {citations} source(s)"));
                    }
                }
            }
            "tool" => {
                if let Some(value) = block.get("content") {
                    text_parts.push(format!("**Tool**\n```json\n{}\n```", pretty_json(value)));
                }
            }
            _ => {
                if !content.trim().is_empty() {
                    text_parts.push(content.to_string());
                }
            }
        }
    }

    let text = text_parts.join("\n\n").trim().to_string();
    let thinking = thinking.join("\n\n").trim().to_string();
    RenderedContent {
        text,
        thinking: (!thinking.is_empty()).then_some(thinking),
        assets,
        prepared,
    }
}

fn append_file_refs(
    files: Option<&Value>,
    file_entries: &HashMap<String, Value>,
    rendered: &mut RenderedContent,
) {
    let Some(Value::Array(refs)) = files else {
        return;
    };
    for reference in refs {
        let Some(reference) = reference.as_object() else {
            continue;
        };
        let Some(id) = reference.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(file) = file_entries.get(id) else {
            continue;
        };
        let name = file
            .get("origin_name")
            .or_else(|| file.get("name"))
            .and_then(Value::as_str)
            .unwrap_or(id);
        let mime = file
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("application/octet-stream");
        let asset_type = AssetType::from_mime(mime);

        if let Some(asset) = file_content_asset(file, mime.to_string(), asset_type) {
            rendered.push_asset(asset.0, asset.1);
        } else if rendered.text.is_empty() {
            rendered.text = format!("📎 {name}");
        }
    }
}

fn append_block_media(
    block: &Value,
    file_entries: &HashMap<String, Value>,
    rendered: &mut RenderedContent,
) {
    if let Some(url) = block.get("url").and_then(Value::as_str) {
        if let Some((asset, prepared)) =
            crate::watchers::common::url_asset(url, rendered.assets.len(), AssetType::Image)
        {
            rendered.push_asset(asset, prepared);
            return;
        }
    }
    if let Some(file) = block.get("file").and_then(Value::as_object) {
        let id = file.get("id").and_then(Value::as_str);
        if let Some(entry) = id.and_then(|id| file_entries.get(id)) {
            let mime = entry
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("image/png");
            if let Some((asset, prepared)) =
                file_content_asset(entry, mime.to_string(), AssetType::Image)
            {
                rendered.push_asset(asset, prepared);
            }
        }
    }
}

fn file_content_asset(
    file: &Value,
    mime: String,
    asset_type: AssetType,
) -> Option<(IngestAssetRef, Option<PreparedAssetContent>)> {
    let base64 = file.get("base64").and_then(Value::as_str);
    let bytes = base64
        .map(|value| {
            let trimmed = value
                .split_once("base64,")
                .map(|(_, data)| data)
                .unwrap_or(value);
            decode_base64(trimmed)
        })
        .unwrap_or_else(|| {
            file.get("content")
                .and_then(Value::as_str)
                .map(|content| content.as_bytes().to_vec())
        })?;
    if bytes.is_empty() {
        return None;
    }
    Some((
        IngestAssetRef {
            external_asset_id: file.get("id").and_then(Value::as_str).map(str::to_string),
            asset_type,
            mime_type: mime.clone(),
            original_filename: file
                .get("origin_name")
                .or_else(|| file.get("name"))
                .and_then(Value::as_str)
                .map(str::to_string),
            source_url: None,
            inline_text_content: None,
            sha256: None,
        },
        Some(PreparedAssetContent::Bytes {
            bytes,
            mime_type: Some(mime),
        }),
    ))
}

// ---------------------------------------------------------------------------
// v2 SQLite database
// ---------------------------------------------------------------------------

fn read_database(path: &Path) -> Result<Vec<(IngestConversationPayload, Vec<PreparedAsset>)>> {
    let db = ReadOnlyDb::open(path)?;
    let topics = if crate::watchers::common::table_exists(&db.conn, "topic") {
        read_sqlite_topics(&db, "topic", "message")?
    } else if crate::watchers::common::table_exists(&db.conn, "topics") {
        read_sqlite_topics(&db, "topics", "messages")?
    } else {
        return Err(ChatistoryError::InvalidPayload(format!(
            "{} has no Cherry Studio topic table",
            path.display()
        )));
    };
    Ok(topics)
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn sqlite_columns(conn: &rusqlite::Connection, table: &str) -> HashSet<String> {
    let mut cols = HashSet::new();
    let sql = format!("PRAGMA table_info(\"{}\")", table.replace('"', "\"\""));
    if let Ok(mut stmt) = conn.prepare(&sql) {
        if let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) {
            for name in rows.flatten() {
                cols.insert(name);
            }
        }
    }
    cols
}

fn sql_timestamp_millis(value: rusqlite::types::Value) -> Option<i64> {
    match value {
        rusqlite::types::Value::Integer(n) => {
            Some(crate::watchers::common::normalize_epoch_millis(n))
        }
        rusqlite::types::Value::Real(f) if f.is_finite() => {
            Some(crate::watchers::common::normalize_epoch_millis(f as i64))
        }
        rusqlite::types::Value::Text(s) => {
            let trimmed = s.trim();
            if let Ok(n) = trimmed.parse::<i64>() {
                Some(crate::watchers::common::normalize_epoch_millis(n))
            } else {
                crate::util::parse_rfc3339_millis(trimmed)
            }
        }
        _ => None,
    }
}

fn read_sqlite_topics(
    db: &ReadOnlyDb,
    topic_table: &str,
    message_table: &str,
) -> Result<Vec<(IngestConversationPayload, Vec<PreparedAsset>)>> {
    let t_cols = sqlite_columns(&db.conn, topic_table);
    let m_cols = sqlite_columns(&db.conn, message_table);

    let t_name = if t_cols.contains("name") {
        "name"
    } else {
        "NULL"
    };
    let t_created = if t_cols.contains("createdAt") {
        "createdAt"
    } else {
        "NULL"
    };
    let t_updated = if t_cols.contains("updatedAt") {
        "updatedAt"
    } else {
        "NULL"
    };

    let mut topics: HashMap<String, TopicRow> = HashMap::new();
    let topic_sql = format!("SELECT id, {t_name}, {t_created}, {t_updated} FROM {topic_table}");
    let mut statement = db.conn.prepare(&topic_sql).map_err(sql_error)?;
    let mut rows = statement.query([]).map_err(sql_error)?;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let id: String = row.get(0).map_err(sql_error)?;
        let name: Option<String> = row.get(1).ok().flatten();
        let created_at = row
            .get::<_, rusqlite::types::Value>(2)
            .ok()
            .and_then(sql_timestamp_millis);
        let updated_at = row
            .get::<_, rusqlite::types::Value>(3)
            .ok()
            .and_then(sql_timestamp_millis);
        topics.insert(
            id.clone(),
            TopicRow {
                id,
                name,
                created_at,
                updated_at,
                messages: Vec::new(),
            },
        );
    }
    drop(rows);
    drop(statement);

    let m_parent = if m_cols.contains("parentId") {
        "parentId"
    } else {
        "NULL"
    };
    let m_topic = if m_cols.contains("topicId") {
        "topicId"
    } else {
        "NULL"
    };
    let m_role = if m_cols.contains("role") {
        "role"
    } else {
        "''"
    };
    let m_data = if m_cols.contains("data") {
        "data"
    } else {
        "NULL"
    };
    let m_created = if m_cols.contains("createdAt") {
        "createdAt"
    } else {
        "NULL"
    };
    let order = if m_cols.contains("createdAt") {
        "ORDER BY createdAt"
    } else {
        ""
    };

    let message_sql = format!(
        "SELECT id, {m_parent}, {m_topic}, {m_role}, {m_data}, {m_created} FROM {message_table} {order}"
    );
    let mut statement = db.conn.prepare(&message_sql).map_err(sql_error)?;
    let mut rows = statement.query([]).map_err(sql_error)?;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let id: String = row.get(0).map_err(sql_error)?;
        let parent_id: Option<String> = row.get(1).ok().flatten();
        let topic_id: Option<String> = row.get(2).ok().flatten();
        let role: String = row
            .get::<_, Option<String>>(3)
            .ok()
            .flatten()
            .unwrap_or_default();
        let data_json: Option<String> = row.get(4).ok().flatten();
        let created_at = row
            .get::<_, rusqlite::types::Value>(5)
            .ok()
            .and_then(sql_timestamp_millis)
            .unwrap_or_else(now_millis);
        let Some(topic_id) = topic_id else {
            continue;
        };
        let Some(topic) = topics.get_mut(&topic_id) else {
            continue;
        };
        topic.messages.push(MessageRow {
            id,
            parent_id,
            role,
            data: data_json
                .as_deref()
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .unwrap_or(Value::Null),
            created_at,
        });
    }

    let mut out = Vec::new();
    for (_, topic) in topics {
        if topic.messages.is_empty() {
            continue;
        }
        out.push(build_sqlite_conversation(topic));
    }
    Ok(out)
}

struct TopicRow {
    id: String,
    name: Option<String>,
    created_at: Option<i64>,
    updated_at: Option<i64>,
    messages: Vec<MessageRow>,
}

struct MessageRow {
    id: String,
    parent_id: Option<String>,
    role: String,
    data: Value,
    created_at: i64,
}

fn build_sqlite_conversation(topic: TopicRow) -> (IngestConversationPayload, Vec<PreparedAsset>) {
    let mut messages: Vec<IngestMessage> = Vec::new();
    let mut prepared: Vec<PreparedAsset> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut model: Option<String> = None;
    let mut updated_at = topic.updated_at.unwrap_or(topic.created_at.unwrap_or(0));

    let root_ids: HashSet<String> = topic
        .messages
        .iter()
        .filter(|m| m.role.eq_ignore_ascii_case("root"))
        .map(|m| m.id.clone())
        .collect();

    for message in &topic.messages {
        if message.role.eq_ignore_ascii_case("root") {
            continue;
        }

        let rendered = render_data(&message.data);
        if rendered.is_empty() {
            continue;
        }
        if !seen.insert(message.id.clone()) {
            continue;
        }
        updated_at = updated_at.max(message.created_at);

        if model.is_none() {
            model = message
                .data
                .get("modelId")
                .and_then(Value::as_str)
                .map(str::to_string);
        }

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
        let parent_id = message
            .parent_id
            .as_deref()
            .filter(|pid| !root_ids.contains(*pid) && *pid != "root")
            .map(str::to_string);
        messages.push(IngestMessage {
            external_message_id: message.id.clone(),
            external_parent_id: parent_id,
            role: role_from(&message.role),
            content_markdown: text,
            thinking_markdown: rendered.thinking,
            model_slug: None,
            created_at: message.created_at,
            assets: rendered.assets,
            raw_payload_json: None,
        });
    }

    let created_at = topic.created_at.unwrap_or_else(|| {
        messages
            .first()
            .map(|message| message.created_at)
            .unwrap_or(0)
    });
    updated_at = updated_at.max(created_at);
    let title = topic
        .name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| truncate_title(value, 120))
        .unwrap_or_else(|| {
            messages
                .iter()
                .find(|message| {
                    message.role == MessageRole::User && !message.content_markdown.trim().is_empty()
                })
                .map(|message| truncate_title(&message.content_markdown, 80))
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "Cherry Studio chat".to_string())
        });

    let mut metadata = Map::new();
    metadata.insert(
        "origin".to_string(),
        Value::String("cherry_studio".to_string()),
    );
    metadata.insert("format".to_string(), Value::String("sqlite".to_string()));

    (
        IngestConversationPayload {
            schema_version: 1,
            platform: Platform::CherryStudio,
            source_type: SourceType::BulkImport,
            external_id: topic.id,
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
    )
}

fn render_data(data: &Value) -> RenderedContent {
    let Some(object) = data.as_object() else {
        return render_content(Some(data));
    };

    if let Some(parts) = object.get("parts").and_then(Value::as_array) {
        if !parts.is_empty() {
            return render_content_with(Some(&Value::Array(parts.clone())), |block| {
                let source = block.get("source").and_then(Value::as_object);
                let path = block
                    .get("path")
                    .or_else(|| block.get("filePath"))
                    .and_then(Value::as_str)
                    .or_else(|| {
                        source
                            .and_then(|source| source.get("path"))
                            .and_then(Value::as_str)
                    })?;
                local_file_asset(
                    Path::new(path),
                    AssetType::from_mime(
                        block
                            .get("mediaType")
                            .or_else(|| block.get("mimeType"))
                            .and_then(Value::as_str)
                            .unwrap_or("image/png"),
                    ),
                )
            });
        }
    }

    if let Some(blocks) = object.get("blocks").and_then(Value::as_array) {
        if !blocks.is_empty() {
            return render_legacy_blocks(blocks, &HashMap::new());
        }
    }

    render_content(Some(data))
}

fn sql_error(error: rusqlite::Error) -> ChatistoryError {
    ChatistoryError::InvalidPayload(format!("sqlite: {error}"))
}

/// Re-exported for tests that build synthetic Cherry backups.
#[cfg(test)]
fn topic_fingerprint(value: &Value) -> String {
    crate::util::sha256_hex(value.to_string().as_bytes())[..12].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn legacy_backup() -> Value {
        serde_json::json!({
            "version": 5,
            "localStorage": { "persist:cherry-studio": "{}" },
            "indexedDB": {
                "topics": [{
                    "id": "topic-1",
                    "name": "Refactor plan",
                    "createdAt": "2025-06-27T10:00:00.000Z",
                    "updatedAt": "2025-06-27T10:05:00.000Z",
                    "messages": [
                        { "id": "m1", "role": "user", "content": "Plan the refactor", "createdAt": "2025-06-27T10:00:00.000Z" },
                        { "id": "m2", "role": "assistant", "content": "", "modelId": "openai::gpt-4o", "createdAt": "2025-06-27T10:00:05.000Z" }
                    ]
                }],
                "message_blocks": [
                    { "messageId": "m2", "type": "thinking", "content": "checking modules" },
                    { "messageId": "m2", "type": "main_text", "content": "Split it into modules." },
                    { "messageId": "m2", "type": "code", "content": "fn main() {}", "language": "rust" }
                ],
                "files": []
            }
        })
    }

    #[test]
    fn reads_legacy_topics_and_message_blocks() {
        let conversations = legacy_conversations(&legacy_backup()).unwrap();
        assert_eq!(conversations.len(), 1);
        let (payload, _) = &conversations[0];
        assert_eq!(payload.external_id, "topic-1");
        assert_eq!(payload.title, "Refactor plan");
        assert_eq!(payload.messages.len(), 2);
        assert_eq!(payload.model_slug.as_deref(), Some("openai::gpt-4o"));
        assert!(payload.messages[1]
            .content_markdown
            .contains("Split it into modules."));
        assert!(payload.messages[1].content_markdown.contains("```rust"));
        assert_eq!(
            payload.messages[1].thinking_markdown.as_deref(),
            Some("checking modules")
        );
        assert_eq!(
            payload.messages[1].external_parent_id.as_deref(),
            Some("m1")
        );
    }

    fn create_database(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE topic (id TEXT PRIMARY KEY, name TEXT, createdAt INTEGER, updatedAt INTEGER);
             CREATE TABLE message (id TEXT PRIMARY KEY, parentId TEXT, topicId TEXT, role TEXT, data TEXT, createdAt INTEGER);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO topic VALUES ('t1', 'Roadmap', 1751018400000, 1751018700000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('root', NULL, 't1', 'root', '{}', 1751018400000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('a', 'root', 't1', 'user', ?1, 1751018400000)",
            [
                serde_json::json!({ "parts": [{ "type": "text", "text": "What next?" }] })
                    .to_string(),
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('b', 'a', 't1', 'assistant', ?1, 1751018410000)",
            [serde_json::json!({
                "parts": [
                    { "type": "reasoning", "text": "think" },
                    { "type": "text", "text": "Ship wave 2." }
                ]
            })
            .to_string()],
        )
        .unwrap();
    }

    #[test]
    fn reads_v2_sqlite_topics() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("cherrystudio.sqlite");
        create_database(&db);

        let conversations = read_database(&db).unwrap();
        assert_eq!(conversations.len(), 1);
        let (payload, _) = &conversations[0];
        assert_eq!(payload.external_id, "t1");
        assert_eq!(payload.title, "Roadmap");
        // The synthetic `root` placeholder is not a real message.
        assert_eq!(payload.messages.len(), 2);
        assert_eq!(payload.messages[1].content_markdown, "Ship wave 2.");
        assert_eq!(
            payload.messages[1].thinking_markdown.as_deref(),
            Some("think")
        );
    }

    #[test]
    fn rejects_databases_without_topics() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("empty.db");
        Connection::open(&db).unwrap();
        assert!(read_database(&db).is_err());
    }

    #[test]
    fn fingerprints_are_stable() {
        let value = legacy_backup();
        assert_eq!(topic_fingerprint(&value), topic_fingerprint(&value));
    }
}
