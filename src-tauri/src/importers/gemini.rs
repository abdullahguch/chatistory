//! Google Takeout importer for Gemini activity (`MyActivity.json`).
//!
//! Takeout stores each Gemini interaction as an activity entry. Entries that
//! share a `titleUrl` (`https://gemini.google.com/app/<conversation-id>`) are
//! grouped back into one conversation. Prompts live in `title`; response bodies
//! (`description` / `details` / `response`) may be HTML and are normalized to
//! Markdown. Local media filenames are resolved against the Takeout folder and
//! copied into the vault when present.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use walkdir::WalkDir;

use crate::error::{ChatistoryError, Result};
use crate::ingest::{
    AssetType, IngestAssetRef, IngestConversationPayload, IngestMessage, MessageRole, Platform,
    PreparedAsset, PreparedAssetContent, SourceType,
};
use crate::util::{parse_rfc3339_millis, truncate_title};
use crate::vault::Vault;

use super::html::html_to_markdown;
use super::{
    find_export_file, ingest_payload, mime_from_filename, read_json_file, read_local_asset,
    ImportReport,
};

const MAX_ACTIVITY_BYTES: u64 = 512 * 1024 * 1024;

pub fn import(path: &Path, vault: &Vault) -> Result<ImportReport> {
    let (root, activity_file) = locate(path)?;
    let mut report = ImportReport::new(Platform::Gemini, &activity_file);

    let value = read_json_file(&activity_file)?;
    let entries = value.as_array().ok_or_else(|| {
        ChatistoryError::InvalidPayload(format!(
            "{} must contain a JSON array of activity entries",
            activity_file.display()
        ))
    })?;

    let mut groups: Vec<ActivityGroup> = Vec::new();
    let mut group_index: HashMap<String, usize> = HashMap::new();

    for (index, entry) in entries.iter().enumerate() {
        let Some(object) = entry.as_object() else {
            continue;
        };
        if !is_gemini_entry(object) {
            continue;
        }

        let key = conversation_key(object, index);
        let activity = match parse_activity(object) {
            Some(activity) => activity,
            None => continue,
        };

        let slot = *group_index.entry(key.clone()).or_insert_with(|| {
            let position = groups.len();
            groups.push(ActivityGroup {
                key,
                entries: Vec::new(),
            });
            position
        });
        groups[slot].entries.push(activity);
    }

    for group in groups {
        report.conversations_seen += 1;
        match build_payload(&group, &root, &activity_file) {
            Some((payload, prepared)) => {
                if let Err(error) = ingest_payload(vault, &payload, &prepared, &mut report) {
                    report.skipped += 1;
                    report.record_error(format!("conversation {}: {error}", group.key));
                }
            }
            None => report.skipped += 1,
        }
    }

    Ok(report)
}

pub(crate) fn locate(path: &Path) -> Result<(PathBuf, PathBuf)> {
    if path.is_file() {
        let root = path.parent().unwrap_or(path).to_path_buf();
        return Ok((root, path.to_path_buf()));
    }
    if !path.is_dir() {
        return Err(ChatistoryError::NotFound(path.display().to_string()));
    }

    let direct = path.join("MyActivity.json");
    if direct.is_file() {
        return Ok((path.to_path_buf(), direct));
    }

    let mut fallback: Option<PathBuf> = None;
    for entry in WalkDir::new(path).max_depth(6).into_iter().flatten() {
        if !entry.file_type().is_file() || entry.file_name() != "MyActivity.json" {
            continue;
        }
        let candidate = entry.path().to_path_buf();
        if file_mentions_gemini(&candidate) {
            let root = candidate.parent().unwrap_or(path).to_path_buf();
            return Ok((root, candidate));
        }
        if fallback.is_none() {
            fallback = Some(candidate);
        }
    }

    match fallback {
        Some(found) => {
            let root = found.parent().unwrap_or(path).to_path_buf();
            Ok((root, found))
        }
        None => Err(ChatistoryError::NotFound(format!(
            "MyActivity.json inside {}",
            path.display()
        ))),
    }
}

