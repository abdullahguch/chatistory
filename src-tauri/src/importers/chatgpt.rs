//! ChatGPT export importer (`conversations.json`).
//!
//! The export stores conversations as a `mapping` dictionary keyed by node ID.
//! Each node points at its parent node, so the original tree (including
//! regenerated sibling answers) is preserved by mapping `node.parent` chains to
//! `external_parent_id` links.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::{Map, Value};

use crate::error::{ChatistoryError, Result};
use crate::ingest::{
    AssetType, IngestAssetRef, IngestConversationPayload, IngestMessage, MessageRole, Platform,
    SourceType,
};
use crate::util::truncate_title;
use crate::vault::Vault;

use super::{ingest_payload, locate_export_file, mime_from_filename, read_json_file, ImportReport};

const MAX_PARENT_DEPTH: usize = 512;

pub fn import(path: &Path, vault: &Vault) -> Result<ImportReport> {
    let (_, conversations_file) = locate(path)?;
    let mut report = ImportReport::new(Platform::Chatgpt, &conversations_file);

    let value = read_json_file(&conversations_file)?;
    let conversations = value.as_array().ok_or_else(|| {
        ChatistoryError::InvalidPayload(format!(
            "{} must contain a JSON array of conversations",
            conversations_file.display()
        ))
    })?;

    for (index, conversation) in conversations.iter().enumerate() {
        report.conversations_seen += 1;
        let outcome = build_payload(conversation);
        match outcome {
            Ok(Some(payload)) => {
                if let Err(error) = ingest_payload(vault, &payload, &[], &mut report) {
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

fn conversation_label(conversation: &Value, index: usize) -> String {
    conversation
        .get("id")
        .or_else(|| conversation.get("conversation_id"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("#{index}"))
}

/// Accept either the export directory or the `conversations.json` file itself.
pub(crate) fn locate(path: &Path) -> Result<(std::path::PathBuf, std::path::PathBuf)> {
    locate_export_file(path, "conversations.json")
}

struct ParsedNode {
    node_id: String,
    parent_node: Option<String>,
    message_id: String,
    role: MessageRole,
    content: String,
    thinking: Option<String>,
    model_slug: Option<String>,
    created_at: i64,
    assets: Vec<IngestAssetRef>,
}

fn build_payload(conversation: &Value) -> Result<Option<IngestConversationPayload>> {
    let Some(object) = conversation.as_object() else {
        return Err(ChatistoryError::InvalidPayload(
            "conversation entry must be a JSON object".to_string(),
        ));
    };

    let external_id = object
        .get("id")
        .or_else(|| object.get("conversation_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            ChatistoryError::InvalidPayload("conversation is missing its id".to_string())
        })?
        .to_string();

    let Some(mapping) = object.get("mapping").and_then(Value::as_object) else {
        return Ok(None);
    };

    let default_model = object
        .get("default_model_slug")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let created_at = millis_from_seconds(object.get("create_time"))
        .or_else(|| millis_from_seconds(object.get("created_at")))
        .unwrap_or(0);
    let updated_at = millis_from_seconds(object.get("update_time"))
        .or_else(|| millis_from_seconds(object.get("updated_at")))
        .unwrap_or(created_at);

    // First pass: collect the node graph and the messages we can represent.
    let mut node_parents: HashMap<String, Option<String>> = HashMap::new();
    let mut parsed_nodes: Vec<ParsedNode> = Vec::new();
    let mut used_ids = HashSet::new();

    for (node_key, node) in mapping {
        let node_id = node
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or(node_key)
            .to_string();
        let parent_node = node
            .get("parent")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty() && *value != node_id)
            .map(str::to_string);
        node_parents.insert(node_id.clone(), parent_node.clone());

        let Some(message) = node.get("message").filter(|value| value.is_object()) else {
            continue;
        };
        let Some(author) = message.get("author").and_then(Value::as_object) else {
            continue;
        };
        let role = match author.get("role").and_then(Value::as_str).unwrap_or("user") {
            "assistant" => MessageRole::Assistant,
            "system" => MessageRole::System,
            "tool" => MessageRole::Tool,
            _ => MessageRole::User,
        };

        let content_object = message.get("content").and_then(Value::as_object);
        let (content, mut assets) = match content_object {
            Some(content) => render_content(content),
            None => (String::new(), Vec::new()),
        };

        if let Some(metadata) = message.get("metadata").and_then(Value::as_object) {
            if let Some(attachments) = metadata.get("attachments").and_then(Value::as_array) {
                assets.extend(attachment_assets(attachments));
            }
        }

        if content.trim().is_empty() && assets.is_empty() {
            continue;
        }

        let preferred_id = message
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| node.get("id").and_then(Value::as_str))
            .unwrap_or(node_key)
            .trim()
            .to_string();
        let message_id = unique_message_id(&preferred_id, &node_id, &mut used_ids);

        let thinking = message
            .get("metadata")
            .and_then(extract_thinking)
            .filter(|text| !text.trim().is_empty());
        let model_slug = message
            .get("metadata")
            .and_then(|metadata| metadata.get("model_slug"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| default_model.clone());
        let message_time = millis_from_seconds(message.get("create_time")).unwrap_or(created_at);

        parsed_nodes.push(ParsedNode {
            node_id,
            parent_node,
            message_id,
            role,
            content,
            thinking,
            model_slug,
            created_at: message_time,
            assets,
        });
    }

    if parsed_nodes.is_empty() {
        return Ok(None);
    }

    let id_by_node: HashMap<&str, &str> = parsed_nodes
        .iter()
        .map(|node| (node.node_id.as_str(), node.message_id.as_str()))
        .collect();

    let mut messages = Vec::with_capacity(parsed_nodes.len());
    let mut latest_message_time = 0i64;

    for node in &parsed_nodes {
        let external_parent_id = resolve_parent(
            node.parent_node.as_deref(),
            &node.message_id,
            &node_parents,
            &id_by_node,
        );
        latest_message_time = latest_message_time.max(node.created_at);

        messages.push(IngestMessage {
            external_message_id: node.message_id.clone(),
            external_parent_id,
            role: node.role,
            content_markdown: node.content.clone(),
            thinking_markdown: node.thinking.clone(),
            model_slug: node.model_slug.clone(),
            created_at: node.created_at,
            assets: node.assets.clone(),
            raw_payload_json: None,
        });
    }

    let mut title = object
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
            .unwrap_or_else(|| "Untitled".to_string());
    }

    let mut metadata = Map::new();
    metadata.insert(
        "origin".to_string(),
        Value::String("chatgpt_export".to_string()),
    );
    if let Some(model) = &default_model {
        metadata.insert(
            "default_model_slug".to_string(),
            Value::String(model.clone()),
        );
    }

    Ok(Some(IngestConversationPayload {
        schema_version: 1,
        platform: Platform::Chatgpt,
        source_type: SourceType::BulkImport,
        external_id,
        title,
        model_slug: default_model,
        workspace_path: None,
        created_at,
        updated_at: updated_at.max(latest_message_time),
        metadata,
        messages,
        replace_messages: false,
    }))
}

fn unique_message_id(preferred: &str, node_id: &str, used: &mut HashSet<String>) -> String {
    let base = if preferred.is_empty() {
        node_id
    } else {
        preferred
    };
    if used.insert(base.to_string()) {
        return base.to_string();
    }
    let mut candidate = format!("{base}:{node_id}");
    let mut counter = 2usize;
    while !used.insert(candidate.clone()) {
        candidate = format!("{base}:{node_id}:{counter}");
        counter += 1;
    }
    candidate
}

fn resolve_parent(
    start_parent: Option<&str>,
    own_message_id: &str,
    node_parents: &HashMap<String, Option<String>>,
    id_by_node: &HashMap<&str, &str>,
) -> Option<String> {
    let mut cursor = start_parent.map(str::to_string);
    let mut depth = 0usize;

    while let Some(node_id) = cursor {
        if depth >= MAX_PARENT_DEPTH {
            return None;
        }
        depth += 1;

        if let Some(message_id) = id_by_node.get(node_id.as_str()) {
            if *message_id != own_message_id {
                return Some((*message_id).to_string());
            }
            return None;
        }

        cursor = node_parents.get(&node_id).cloned().flatten();
    }

    None
}

fn render_content(content: &Map<String, Value>) -> (String, Vec<IngestAssetRef>) {
    let content_type = content
        .get("content_type")
        .and_then(Value::as_str)
        .unwrap_or("text");
    let parts = content
        .get("parts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut text_parts = Vec::new();
    let mut assets = Vec::new();

    for part in &parts {
        match part {
            Value::String(text) => text_parts.push(text.clone()),
            Value::Object(object) => {
                let part_type = object
                    .get("content_type")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if part_type.contains("asset_pointer") {
                    if let Some(asset) = asset_from_part(object, part_type) {
                        assets.push(asset);
                    }
                } else if let Some(text) = object.get("text").and_then(Value::as_str) {
                    text_parts.push(text.to_string());
                }
            }
            _ => {}
        }
    }

    let joined = text_parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");

    let rendered = match content_type {
        "code" => {
            let language = content
                .get("language")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            format!("```{language}\n{joined}\n```")
        }
        "execution_output" => format!("```text\n{joined}\n```"),
        _ => joined,
    };

    if rendered.trim().is_empty() {
        if let Some(text) = content.get("text").and_then(Value::as_str) {
            return (text.to_string(), assets);
        }
    }

    (rendered, assets)
}

fn asset_from_part(object: &Map<String, Value>, part_type: &str) -> Option<IngestAssetRef> {
    let pointer = object
        .get("asset_pointer")
        .or_else(|| object.get("url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());

    let asset_type = if part_type.contains("image") {
        AssetType::Image
    } else if part_type.contains("audio") {
        AssetType::Audio
    } else if part_type.contains("video") {
        AssetType::Video
    } else {
        AssetType::Document
    };

    let default_mime = match asset_type {
        AssetType::Image => "image/png",
        AssetType::Audio => "audio/mpeg",
        AssetType::Video => "video/mp4",
        AssetType::Document => "application/octet-stream",
        AssetType::CodeArtifact => "text/plain",
    };
    let mime_type = object
        .get("mime_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(default_mime)
        .to_string();
    let original_filename = object
        .get("metadata")
        .and_then(|metadata| metadata.get("name").or_else(|| metadata.get("filename")))
        .and_then(Value::as_str)
        .map(str::to_string);

    if pointer.is_none() && original_filename.is_none() {
        return None;
    }

    let (source_url, external_asset_id) = match pointer {
        Some(pointer) if pointer.starts_with("http://") || pointer.starts_with("https://") => {
            (Some(pointer.to_string()), None)
        }
        Some(pointer) => (None, Some(pointer.to_string())),
        None => (None, None),
    };

    Some(IngestAssetRef {
        external_asset_id,
        asset_type,
        mime_type,
        original_filename,
        source_url,
        inline_text_content: None,
        sha256: None,
    })
}

fn attachment_assets(attachments: &[Value]) -> Vec<IngestAssetRef> {
    let mut assets = Vec::new();

    for attachment in attachments {
        let Some(object) = attachment.as_object() else {
            continue;
        };
        let name = object
            .get("name")
            .or_else(|| object.get("filename"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let id = object
            .get("id")
            .or_else(|| object.get("file_id"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let mime_type = object
            .get("mime_type")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| mime_from_filename(name.as_deref().unwrap_or_default()).to_string());
        let url = object
            .get("url")
            .or_else(|| object.get("source_url"))
            .or_else(|| object.get("source"))
            .and_then(Value::as_str)
            .filter(|value| value.starts_with("http://") || value.starts_with("https://"))
            .map(str::to_string);

        if id.is_none() && name.is_none() && url.is_none() {
            continue;
        }

        let asset_type = AssetType::from_mime(&mime_type);
        assets.push(IngestAssetRef {
            external_asset_id: if url.is_some() { None } else { id },
            asset_type,
            mime_type,
            original_filename: name,
            source_url: url,
            inline_text_content: None,
            sha256: None,
        });
    }

    assets
}

fn extract_thinking(metadata: &Value) -> Option<String> {
    if let Some(thoughts) = metadata.get("thoughts").and_then(Value::as_array) {
        let joined = thoughts
            .iter()
            .filter_map(|thought| {
                thought.as_str().map(str::to_string).or_else(|| {
                    thought
                        .get("content")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
            })
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        if !joined.is_empty() {
            return Some(joined);
        }
    }
    metadata
        .get("reasoning")
        .or_else(|| metadata.get("reasoning_content"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn millis_from_seconds(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    if let Some(number) = value.as_f64() {
        if number < 0.0 {
            return None;
        }
        // Heuristic: values above 1e11 are already epoch milliseconds.
        if number > 100_000_000_000.0 {
            return Some(number.round() as i64);
        }
        return Some((number * 1000.0).round() as i64);
    }
    if let Some(text) = value.as_str() {
        if let Some(parsed) = crate::util::parse_rfc3339_millis(text) {
            return Some(parsed);
        }
        if let Ok(number) = text.trim().parse::<f64>() {
            return millis_from_seconds(Some(&Value::from(number)));
        }
    }
    None
}
