//! Chatbox importer.
//!
//! Chatbox keeps its sessions in the renderer's IndexedDB, so the importer
//! reads the app's own JSON exports instead:
//!
//! - **Export sessions** — a JSON array of session objects.
//! - **Per-session files** — `sessions/<id>.json`, also accepted as a folder.
//!
//! Session shape: `{ id, name, messages[], createdAt, updatedAt }`. Messages
//! carry `{ id, role, content, timestamp, model }`, where `content` is a string
//! or a parts array (`text`, `image_url`, …). Chatbox does not store native
//! parent links, so the import chains messages in file order.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use walkdir::WalkDir;

use crate::error::{ChatistoryError, Result};
use crate::ingest::{IngestConversationPayload, IngestMessage, Platform, SourceType};
use crate::util::{now_millis, truncate_title};
use crate::vault::Vault;
use crate::watchers::common::{first_user_title, render_content, role_from, time_millis};

use super::{ingest_payload, ImportReport};

const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_SCAN_DEPTH: usize = 4;

pub fn import(path: &Path, vault: &Vault) -> Result<ImportReport> {
    let files = collect_files(path)?;
    let mut report = ImportReport::new(Platform::Chatbox, path);

    for file in files {
        match import_file(&file, vault, &mut report) {
            Ok(found) => {
                if !found {
                    report.skipped += 1;
                }
            }
            Err(error) => {
                report.skipped += 1;
                report.record_error(format!("{}: {error}", file.display()));
            }
        }
    }

    if report.conversations_seen == 0 && report.errors.is_empty() {
        return Err(ChatistoryError::NotFound(format!(
            "no Chatbox session exports inside {}",
            path.display()
        )));
    }

    Ok(report)
}

fn collect_files(path: &Path) -> Result<Vec<PathBuf>> {
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    if !path.is_dir() {
        return Err(ChatistoryError::NotFound(path.display().to_string()));
    }

    let mut files: Vec<PathBuf> = WalkDir::new(path)
        .min_depth(1)
        .max_depth(MAX_SCAN_DEPTH)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .filter(|entry| {
            entry
                .path()
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
        })
        .map(|entry| entry.path().to_path_buf())
        .collect();
    files.sort();
    files.dedup();

    if files.is_empty() {
        return Err(ChatistoryError::NotFound(format!(
            "no .json session exports inside {}",
            path.display()
        )));
    }
    Ok(files)
}

fn import_file(path: &Path, vault: &Vault, report: &mut ImportReport) -> Result<bool> {
    let metadata = fs::metadata(path).map_err(|error| ChatistoryError::io(path, error))?;
    if metadata.len() > MAX_FILE_BYTES {
        return Err(ChatistoryError::InvalidPayload(format!(
            "{} is larger than {} bytes",
            path.display(),
            MAX_FILE_BYTES
        )));
    }
    let contents = fs::read_to_string(path).map_err(|error| ChatistoryError::io(path, error))?;
    let value: Value = serde_json::from_str(&contents)
        .map_err(|error| ChatistoryError::InvalidPayload(format!("{}: {error}", path.display())))?;

    let mut sessions = Vec::new();
    collect_sessions(&value, &mut sessions);
    if sessions.is_empty() {
        return Ok(false);
    }

    let fallback_id = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("chatbox-session");

    for (index, session) in sessions.iter().enumerate() {
        let Some((payload, prepared)) =
            build_payload(session.as_object(), fallback_id, index, path)
        else {
            report.skipped += 1;
            continue;
        };
        report.conversations_seen += 1;
        if let Err(error) = ingest_payload(vault, &payload, &prepared, report) {
            report.skipped += 1;
            report.record_error(format!("{}: {error}", payload.external_id));
        }
    }
    Ok(true)
}

fn collect_sessions(value: &Value, out: &mut Vec<Value>) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_sessions(item, out);
            }
        }
        Value::Object(object) => {
            for key in ["sessions", "chat-sessions"] {
                if let Some(sessions) = object.get(key).and_then(Value::as_array) {
                    out.extend(sessions.iter().cloned());
                    return;
                }
            }
            if object.get("messages").and_then(Value::as_array).is_some() {
                out.push(value.clone());
            }
        }
        _ => {}
    }
}

