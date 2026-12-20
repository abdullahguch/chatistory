//! Claude web export importer (`conversations.json`).
//!
//! Each conversation carries `chat_messages[]` with `sender` (`human` or
//! `assistant`), optional content blocks (`text`, `thinking`, `tool_use`,
//! `tool_result`) and attachments. Extracted attachment text is stored inline;
//! files shipped alongside the export are copied into the vault.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::error::{ChatistoryError, Result};
use crate::ingest::{
    AssetType, IngestAssetRef, IngestConversationPayload, IngestMessage, MessageRole, Platform,
    PreparedAsset, PreparedAssetContent, SourceType,
};
use crate::util::{now_millis, parse_rfc3339_millis, truncate_title};
use crate::vault::Vault;

use super::{
    find_export_file, ingest_payload, locate_export_file, mime_from_filename, read_json_file,
    read_local_asset, ImportReport,
};

pub fn import(path: &Path, vault: &Vault) -> Result<ImportReport> {
    let _temp_dir: Option<tempfile::TempDir>;
    let search_path: PathBuf;

    if path.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
    {
        let dir = extract_zip_to_temp(path)?;
        search_path = dir.path().to_path_buf();
        _temp_dir = Some(dir);
    } else {
        search_path = path.to_path_buf();
        _temp_dir = None;
    }

    let (root, conversations_file) = locate_export_file(&search_path, "conversations.json")?;
    let mut report = ImportReport::new(Platform::Claude, path);

    let value = read_json_file(&conversations_file)?;
    let conversations = value.as_array().ok_or_else(|| {
        ChatistoryError::InvalidPayload(format!(
            "{} must contain a JSON array of conversations",
            conversations_file.display()
        ))
    })?;

    for (index, conversation) in conversations.iter().enumerate() {
        report.conversations_seen += 1;
        match build_payload(conversation, &root, &conversations_file) {
            Ok(Some((payload, prepared))) => {
                if let Err(error) = ingest_payload(vault, &payload, &prepared, &mut report) {
                    report.skipped += 1;
                    report.record_error(format!(
                        "conversation {}: {error}",
                        conversation_label(conversation, index)
                    ));
                }
            }
            Ok(None) => {
                report.skipped += 1;
            }
            Err(error) => {
                report.skipped += 1;
                report.record_error(format!(
                    "conversation {}: {error}",
                    conversation_label(conversation, index)
                ));
            }
        }
    }

    Ok(report)
}

fn extract_zip_to_temp(zip_path: &Path) -> Result<tempfile::TempDir> {
    let file = fs::File::open(zip_path).map_err(|error| ChatistoryError::io(zip_path, error))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|error| {
        ChatistoryError::InvalidPayload(format!("invalid zip archive: {error}"))
    })?;
    let dir = tempfile::Builder::new()
        .prefix("chatistory-claude-")
        .tempdir()
        .map_err(|error| ChatistoryError::io(zip_path, error))?;
    let mut total_bytes: u64 = 0;
    const MAX_EXTRACT_BYTES: u64 = 4 * 1024 * 1024 * 1024;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|error| {
            ChatistoryError::InvalidPayload(format!("zip entry error: {error}"))
        })?;
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        let target = dir.path().join(rel);
        if entry.is_dir() {
            let _ = fs::create_dir_all(&target);
            continue;
        }
        if let Some(parent) = target.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mut out =
            fs::File::create(&target).map_err(|error| ChatistoryError::io(&target, error))?;
        let copied =
            io::copy(&mut entry, &mut out).map_err(|error| ChatistoryError::io(&target, error))?;
        total_bytes = total_bytes.saturating_add(copied);
        if total_bytes > MAX_EXTRACT_BYTES {
            return Err(ChatistoryError::InvalidPayload(
                "export archive exceeds size limit".to_string(),
            ));
        }
    }
    Ok(dir)
}

fn conversation_label(conversation: &Value, index: usize) -> String {
    conversation
        .get("uuid")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("#{index}"))
}

