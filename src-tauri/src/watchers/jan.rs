//! Jan desktop adapter (`<JAN_DATA_DIR>/threads/<thread_id>/`).
//!
//! Jan stores each thread as a directory with `thread.json` (metadata) and
//! `messages.jsonl` (one message per line). Older releases used a
//! `messages.json` array instead, which is still accepted.
//!
//! ```json
//! // thread.json
//! { "id": "8f2c…", "title": "Hello", "created": 1751012639307, "updated": 1751012639307, "model": { "id": "…" } }
//!
//! // messages.jsonl
//! { "id": "01JY…", "role": "assistant", "created_at": 1751012639307,
//!   "content": [ { "type": "text", "text": { "value": "Hi!" } } ] }
//! ```

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::error::{ChatistoryError, Result};
use crate::ingest::{
    IngestConversationPayload, IngestMessage, Platform, PreparedAsset, SourceType,
};
use crate::util::now_millis;
use crate::vault::Vault;

use super::common::{
    clean_title, file_modified_millis, first_user_title, render_content, role_from, time_millis,
};
use super::AdapterScan;

const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

pub fn is_relevant(root: &Path, path: &Path) -> bool {
    if !path.starts_with(root.join("threads")) {
        return false;
    }
    matches!(
        path.file_name().and_then(|name| name.to_str()),
        Some("thread.json") | Some("messages.jsonl") | Some("messages.json")
    )
}

pub fn scan_root(vault: &Vault, root: &Path) -> AdapterScan {
    let mut scan = AdapterScan::default();
    let threads = root.join("threads");
    if !threads.is_dir() {
        return scan;
    }

    let mut directories: Vec<PathBuf> = fs::read_dir(&threads)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.path().is_dir())
                .map(|entry| entry.path())
                .collect()
        })
        .unwrap_or_default();
    directories.sort();

    for directory in directories {
        match ingest_thread(vault, &directory) {
            Ok((conversations, messages)) => {
                scan.conversations += conversations;
                scan.messages += messages;
            }
            Err(error) => scan.record_error(format!("{}: {error}", directory.display())),
        }
    }

    scan
}

/// Ingest the thread that owns `path` (any of its files can trigger this).
pub fn ingest_file(vault: &Vault, path: &Path) -> Result<(u64, u64)> {
    let directory = path.parent().unwrap_or(path);
    ingest_thread(vault, directory)
}

fn ingest_thread(vault: &Vault, directory: &Path) -> Result<(u64, u64)> {
    let Some((payload, prepared)) = build_thread(directory)? else {
        return Ok((0, 0));
    };
    let outcome = crate::ingest::process_payload(vault.db(), &payload)?;
    if !prepared.is_empty() {
        crate::ingest::persist_payload_assets(vault, &payload, &prepared)?;
    }
    Ok((
        1,
        (outcome.inserted_messages + outcome.updated_messages) as u64,
    ))
}

