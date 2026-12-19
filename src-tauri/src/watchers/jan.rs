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
    let mut previous: Option<String> = None;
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
        let rendered = render_content(message.get("content"));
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
        for (asset_index, content) in rendered.prepared.into_iter().enumerate() {
            prepared.push(PreparedAsset {
                message_index: messages.len(),
                asset_index,
                content,
            });
        }
        if model.is_none() {
            model = message
                .get("metadata")
                .and_then(|metadata| metadata.get("model"))
                .and_then(Value::as_str)
                .or_else(|| message.get("model").and_then(Value::as_str))
                .map(str::to_string);
        }

        messages.push(IngestMessage {
            external_message_id: message_id.clone(),
            external_parent_id: previous.clone(),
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
        });
        previous = Some(message_id);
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