fn build_payload(
    conversation: &Value,
    export_root: &Path,
    export_file: &Path,
) -> Result<Option<(IngestConversationPayload, Vec<PreparedAsset>)>> {
    let Some(object) = conversation.as_object() else {
        return Err(ChatistoryError::InvalidPayload(
            "conversation entry must be a JSON object".to_string(),
        ));
    };

    let external_id = object
        .get("uuid")
        .or_else(|| object.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            ChatistoryError::InvalidPayload("conversation is missing its uuid".to_string())
        })?
        .to_string();

    let Some(chat_messages) = object.get("chat_messages").and_then(Value::as_array) else {
        return Ok(None);
    };

    let conversation_model = object
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    let mut created_at = parse_time(object.get("created_at")).unwrap_or_else(now_millis);
    let mut updated_at = parse_time(object.get("updated_at")).unwrap_or(created_at);
    let mut messages = Vec::new();
    let mut prepared = Vec::new();

    for (message_index, chat_message) in chat_messages.iter().enumerate() {
        let Some(message) = chat_message.as_object() else {
            continue;
        };
        let sender = message
            .get("sender")
            .and_then(Value::as_str)
            .unwrap_or("human");
        let role = match sender {
            "assistant" => MessageRole::Assistant,
            "system" => MessageRole::System,
            _ => MessageRole::User,
        };

        let fallback_id = format!("{external_id}:{message_index}");
        let preferred_id = message
            .get("uuid")
            .or_else(|| message.get("id"))
            .and_then(Value::as_str)
            .unwrap_or(&fallback_id);
        let message_id = if preferred_id.trim().is_empty() {
            fallback_id
        } else {
            preferred_id.trim().to_string()
        };

        // Claude exports occasionally repeat a message UUID; keep the first one.
        if messages
            .iter()
            .any(|item: &IngestMessage| item.external_message_id == message_id)
        {
            continue;
        }

        let rendered = render_message_content(message);
        let mut assets = Vec::new();
        let message_index = messages.len();

        collect_attachments(
            message.get("attachments").and_then(Value::as_array),
            &mut assets,
            &mut prepared,
            message_index,
            export_root,
            export_file,
            false,
        );
        collect_attachments(
            message.get("files").and_then(Value::as_array),
            &mut assets,
            &mut prepared,
            message_index,
            export_root,
            export_file,
            true,
        );

        let content = if rendered.text.trim().is_empty() {
            message
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        } else {
            rendered.text
        };

        if content.trim().is_empty() && assets.is_empty() {
            // Prepared entries were not created because attachments are absent.
            continue;
        }

        let parent_id = message
            .get("parent_message_uuid")
            .or_else(|| message.get("parent_message_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| {
                !value.is_empty()
                    && *value != message_id
                    && *value != "00000000-0000-4000-8000-000000000000"
            })
            .map(str::to_string)
            .or_else(|| {
                messages
                    .last()
                    .map(|prev: &IngestMessage| prev.external_message_id.clone())
            });

        let message_time = parse_time(message.get("created_at"))
            .or_else(|| parse_time(message.get("updated_at")))
            .unwrap_or(created_at);
        created_at = created_at.min(message_time);
        updated_at = updated_at.max(message_time);

        let model_slug = message
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| conversation_model.clone());

        messages.push(IngestMessage {
            external_message_id: message_id,
            external_parent_id: parent_id,
            role,
            content_markdown: content,
            thinking_markdown: rendered
                .thinking
                .filter(|text| !text.trim().is_empty())
                .map(|text| text.trim().to_string()),
            model_slug,
            created_at: message_time,
            assets,
            raw_payload_json: None,
        });
    }

    if messages.is_empty() {
        return Ok(None);
    }

    let mut title = object
        .get("name")
        .or_else(|| object.get("title"))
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
            .unwrap_or_else(|| "Untitled".to_string());
    }

    let mut metadata = Map::new();
    metadata.insert(
        "origin".to_string(),
        Value::String("claude_export".to_string()),
    );

    Ok(Some((
        IngestConversationPayload {
            schema_version: 1,
            platform: Platform::Claude,
            source_type: SourceType::BulkImport,
            external_id,
            title,
            model_slug: conversation_model,
            workspace_path: None,
            created_at,
            updated_at: updated_at.max(created_at),
            metadata,
            messages,
            replace_messages: false,
        },
        prepared,
    )))
}

