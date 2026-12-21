//! ChatGPT export importer (`conversations.json`).
//!
//! The export stores conversations as a `mapping` dictionary keyed by node ID.
//! Each node points at its parent node, so the original tree (including
//! regenerated sibling answers) is preserved by mapping `node.parent` chains to
//! `external_parent_id` links.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use walkdir::WalkDir;

use crate::error::{ChatistoryError, Result};
use crate::ingest::{
    AssetType, IngestAssetRef, IngestConversationPayload, IngestMessage, MessageRole, Platform,
    PreparedAsset, PreparedAssetContent, SourceType,
};
use crate::util::truncate_title;
use crate::vault::Vault;

use super::{
    find_export_file, ingest_payload, mime_from_filename, read_json_file, read_local_asset,
    ImportReport,
};

const MAX_PARENT_DEPTH: usize = 512;

pub fn import(path: &Path, vault: &Vault) -> Result<ImportReport> {
    let _temp_dir: Option<tempfile::TempDir>;
    let search_root: PathBuf;

    if path.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
    {
        let dir = extract_zip_to_temp(path)?;
        search_root = dir.path().to_path_buf();
        _temp_dir = Some(dir);
    } else {
        search_root = path.to_path_buf();
        _temp_dir = None;
    }

    let (export_root, conversation_files) = locate_all(&search_root)?;
    let first_file = conversation_files[0].clone();
    let mut report = ImportReport::new(Platform::Chatgpt, path);

    // Index all non-JSON media files inside the export directory by basename/prefix
    // so `file-service://file-XYZ` and `sediment://file_XYZ` resolve rapidly.
    let media_index = index_export_media(&export_root);

    for conversations_file in conversation_files {
        let value = read_json_file(&conversations_file)?;
        let conversations = value.as_array().ok_or_else(|| {
            ChatistoryError::InvalidPayload(format!(
                "{} must contain a JSON array of conversations",
                conversations_file.display()
            ))
        })?;

        for (index, conversation) in conversations.iter().enumerate() {
            report.conversations_seen += 1;
            let outcome = build_payload(
                conversation,
                &export_root,
                &conversations_file,
                &media_index,
            );
            match outcome {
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
    }

    let _ = first_file;
    Ok(report)
}

fn extract_zip_to_temp(zip_path: &Path) -> Result<tempfile::TempDir> {
    let file = fs::File::open(zip_path).map_err(|error| ChatistoryError::io(zip_path, error))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|error| {
        ChatistoryError::InvalidPayload(format!("invalid zip archive: {error}"))
    })?;
    let dir = tempfile::Builder::new()
        .prefix("chatistory-chatgpt-")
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

fn index_export_media(root: &Path) -> Vec<PathBuf> {
    if !root.is_dir() {
        return Vec::new();
    }
    WalkDir::new(root)
        .max_depth(5)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.path().to_path_buf())
        .filter(|path| {
            !path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        })
        .collect()
}

fn locate_all(path: &Path) -> Result<(PathBuf, Vec<PathBuf>)> {
    if !path.exists() {
        return Err(ChatistoryError::NotFound(path.display().to_string()));
    }
    if path.is_file() {
        let root = path.parent().unwrap_or(path).to_path_buf();
        return Ok((root, vec![path.to_path_buf()]));
    }
    let mut files: Vec<PathBuf> = WalkDir::new(path)
        .max_depth(4)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            name == "conversations.json"
                || (name.starts_with("conversations-") && name.ends_with(".json"))
        })
        .map(|entry| entry.path().to_path_buf())
        .collect();
    files.sort();
    if files.is_empty() {
        return Err(ChatistoryError::NotFound(format!(
            "conversations.json inside {}",
            path.display()
        )));
    }
    let root = files[0].parent().unwrap_or(path).to_path_buf();
    Ok((root, files))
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
#[allow(dead_code)]
pub(crate) fn locate(path: &Path) -> Result<(PathBuf, PathBuf)> {
    let (root, files) = locate_all(path)?;
    Ok((root, files.into_iter().next().unwrap()))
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

fn resolve_export_media_bytes(
    asset: &IngestAssetRef,
    export_root: &Path,
    export_file: &Path,
    media_index: &[PathBuf],
) -> Option<Vec<u8>> {
    if let Some(name) = asset.original_filename.as_deref() {
        if let Some(path) = find_export_file(export_file, export_root, name) {
            if let Some(bytes) = read_local_asset(&path) {
                return Some(bytes);
            }
        }
    }
    if let Some(ext_id) = asset.external_asset_id.as_deref() {
        let stripped = ext_id
            .strip_prefix("file-service://")
            .or_else(|| ext_id.strip_prefix("sediment://"))
            .unwrap_or(ext_id)
            .split(['?', '#', '/'])
            .next()
            .unwrap_or(ext_id)
            .trim();
        if !stripped.is_empty() {
            if let Some(candidate) = media_index.iter().find(|path| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(stripped) || n.contains(stripped))
            }) {
                return read_local_asset(candidate);
            }
        }
    }
    None
}