pub fn build_thread(
    directory: &Path,
) -> Result<Option<(IngestConversationPayload, Vec<PreparedAsset>)>> {
    let thread_path = directory.join("thread.json");
    let thread = read_json(&thread_path)?;
    let thread = thread.as_ref().and_then(Value::as_object);

    let messages_path = if directory.join("messages.jsonl").is_file() {
        directory.join("messages.jsonl")
    } else if directory.join("messages.json").is_file() {
        directory.join("messages.json")
    } else {
        return Ok(None);
    };

    let raw_messages = read_messages(&messages_path)?;
    if raw_messages.is_empty() {
        return Ok(None);
    }

    let thread_id = thread
        .and_then(|thread| thread.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            directory
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "jan-thread".to_string());

    let modified = file_modified_millis(&messages_path).unwrap_or_else(now_millis);
    let created_at = thread
        .and_then(|thread| thread.get("created"))
        .and_then(time_millis)
        .unwrap_or(modified);
    let mut updated_at = thread
        .and_then(|thread| thread.get("updated"))
        .and_then(time_millis)
        .unwrap_or(modified)
        .max(created_at);

    let mut messages: Vec<IngestMessage> = Vec::new();
    let mut prepared: Vec<PreparedAsset> = Vec::new();
    let mut index_by_id: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut model: Option<String> = thread
        .and_then(|thread| thread.get("model"))
        .and_then(|model| {
            model
                .as_str()
                .or_else(|| model.get("id").and_then(Value::as_str))
        })
        .map(str::to_string);

    for (index, message) in raw_messages.iter().enumerate() {
        let Some(message) = message.as_object() else {
            continue;
        };
        let mut rendered = render_content(message.get("content"));
        // Resolve local attachments stored under `threads/<id>/files/`
        if let Some(attachments) = message
            .get("metadata")
            .and_then(|m| m.get("attachments"))
            .or_else(|| message.get("attachments"))
            .and_then(Value::as_array)
        {
            for att in attachments {
                let Some(att_obj) = att.as_object() else {
                    continue;
                };
                if let Some(raw_path) = att_obj
                    .get("path")
                    .or_else(|| att_obj.get("url"))
                    .and_then(Value::as_str)
                {
                    let trimmed = raw_path.trim_start_matches("file://");
                    let candidate = {
                        let p = Path::new(trimmed);
                        if p.is_file() {
                            p.to_path_buf()
                        } else {
                            directory
                                .join("files")
                                .join(p.file_name().unwrap_or_default())
                        }
                    };
                    if candidate.is_file() {
                        let kind = att_obj
                            .get("type")
                            .and_then(Value::as_str)
                            .map(crate::ingest::AssetType::from_mime)
                            .unwrap_or(crate::ingest::AssetType::Document);
                        if let Some((asset, prep)) =
                            crate::watchers::common::local_file_asset(&candidate, kind)
                        {
                            rendered.push_asset(asset, prep);
                        }
                    }
                }
            }
        }
        // Extract `<think>...</think>` blocks and `metadata.reasoning`.
        if rendered.thinking.is_none() {
            if let Some(raw_reasoning) = message
                .get("metadata")
                .and_then(|m| m.get("reasoning"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                rendered.thinking = Some(raw_reasoning.to_string());
            } else if let Some((cleaned, think)) = extract_think_tags(&rendered.text) {
                rendered.text = cleaned;
                rendered.thinking = Some(think);
            }
        }
        if rendered.is_empty() {
            continue;
        }

        let message_id = message
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{thread_id}:msg-{index}"));
        let created = message
            .get("created_at")
            .or_else(|| message.get("createdAt"))
            .and_then(time_millis)
            .unwrap_or(created_at);
        updated_at = updated_at.max(created);

        let text = if rendered.text.trim().is_empty()
            && rendered.assets.is_empty()
            && rendered.thinking.is_some()
        {
            "*(reasoning only)*".to_string()
        } else {
            rendered.text_or_placeholder("_[image]_")
        };
        if model.is_none() {
            model = message
                .get("metadata")
                .and_then(|metadata| metadata.get("model"))
                .and_then(Value::as_str)
                .or_else(|| message.get("model").and_then(Value::as_str))
                .map(str::to_string);
        }

        let ingest_msg = IngestMessage {
            external_message_id: message_id.clone(),
            external_parent_id: None,
            role: role_from(
                message
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("user"),
            ),
            content_markdown: text,
            thinking_markdown: rendered.thinking,
            model_slug: None,
            created_at: created,
            assets: rendered.assets,
            raw_payload_json: None,
        };

        // Append-only messages.jsonl may repeat message IDs on edit/stream update;
        // replace in-place so validation never rejects duplicates.
        let target_index = if let Some(&existing_idx) = index_by_id.get(&message_id) {
            messages[existing_idx] = ingest_msg;
            prepared.retain(|p| p.message_index != existing_idx);
            existing_idx
        } else {
            let idx = messages.len();
            index_by_id.insert(message_id, idx);
            messages.push(ingest_msg);
            idx
        };
        for (asset_index, content) in rendered.prepared {
            prepared.push(PreparedAsset {
                message_index: target_index,
                asset_index,
                content,
            });
        }
    }

    // Link surviving deduplicated messages sequentially.
    let mut previous: Option<String> = None;
    for msg in &mut messages {
        msg.external_parent_id = previous.clone();
        previous = Some(msg.external_message_id.clone());
    }

    if messages.is_empty() {
        return Ok(None);
    }

    let title = clean_title(
        thread
            .and_then(|thread| thread.get("title"))
            .and_then(Value::as_str),
        &first_user_title(&messages, "Jan thread"),
    );

    let mut metadata = Map::new();
    metadata.insert("origin".to_string(), Value::String("jan".to_string()));
    metadata.insert("thread_id".to_string(), Value::String(thread_id.clone()));

    Ok(Some((
        IngestConversationPayload {
            schema_version: 1,
            platform: Platform::Jan,
            source_type: SourceType::DesktopWatcher,
            external_id: thread_id,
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
    )))
}

fn extract_think_tags(text: &str) -> Option<(String, String)> {
    let mut cleaned = String::new();
    let mut thinking = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("<think>") {
        cleaned.push_str(&rest[..start]);
        let after_start = &rest[start + "<think>".len()..];
        if let Some(end) = after_start.find("</think>") {
            let block = after_start[..end].trim();
            if !block.is_empty() {
                thinking.push(block.to_string());
            }
            rest = &after_start[end + "</think>".len()..];
        } else {
            let block = after_start.trim();
            if !block.is_empty() {
                thinking.push(block.to_string());
            }
            rest = "";
            break;
        }
    }
    if thinking.is_empty() {
        return None;
    }
    cleaned.push_str(rest);
    Some((cleaned.trim().to_string(), thinking.join("\n\n")))
}

fn read_json(path: &Path) -> Result<Option<Value>> {
    if !path.is_file() {
        return Ok(None);
    }
    let metadata = fs::metadata(path).map_err(|error| ChatistoryError::io(path, error))?;
    if metadata.len() > MAX_FILE_BYTES {
        return Err(ChatistoryError::InvalidPayload(format!(
            "{} is {} bytes, above the {} byte limit",
            path.display(),
            metadata.len(),
            MAX_FILE_BYTES
        )));
    }
    let contents = fs::read_to_string(path).map_err(|error| ChatistoryError::io(path, error))?;
    Ok(serde_json::from_str(&contents).ok())
}

fn read_messages(path: &Path) -> Result<Vec<Value>> {
    let metadata = fs::metadata(path).map_err(|error| ChatistoryError::io(path, error))?;
    if metadata.len() > MAX_FILE_BYTES {
        return Err(ChatistoryError::InvalidPayload(format!(
            "{} is {} bytes, above the {} byte limit",
            path.display(),
            metadata.len(),
            MAX_FILE_BYTES
        )));
    }
    let contents = fs::read_to_string(path).map_err(|error| ChatistoryError::io(path, error))?;

    if path.extension().and_then(|extension| extension.to_str()) == Some("jsonl") {
        return Ok(contents
            .lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .collect());
    }

    Ok(serde_json::from_str::<Value>(&contents)
        .ok()
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn matches_thread_files_only() {
        let root = Path::new("/tmp/Jan/data");
        assert!(is_relevant(
            root,
            Path::new("/tmp/Jan/data/threads/t1/messages.jsonl")
        ));
        assert!(is_relevant(
            root,
            Path::new("/tmp/Jan/data/threads/t1/thread.json")
        ));
        assert!(!is_relevant(
            root,
            Path::new("/tmp/Jan/data/threads/t1/other.json")
        ));
        assert!(!is_relevant(root, Path::new("/tmp/Jan/data/logs/app.log")));
    }

    #[test]
    fn renders_jan_text_blocks() {
        let content = json!([
            { "type": "text", "text": { "value": "Hello!" } },
            { "type": "text", "text": { "value": "How can I help?" } }
        ]);
        let rendered = render_content(Some(&content));
        assert_eq!(rendered.text, "Hello!\n\nHow can I help?");
    }
}