fn file_mentions_gemini(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if metadata.len() > MAX_ACTIVITY_BYTES {
        return false;
    }
    let Ok(contents) = std::fs::read_to_string(path) else {
        return false;
    };
    let lower = contents.to_ascii_lowercase();
    lower.contains("gemini apps") || lower.contains("gemini.google.com")
}

struct ActivityGroup {
    key: String,
    entries: Vec<ParsedActivity>,
}

struct ParsedActivity {
    time: i64,
    prompt: String,
    response: String,
    media: Vec<String>,
}

fn is_gemini_entry(entry: &Map<String, Value>) -> bool {
    let has_gemini_text = |value: &str| value.to_ascii_lowercase().contains("gemini");

    if entry
        .get("header")
        .and_then(Value::as_str)
        .is_some_and(has_gemini_text)
    {
        return true;
    }
    if entry
        .get("titleUrl")
        .and_then(Value::as_str)
        .is_some_and(|url| url.contains("gemini.google.com"))
    {
        return true;
    }
    for field in ["products", "activityControls"] {
        if let Some(items) = entry.get(field).and_then(Value::as_array) {
            if items.iter().filter_map(Value::as_str).any(has_gemini_text) {
                return true;
            }
        }
    }
    false
}

fn conversation_key(entry: &Map<String, Value>, index: usize) -> String {
    if let Some(url) = entry.get("titleUrl").and_then(Value::as_str) {
        let trimmed = url.trim();
        if let Some(rest) = trimmed.split("/app/").nth(1) {
            let key = rest
                .split(['?', '#', '/'])
                .next()
                .unwrap_or_default()
                .trim();
            if !key.is_empty() {
                return key.to_string();
            }
        }
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    format!("activity-{index}")
}

fn parse_activity(entry: &Map<String, Value>) -> Option<ParsedActivity> {
    let time = entry
        .get("time")
        .and_then(Value::as_str)
        .and_then(parse_rfc3339_millis)
        .unwrap_or(0);

    let prompt = entry
        .get("title")
        .and_then(Value::as_str)
        .map(strip_prompt_prefix)
        .unwrap_or_default();

    let response = render_response(
        entry
            .get("response")
            .or_else(|| entry.get("description"))
            .or_else(|| entry.get("details")),
    );

    let media = extract_media(entry);

    if prompt.trim().is_empty() && response.trim().is_empty() && media.is_empty() {
        return None;
    }

    Some(ParsedActivity {
        time,
        prompt,
        response,
        media,
    })
}

fn strip_prompt_prefix(title: &str) -> String {
    let decoded = super::html::decode_entities(title.trim());
    let lower = decoded.to_ascii_lowercase();
    const PREFIXES: [&str; 4] = ["prompted ", "asked ", "said ", "prompt: "];

    for prefix in PREFIXES {
        if lower.starts_with(prefix) {
            return decoded[prefix.len()..].trim().to_string();
        }
    }
    if lower == "used gemini" || lower == "used gemini apps" {
        return String::new();
    }
    decoded.trim().to_string()
}

fn render_response(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return String::new();
    };

    match value {
        Value::String(text) => html_to_markdown(text),
        Value::Array(items) => items
            .iter()
            .map(|item| render_response(Some(item)))
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        Value::Object(object) => {
            for key in ["text", "html", "body"] {
                if let Some(text) = object.get(key).and_then(Value::as_str) {
                    let rendered = html_to_markdown(text);
                    if !rendered.trim().is_empty() {
                        return rendered;
                    }
                }
            }
            String::new()
        }
        _ => String::new(),
    }
}