/// Build a canonical payload from a native ChatGPT Desktop conversation file.
///
/// Desktop files (v1 plaintext and decrypted v2/v3 payloads) hold one
/// conversation object in the same shape as an entry in a `conversations.json`
/// export. The importer parser is reused, then re-tagged as a desktop watcher
/// source.
pub(crate) fn build_native_payload(
    conversation: &Value,
    path: &Path,
) -> Result<Option<(IngestConversationPayload, Vec<PreparedAsset>)>> {
    if !conversation.is_object() {
        return Err(ChatistoryError::InvalidPayload(
            "conversation entry must be a JSON object".to_string(),
        ));
    }
    let mut value = conversation.clone();
    let object = value.as_object_mut().expect("object checked above");
    let has_id = ["id", "conversation_id"].iter().any(|key| {
        object
            .get(*key)
            .and_then(Value::as_str)
            .is_some_and(|id| !id.trim().is_empty())
    });
    if !has_id {
        let stem = path
            .file_stem()
            .and_then(|value| value.to_str())
            .filter(|value| !value.is_empty())
            .unwrap_or("conversation");
        let parent_name = path
            .parent()
            .and_then(|parent| parent.file_name())
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let id = parent_name
            .strip_prefix("conversations-")
            .filter(|suffix| !suffix.is_empty())
            .map(|profile| format!("chatgpt-desktop:{profile}:{stem}"))
            .unwrap_or_else(|| format!("chatgpt-desktop:{stem}"));
        object.insert("id".to_string(), Value::String(id));
    }

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let Some((mut payload, prepared)) = build_payload(&value, parent, path, &[])? else {
        return Ok(None);
    };
    payload.source_type = SourceType::DesktopWatcher;
    payload.metadata.insert(
        "origin".to_string(),
        Value::String("chatgpt_desktop".to_string()),
    );
    Ok(Some((payload, prepared)))
}