struct RenderedContent {
    text: String,
    thinking: Option<String>,
}

fn render_message_content(message: &Map<String, Value>) -> RenderedContent {
    let blocks = message.get("content").and_then(Value::as_array);
    let mut text_parts = Vec::new();
    let mut thinking_parts = Vec::new();

    if let Some(blocks) = blocks {
        for block in blocks {
            let Some(object) = block.as_object() else {
                if let Some(text) = block.as_str() {
                    text_parts.push(text.to_string());
                }
                continue;
            };
            match object.get("type").and_then(Value::as_str).unwrap_or("text") {
                "thinking" => {
                    if let Some(thinking) = object
                        .get("thinking")
                        .or_else(|| object.get("text"))
                        .and_then(Value::as_str)
                    {
                        if !thinking.trim().is_empty() {
                            thinking_parts.push(thinking.to_string());
                        }
                    }
                }
                "tool_use" => {
                    let name = object.get("name").and_then(Value::as_str).unwrap_or("tool");
                    let input = object
                        .get("input")
                        .map(pretty_json)
                        .unwrap_or_else(|| "{}".to_string());
                    text_parts.push(format!("**Tool call: {name}**\n```json\n{input}\n```"));
                }
                "image" => {
                    if let Some(source) = object.get("source").and_then(Value::as_object) {
                        let media = source
                            .get("media_type")
                            .and_then(Value::as_str)
                            .unwrap_or("image/png");
                        text_parts.push(format!("_[image: {media}]_"));
                    } else {
                        text_parts.push("_[image]_".to_string());
                    }
                }
                "tool_result" => {
                    let result = object
                        .get("content")
                        .map(flatten_blocks)
                        .unwrap_or_default();
                    if !result.trim().is_empty() {
                        text_parts.push(format!("```text\n{result}\n```"));
                    }
                }
                _ => {
                    if let Some(text) = object.get("text").and_then(Value::as_str) {
                        if !text.trim().is_empty() {
                            text_parts.push(text.to_string());
                        }
                    }
                }
            }
        }
    }

    RenderedContent {
        text: text_parts.join("\n\n"),
        thinking: if thinking_parts.is_empty() {
            None
        } else {
            Some(thinking_parts.join("\n\n"))
        },
    }
}

fn flatten_blocks(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(flatten_blocks)
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        Value::Object(object) => object
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| pretty_json(value)),
        _ => String::new(),
    }
}

fn pretty_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