fn extract_media(entry: &Map<String, Value>) -> Vec<String> {
    let mut names = Vec::new();
    for field in ["attachments", "media", "files"] {
        let Some(items) = entry.get(field).and_then(Value::as_array) else {
            continue;
        };
        for item in items {
            let name = match item {
                Value::String(name) => Some(name.trim().to_string()),
                Value::Object(object) => object
                    .get("filename")
                    .or_else(|| object.get("file_name"))
                    .or_else(|| object.get("name"))
                    .and_then(Value::as_str)
                    .map(|value| value.trim().to_string()),
                _ => None,
            };
            if let Some(name) = name.filter(|value| !value.is_empty()) {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    names
}

fn build_payload(
    group: &ActivityGroup,
    export_root: &Path,
    export_file: &Path,
) -> Option<(IngestConversationPayload, Vec<PreparedAsset>)> {
    let mut entries: Vec<&ParsedActivity> = group.entries.iter().collect();
    entries.sort_by_key(|entry| entry.time);

    let mut messages = Vec::new();
    let mut prepared = Vec::new();
    let mut previous_assistant: Option<String> = None;
    let mut created_at: Option<i64> = None;
    let mut updated_at: i64 = 0;

    for (counter, activity) in entries.iter().enumerate() {
        let time = if activity.time > 0 { activity.time } else { 0 };
        if !activity.prompt.trim().is_empty() || !activity.media.is_empty() {
            let user_id = format!("u{counter}");
            let mut assets = Vec::new();
            let message_index = messages.len();

            for name in &activity.media {
                let mime_type = mime_from_filename(name).to_string();
                let asset_type = AssetType::from_mime(&mime_type);
                let local = find_export_file(export_file, export_root, name)
                    .and_then(|path| read_local_asset(&path));
                let asset_index = assets.len();
                assets.push(IngestAssetRef {
                    external_asset_id: Some(name.clone()),
                    asset_type,
                    mime_type: mime_type.clone(),
                    original_filename: Some(name.clone()),
                    source_url: None,
                    inline_text_content: None,
                    sha256: None,
                });
                if let Some(bytes) = local {
                    prepared.push(PreparedAsset {
                        message_index,
                        asset_index,
                        content: PreparedAssetContent::Bytes {
                            bytes,
                            mime_type: Some(mime_type),
                        },
                    });
                }
            }

            messages.push(IngestMessage {
                external_message_id: user_id.clone(),
                external_parent_id: previous_assistant.clone(),
                role: MessageRole::User,
                content_markdown: activity.prompt.clone(),
                thinking_markdown: None,
                model_slug: None,
                created_at: time,
                assets,
                raw_payload_json: None,
            });
            created_at = Some(created_at.map_or(time, |current| current.min(time)));
            updated_at = updated_at.max(time);
            previous_assistant = Some(user_id);
        }

        if !activity.response.trim().is_empty() {
            let assistant_id = format!("a{counter}");
            let parent = messages
                .last()
                .map(|message: &IngestMessage| message.external_message_id.clone());
            messages.push(IngestMessage {
                external_message_id: assistant_id.clone(),
                external_parent_id: parent,
                role: MessageRole::Assistant,
                content_markdown: activity.response.clone(),
                thinking_markdown: None,
                model_slug: None,
                created_at: time,
                assets: Vec::new(),
                raw_payload_json: None,
            });
            created_at = Some(created_at.map_or(time, |current| current.min(time)));
            updated_at = updated_at.max(time);
            previous_assistant = Some(assistant_id);
        }
    }

    if messages.is_empty() {
        return None;
    }

    let title = messages
        .iter()
        .find(|message| {
            message.role == MessageRole::User && !message.content_markdown.trim().is_empty()
        })
        .map(|message| truncate_title(&message.content_markdown, 80))
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| format!("Gemini activity {}", group.key));

    let mut metadata = Map::new();
    metadata.insert(
        "origin".to_string(),
        Value::String("gemini_takeout".to_string()),
    );
    metadata.insert("activity_key".to_string(), Value::String(group.key.clone()));

    let created_at = created_at.unwrap_or(0);
    Some((
        IngestConversationPayload {
            schema_version: 1,
            platform: Platform::Gemini,
            source_type: SourceType::BulkImport,
            external_id: group.key.clone(),
            title,
            model_slug: None,
            workspace_path: None,
            created_at,
            updated_at: updated_at.max(created_at),
            metadata,
            messages,
            replace_messages: false,
        },
        prepared,
    ))
}