fn build_payload(
    session: Option<&Map<String, Value>>,
    fallback_id: &str,
    index: usize,
    path: &Path,
) -> Option<(IngestConversationPayload, Vec<crate::ingest::PreparedAsset>)> {
    let session = session?;
    let raw_messages = session.get("messages").and_then(Value::as_array)?;
    if raw_messages.is_empty() {
        return None;
    }

    let external_id = string_field(session, &["id", "sessionId", "uuid"])
        .unwrap_or_else(|| format!("{fallback_id}-{index}"));
    let file_modified = fs::metadata(path)
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or_else(now_millis);

    let mut messages: Vec<IngestMessage> = Vec::new();
    let mut prepared: Vec<crate::ingest::PreparedAsset> = Vec::new();
    let mut previous: Option<String> = None;
    let mut model = string_field(session, &["model", "modelId"]);

    for (message_index, message) in raw_messages.iter().enumerate() {
        let Some(message) = message.as_object() else {
            continue;
        };
        let rendered = render_content(
            message
                .get("contentParts")
                .or_else(|| message.get("content"))
                .or_else(|| message.get("text"))
                .or_else(|| message.get("parts")),
        );
        let thinking = rendered.thinking.clone().or_else(|| {
            string_field(
                message,
                &["reasoningContent", "reasoning_content", "thinking"],
            )
        });
        if rendered.text.trim().is_empty() && thinking.is_none() && rendered.assets.is_empty() {
            continue;
        }

        let id = string_field(message, &["id", "messageId"])
            .unwrap_or_else(|| format!("{external_id}:msg-{message_index}"));
        if messages
            .iter()
            .any(|existing| existing.external_message_id == id)
        {
            continue;
        }
        let created = millis_field(
            message,
            &["timestamp", "createdAt", "created_at", "created"],
        )
        .unwrap_or(file_modified);
        if model.is_none() {
            model = string_field(message, &["model", "modelId", "model_id"]);
        }

        let content_markdown = rendered.text_or_placeholder("_[attachment]_");
        let target_msg_index = messages.len();
        for (asset_index, content) in rendered.prepared {
            prepared.push(crate::ingest::PreparedAsset {
                message_index: target_msg_index,
                asset_index,
                content,
            });
        }

        messages.push(IngestMessage {
            external_message_id: id.clone(),
            external_parent_id: previous.clone(),
            role: role_from(
                message
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("user"),
            ),
            content_markdown,
            thinking_markdown: thinking,
            model_slug: None,
            created_at: created,
            assets: rendered.assets,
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
        .unwrap_or(file_modified);
    let last_created = messages
        .iter()
        .map(|message| message.created_at)
        .filter(|value| *value > 0)
        .max()
        .unwrap_or(first_created);
    let created_at = millis_field(session, &["createdAt", "created_at"]).unwrap_or(first_created);
    let updated_at = millis_field(session, &["updatedAt", "updated_at"])
        .unwrap_or(last_created)
        .max(created_at);

    let title = string_field(session, &["name", "title"])
        .map(|title| truncate_title(&title, 120))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| first_user_title(&messages, "Chatbox chat"));

    let mut metadata = Map::new();
    metadata.insert("origin".into(), Value::from("chatbox_import"));
    if let Some(source) = session.get("source").and_then(Value::as_str) {
        metadata.insert("source".into(), Value::from(source));
    }

    Some((
        IngestConversationPayload {
            schema_version: 1,
            platform: Platform::Chatbox,
            source_type: SourceType::BulkImport,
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
    ))
}

fn string_field(object: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        object
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    })
}

fn millis_field(object: &Map<String, Value>, keys: &[&str]) -> Option<i64> {
    keys.iter()
        .find_map(|key| object.get(*key).and_then(time_millis))
}