fn collect_attachments(
    attachments: Option<&Vec<Value>>,
    assets: &mut Vec<IngestAssetRef>,
    prepared: &mut Vec<PreparedAsset>,
    message_index: usize,
    export_root: &Path,
    export_file: &Path,
    is_file: bool,
) {
    let Some(attachments) = attachments else {
        return;
    };

    for attachment in attachments {
        let Some(object) = attachment.as_object() else {
            continue;
        };
        let file_name = object
            .get("file_name")
            .or_else(|| object.get("filename"))
            .or_else(|| object.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let raw_type = object
            .get("file_type")
            .or_else(|| object.get("mime_type"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let mime_type = match raw_type {
            Some(ft) if ft.contains('/') => ft.to_string(),
            Some(short) => match short.to_ascii_lowercase().as_str() {
                "pdf" => "application/pdf".to_string(),
                "txt" | "text" | "log" => "text/plain".to_string(),
                "md" | "markdown" => "text/markdown".to_string(),
                "csv" => "text/csv".to_string(),
                "json" => "application/json".to_string(),
                "html" | "htm" => "text/html".to_string(),
                "png" => "image/png".to_string(),
                "jpg" | "jpeg" => "image/jpeg".to_string(),
                "webp" => "image/webp".to_string(),
                "gif" => "image/gif".to_string(),
                "svg" => "image/svg+xml".to_string(),
                "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
                    .to_string(),
                "xlsx" => {
                    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet".to_string()
                }
                _ => mime_from_filename(file_name.as_deref().unwrap_or_default()).to_string(),
            },
            None => mime_from_filename(file_name.as_deref().unwrap_or_default()).to_string(),
        };

        let asset_type = match object.get("type").and_then(Value::as_str) {
            Some(kind) if is_file => match kind {
                "image" => AssetType::Image,
                "audio" => AssetType::Audio,
                "video" => AssetType::Video,
                _ => AssetType::from_mime(&mime_type),
            },
            _ => AssetType::from_mime(&mime_type),
        };

        let inline_text = object
            .get("extracted_content")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty());

        let local_bytes = if inline_text.is_none() {
            file_name
                .as_deref()
                .and_then(|name| find_export_file(export_file, export_root, name))
                .and_then(|path| read_local_asset(&path))
        } else {
            None
        };

        if inline_text.is_none() && local_bytes.is_none() {
            let source_url = if is_file {
                object
                    .get("preview_url")
                    .or_else(|| object.get("thumbnail_url"))
                    .or_else(|| object.get("url"))
                    .and_then(Value::as_str)
                    .filter(|value| value.starts_with("http://") || value.starts_with("https://"))
                    .map(str::to_string)
            } else {
                None
            };
            if file_name.is_none() && source_url.is_none() {
                continue;
            }

            assets.push(IngestAssetRef {
                external_asset_id: if source_url.is_some() {
                    None
                } else {
                    file_name.clone()
                },
                asset_type,
                mime_type,
                original_filename: file_name,
                source_url,
                inline_text_content: None,
                sha256: None,
            });
            continue;
        }

        let asset_index = assets.len();
        let content_mime = inline_text
            .map(|_| {
                if mime_type == "application/octet-stream" {
                    "text/plain".to_string()
                } else {
                    mime_type.clone()
                }
            })
            .unwrap_or_else(|| mime_type.clone());
        let assets_mime = content_mime.clone();
        assets.push(IngestAssetRef {
            external_asset_id: file_name.clone(),
            asset_type,
            mime_type: content_mime.clone(),
            original_filename: file_name,
            source_url: None,
            inline_text_content: inline_text.map(str::to_string),
            sha256: None,
        });
        prepared.push(PreparedAsset {
            message_index,
            asset_index,
            content: match (inline_text, local_bytes) {
                (Some(text), _) => PreparedAssetContent::Bytes {
                    bytes: text.as_bytes().to_vec(),
                    mime_type: Some(assets_mime),
                },
                (None, Some(bytes)) => PreparedAssetContent::Bytes {
                    bytes,
                    mime_type: Some(assets_mime),
                },
                (None, None) => PreparedAssetContent::Failed(
                    "attachment bytes were not found in the export".to_string(),
                ),
            },
        });
    }
}

fn parse_time(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::String(text) => {
            let text = text.trim();
            if let Some(parsed) = parse_rfc3339_millis(text) {
                return Some(parsed);
            }
            if let Ok(number) = text.parse::<f64>() {
                return seconds_or_millis(number);
            }
            None
        }
        Value::Number(number) => number.as_f64().and_then(seconds_or_millis),
        _ => None,
    }
}

fn seconds_or_millis(number: f64) -> Option<i64> {
    if !number.is_finite() || number < 0.0 {
        return None;
    }
    if number > 100_000_000_000.0 {
        Some(number.round() as i64)
    } else {
        Some((number * 1000.0).round() as i64)
    }
}