fn build_payload(
    conversation: &Value,
    export_root: &Path,
    export_file: &Path,
    media_index: &[PathBuf],
) -> Result<Option<(IngestConversationPayload, Vec<PreparedAsset>)>> {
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

    let Some(mapping) = object.get("mapping").and_then(Value::as_object) else {
        return build_flat_payload(object, external_id, default_model, created_at, updated_at);
    };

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
        let (content, content_thinking, mut assets) = match content_object {
            Some(content) => render_content(content),
            None => (String::new(), None, Vec::new()),
        };

        if let Some(metadata) = message.get("metadata").and_then(Value::as_object) {
            if let Some(attachments) = metadata.get("attachments").and_then(Value::as_array) {
                assets.extend(attachment_assets(attachments));
            }
        }

        let meta_thinking = message
            .get("metadata")
            .and_then(extract_thinking)
            .filter(|text| !text.trim().is_empty());
        let thinking = match (content_thinking, meta_thinking) {
            (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };

        if content.trim().is_empty() && thinking.is_none() && assets.is_empty() {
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

    // Sort chronologically so fallback title selection always picks the first
    // user message instead of an arbitrary UUID key order.
    parsed_nodes.sort_by(|left, right| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left.message_id.cmp(&right.message_id))
    });

    let id_by_node: HashMap<&str, &str> = parsed_nodes
        .iter()
        .map(|node| (node.node_id.as_str(), node.message_id.as_str()))
        .collect();

    let mut messages = Vec::with_capacity(parsed_nodes.len());
    let mut prepared = Vec::new();
    let mut latest_message_time = 0i64;

    for node in &parsed_nodes {
        let external_parent_id = resolve_parent(
            node.parent_node.as_deref(),
            &node.message_id,
            &node_parents,
            &id_by_node,
        );
        latest_message_time = latest_message_time.max(node.created_at);

        let message_index = messages.len();
        for (asset_index, asset) in node.assets.iter().enumerate() {
            if let Some(bytes) =
                resolve_export_media_bytes(asset, export_root, export_file, media_index)
            {
                prepared.push(PreparedAsset {
                    message_index,
                    asset_index,
                    content: PreparedAssetContent::Bytes {
                        bytes,
                        mime_type: Some(asset.mime_type.clone()),
                    },
                });
            }
        }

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

    Ok(Some((
        IngestConversationPayload {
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
        },
        prepared,
    )))
}

/// Flat `messages[]` conversations (used by some native desktop exports and
/// lightweight backups): sequential parent links preserve reading order.
fn build_flat_payload(
    object: &Map<String, Value>,
    external_id: String,
    default_model: Option<String>,
    created_at: i64,
    updated_at: i64,
) -> Result<Option<(IngestConversationPayload, Vec<PreparedAsset>)>> {
    let Some(items) = object.get("messages").and_then(Value::as_array) else {
        return Ok(None);
    };

    let mut messages: Vec<IngestMessage> = Vec::new();
    let mut used_ids = HashSet::new();
    let mut latest_message_time = 0i64;
    let mut previous_id: Option<String> = None;

    for (index, item) in items.iter().enumerate() {
        let Some(message) = item.as_object() else {
            continue;
        };
        let role_name = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("assistant");
        if role_name == "system" {
            continue;
        }
        let role = match role_name {
            "assistant" => MessageRole::Assistant,
            "tool" | "function" => MessageRole::Tool,
            "user" => MessageRole::User,
            _ => MessageRole::User,
        };

        let (content, mut thinking, mut assets) =
            render_flat_content(message.get("content"), role_name);
        if let Some(metadata) = message.get("metadata").and_then(Value::as_object) {
            if let Some(attachments) = metadata.get("attachments").and_then(Value::as_array) {
                assets.extend(attachment_assets(attachments));
            }
            if let Some(metadata_value) = message.get("metadata") {
                if let Some(meta_thinking) =
                    extract_thinking(metadata_value).filter(|text| !text.trim().is_empty())
                {
                    thinking = Some(match thinking {
                        Some(existing) => format!("{existing}\n\n{meta_thinking}"),
                        None => meta_thinking,
                    });
                }
            }
        }
        if content.trim().is_empty() && thinking.is_none() && assets.is_empty() {
            continue;
        }

        let message_id = match message
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(preferred) => unique_message_id(preferred, "", &mut used_ids),
            None => {
                let generated = format!("flat-{}", index + 1);
                unique_message_id("", &generated, &mut used_ids)
            }
        };

        let message_time = millis_from_seconds(
            message
                .get("create_time")
                .or_else(|| message.get("timestamp")),
        )
        .unwrap_or(created_at);
        latest_message_time = latest_message_time.max(message_time);

        let model_slug = message
            .get("metadata")
            .and_then(|metadata| metadata.get("model_slug"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| {
                message
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
            })
            .or_else(|| default_model.clone());

        messages.push(IngestMessage {
            external_message_id: message_id.clone(),
            external_parent_id: previous_id.replace(message_id),
            role,
            content_markdown: content,
            thinking_markdown: thinking,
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

    Ok(Some((
        IngestConversationPayload {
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
        },
        Vec::new(),
    )))
}

fn render_flat_content(
    value: Option<&Value>,
    role: &str,
) -> (String, Option<String>, Vec<IngestAssetRef>) {
    match value {
        None | Some(Value::Null) => (String::new(), None, Vec::new()),
        Some(Value::String(text)) => (text.clone(), None, Vec::new()),
        Some(Value::Object(content))
            if content.contains_key("parts") || content.contains_key("content_type") =>
        {
            render_content(content)
        }
        Some(Value::Array(parts)) => {
            let mut texts = Vec::new();
            let mut thinking = Vec::new();
            let mut assets = Vec::new();
            for part in parts {
                match part {
                    Value::String(text) => {
                        if !text.trim().is_empty() {
                            texts.push(text.clone());
                        }
                    }
                    Value::Object(object) => {
                        let kind = object
                            .get("content_type")
                            .or_else(|| object.get("type"))
                            .and_then(Value::as_str)
                            .unwrap_or("text");
                        match kind {
                            "text" | "input_text" | "output_text" | "audio_transcription" => {
                                if let Some(text) = object.get("text").and_then(Value::as_str) {
                                    if !text.trim().is_empty() {
                                        texts.push(text.to_string());
                                    }
                                }
                            }
                            "refusal" if role == "assistant" => {
                                if let Some(text) = object.get("refusal").and_then(Value::as_str) {
                                    if !text.trim().is_empty() {
                                        texts.push(text.to_string());
                                    }
                                }
                            }
                            "thinking" | "reasoning" => {
                                if let Some(text) = object
                                    .get("thinking")
                                    .or_else(|| object.get("text"))
                                    .and_then(Value::as_str)
                                {
                                    if !text.trim().is_empty() {
                                        thinking.push(text.to_string());
                                    }
                                }
                            }
                            _ if kind.contains("asset_pointer") => {
                                if let Some(asset) = asset_from_part(object, kind) {
                                    assets.push(asset);
                                }
                            }
                            _ => {
                                if let Some(text) = object.get("text").and_then(Value::as_str) {
                                    if !text.trim().is_empty() {
                                        texts.push(text.to_string());
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            let joined = texts.join("\n\n");
            (
                joined,
                (!thinking.is_empty()).then(|| thinking.join("\n\n")),
                assets,
            )
        }
        Some(Value::Object(object)) => {
            if let Some(text) = object.get("text").and_then(Value::as_str) {
                (text.to_string(), None, Vec::new())
            } else {
                (String::new(), None, Vec::new())
            }
        }
        _ => (String::new(), None, Vec::new()),
    }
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

fn render_content(content: &Map<String, Value>) -> (String, Option<String>, Vec<IngestAssetRef>) {
    let content_type = content
        .get("content_type")
        .and_then(Value::as_str)
        .unwrap_or("text");

    if content_type == "thoughts" {
        let mut traces = Vec::new();
        if let Some(thoughts) = content.get("thoughts").and_then(Value::as_array) {
            for item in thoughts {
                if let Some(text) = item.as_str() {
                    if !text.trim().is_empty() {
                        traces.push(text.trim().to_string());
                    }
                } else if let Some(obj) = item.as_object() {
                    let summary = obj
                        .get("summary")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    let body = obj
                        .get("content")
                        .or_else(|| obj.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    if !summary.is_empty() && !body.is_empty() {
                        traces.push(format!("**{summary}**\n\n{body}"));
                    } else if !body.is_empty() {
                        traces.push(body.to_string());
                    } else if !summary.is_empty() {
                        traces.push(summary.to_string());
                    }
                }
            }
        }
        let joined = traces.join("\n\n");
        return (
            String::new(),
            (!joined.is_empty()).then_some(joined),
            Vec::new(),
        );
    }

    if content_type == "reasoning_recap" {
        let text = content
            .get("content")
            .or_else(|| content.get("text"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        return (String::new(), text, Vec::new());
    }

    if content_type == "tether_browsing_display" {
        let result = content
            .get("result")
            .or_else(|| content.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        return (result, None, Vec::new());
    }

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
                if part_type == "real_time_user_audio_video_asset_pointer" {
                    if let Some(audio) =
                        object.get("audio_asset_pointer").and_then(Value::as_object)
                    {
                        if let Some(asset) = asset_from_part(audio, "audio_asset_pointer") {
                            assets.push(asset);
                        }
                    }
                    if let Some(frames) = object
                        .get("frames_asset_pointers")
                        .and_then(Value::as_array)
                    {
                        for frame in frames {
                            if let Some(obj) = frame.as_object() {
                                if let Some(asset) = asset_from_part(obj, "image_asset_pointer") {
                                    assets.push(asset);
                                }
                            }
                        }
                    }
                    if let Some(video) = object
                        .get("video_container_asset_pointer")
                        .and_then(Value::as_object)
                    {
                        if let Some(asset) = asset_from_part(video, "video_asset_pointer") {
                            assets.push(asset);
                        }
                    }
                } else if part_type.contains("asset_pointer") {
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
            return (text.to_string(), None, assets);
        }
    }

    (rendered, None, assets)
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
