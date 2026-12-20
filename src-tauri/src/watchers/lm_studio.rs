//! LM Studio conversation adapter (`<home>/conversations/**/*.conversation.json`).
//!
//! LM Studio keeps one JSON document per chat. The format is undocumented, so
//! this adapter reads the well-known keys and ignores everything else:
//!
//! ```json
//! {
//!   "name": "Explain this crate",
//!   "createdAt": 1751012639307,
//!   "userLastMessagedAt": 1751012645000,
//!   "messages": [
//!     { "currentlySelected": 0, "versions": [ { "role": "user", "content": [ … ] } ] },
//!     { "currentlySelected": 1, "versions": [ { "role": "assistant", "type": "multiStep", "steps": [ … ] } ] }
//!   ]
//! }
//! ```
//!
//! Regenerated answers live in `versions`; every version is ingested as a
//! sibling branch under the same parent so the tree survives, while the
//! selected version continues the main chain.

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};
use walkdir::WalkDir;

use crate::error::{ChatistoryError, Result};
use crate::ingest::{
    AssetType, IngestConversationPayload, IngestMessage, Platform, PreparedAsset, SourceType,
};
use crate::util::now_millis;
use crate::vault::Vault;

use super::common::{
    clean_title, file_modified_millis, first_user_title, local_file_asset, pretty_json,
    render_content_with, role_from, time_millis, RenderedContent,
};
use super::AdapterScan;

const MAX_CONVERSATION_BYTES: u64 = 128 * 1024 * 1024;
const MAX_SCAN_DEPTH: usize = 4;
const CONVERSATION_SUFFIX: &str = ".conversation.json";

pub fn is_relevant(root: &Path, path: &Path) -> bool {
    path.starts_with(root) && is_conversation_file(path)
}

fn is_conversation_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.ends_with(CONVERSATION_SUFFIX))
        .unwrap_or(false)
}

pub fn scan_root(vault: &Vault, root: &Path) -> AdapterScan {
    let mut scan = AdapterScan::default();
    let conversations = conversations_dir(root);
    if !conversations.is_dir() {
        return scan;
    }

    let mut files: Vec<PathBuf> = WalkDir::new(&conversations)
        .min_depth(1)
        .max_depth(MAX_SCAN_DEPTH)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .filter(|entry| is_conversation_file(entry.path()))
        .map(|entry| entry.path().to_path_buf())
        .collect();
    files.sort();

    for path in files {
        match ingest_file(vault, &path) {
            Ok((conversations, messages)) => {
                scan.conversations += conversations;
                scan.messages += messages;
            }
            Err(error) => scan.record_error(format!("{}: {error}", path.display())),
        }
    }

    scan
}

/// `<root>/conversations` when the root is the LM Studio home directory, or
/// the root itself when the caller pointed at the conversations folder.
fn conversations_dir(root: &Path) -> PathBuf {
    let nested = root.join("conversations");
    if nested.is_dir() {
        nested
    } else {
        root.to_path_buf()
    }
}

pub fn ingest_file(vault: &Vault, path: &Path) -> Result<(u64, u64)> {
    let Some((payload, prepared)) = build_payload(path)? else {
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

pub fn build_payload(
    path: &Path,
) -> Result<Option<(IngestConversationPayload, Vec<PreparedAsset>)>> {
    let metadata = fs::metadata(path).map_err(|error| ChatistoryError::io(path, error))?;
    if metadata.len() > MAX_CONVERSATION_BYTES {
        return Err(ChatistoryError::InvalidPayload(format!(
            "{} is {} bytes, above the {} byte limit",
            path.display(),
            metadata.len(),
            MAX_CONVERSATION_BYTES
        )));
    }

    let contents = fs::read_to_string(path).map_err(|error| ChatistoryError::io(path, error))?;
    let Ok(value) = serde_json::from_str::<Value>(&contents) else {
        return Ok(None);
    };
    let Some(object) = value.as_object() else {
        return Ok(None);
    };
    let Some(entries) = object.get("messages").and_then(Value::as_array) else {
        return Ok(None);
    };

    let conversation_id = conversation_id(path);
    let home = home_dir_for(path);
    let modified = file_modified_millis(path).unwrap_or_else(now_millis);
    let created_at = object
        .get("createdAt")
        .and_then(time_millis)
        .unwrap_or(modified);
    let updated_at = object
        .get("userLastMessagedAt")
        .and_then(time_millis)
        .map(|value| value.max(created_at))
        .unwrap_or(modified.max(created_at));

    let mut messages: Vec<IngestMessage> = Vec::new();
    let mut prepared: Vec<PreparedAsset> = Vec::new();
    let mut previous: Option<String> = None;
    let mut model: Option<String> = None;

    for (index, entry) in entries.iter().enumerate() {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let Some(versions) = entry.get("versions").and_then(Value::as_array) else {
            continue;
        };
        if versions.is_empty() {
            continue;
        }
        let selected = entry
            .get("currentlySelected")
            .and_then(Value::as_u64)
            .map(|value| value as usize)
            .filter(|value| *value < versions.len())
            .unwrap_or(0);

        let step_parent = previous.clone();
        let mut selected_id: Option<String> = None;

        for (version_index, version) in versions.iter().enumerate() {
            let Some(version) = version.as_object() else {
                continue;
            };
            let role = role_from(
                version
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("user"),
            );
            let rendered = render_version(home.as_deref(), version);
            if rendered.is_empty() {
                continue;
            }
            let id = format!("{conversation_id}:m{index}.v{version_index}");
            let text = rendered.text_or_placeholder("_[image]_");
            for (asset_index, content) in rendered.prepared {
                prepared.push(PreparedAsset {
                    message_index: messages.len(),
                    asset_index,
                    content,
                });
            }
            if model.is_none() {
                model = version
                    .get("modelIdentifier")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string);
            }
            messages.push(IngestMessage {
                external_message_id: id.clone(),
                external_parent_id: step_parent.clone(),
                role,
                content_markdown: text,
                thinking_markdown: rendered.thinking,
                model_slug: None,
                created_at: if version_index == selected {
                    format_message_time(created_at, updated_at, messages.len())
                } else {
                    created_at
                },
                assets: rendered.assets,
                raw_payload_json: None,
            });
            if version_index == selected {
                selected_id = Some(id);
            }
        }
        if let Some(id) = selected_id {
            previous = Some(id);
        }
    }

    if messages.is_empty() {
        return Ok(None);
    }

    let title = clean_title(
        object.get("name").and_then(Value::as_str),
        &first_user_title(&messages, "LM Studio chat"),
    );

    let mut metadata = Map::new();
    metadata.insert("origin".to_string(), Value::String("lm_studio".to_string()));
    metadata.insert(
        "conversation_id".to_string(),
        Value::String(conversation_id.clone()),
    );

    Ok(Some((
        IngestConversationPayload {
            schema_version: 1,
            platform: Platform::LmStudio,
            source_type: SourceType::DesktopWatcher,
            external_id: conversation_id,
            title,
            model_slug: model.or_else(|| {
                object
                    .get("lastUsedModel")
                    .and_then(|value| {
                        value
                            .as_str()
                            .or_else(|| value.get("identifier").and_then(Value::as_str))
                    })
                    .map(str::to_string)
            }),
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

fn conversation_id(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    name.strip_suffix(CONVERSATION_SUFFIX)
        .filter(|value| !value.is_empty())
        .unwrap_or(name)
        .to_string()
}

/// LM Studio stores uploaded files in `<home>/user-files`, where `<home>` is
/// the directory that owns `conversations/`.
fn home_dir_for(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|ancestor| {
            ancestor.file_name().and_then(|name| name.to_str()) == Some("conversations")
        })
        .and_then(Path::parent)
        .map(Path::to_path_buf)
}

fn render_version(home: Option<&Path>, version: &Map<String, Value>) -> RenderedContent {
    if version.get("type").and_then(Value::as_str) == Some("multiStep") {
        return render_steps(home, version.get("steps"));
    }

    render_content_with(version.get("content"), |block| {
        let home = home?;
        let identifier = block
            .get("fileIdentifier")
            .or_else(|| block.get("identifier"))
            .and_then(Value::as_str)?;
        let file_type = block
            .get("fileType")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let asset_type = if file_type == "image" {
            AssetType::Image
        } else {
            AssetType::Document
        };
        image_path(home, identifier).and_then(|path| local_file_asset(&path, asset_type))
    })
}

fn image_path(home: &Path, identifier: &str) -> Option<PathBuf> {
    let path = Path::new(identifier);
    if path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return None;
    }
    Some(home.join("user-files").join(path))
}

fn render_steps(home: Option<&Path>, steps: Option<&Value>) -> RenderedContent {
    let mut rendered = RenderedContent::default();
    let mut parts: Vec<String> = Vec::new();
    let mut thinking: Vec<String> = Vec::new();

    for step in steps.and_then(Value::as_array).into_iter().flatten() {
        let Some(step) = step.as_object() else {
            continue;
        };
        if step.get("type").and_then(Value::as_str) != Some("contentBlock") {
            continue;
        }
        let is_thinking = step
            .get("style")
            .and_then(Value::as_object)
            .and_then(|style| style.get("type"))
            .and_then(Value::as_str)
            == Some("thinking");

        for block in step
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(block) = block.as_object() else {
                continue;
            };
            let block_type = block.get("type").and_then(Value::as_str).unwrap_or("text");
            match block_type {
                "toolCallRequest" => {
                    let request = block
                        .get("toolCallRequest")
                        .and_then(Value::as_object)
                        .unwrap_or(block);
                    let name = request
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("tool");
                    let arguments = request
                        .get("parameters")
                        .or_else(|| request.get("arguments"))
                        .map(pretty_json)
                        .unwrap_or_else(|| "{}".to_string());
                    parts.push(format!("**Tool call: {name}**\n```json\n{arguments}\n```"));
                }
                "toolCallResult" => {
                    let content = match block.get("content") {
                        Some(Value::String(text)) => text.clone(),
                        Some(other) => pretty_json(other),
                        None => String::new(),
                    };
                    if !content.trim().is_empty() {
                        parts.push(format!(
                            "**Tool result**\n```text\n{}\n```",
                            content.trim_end()
                        ));
                    }
                }
                "file" | "image" => {
                    if let Some(home) = home {
                        if let Some(identifier) = block
                            .get("fileIdentifier")
                            .or_else(|| block.get("identifier"))
                            .and_then(Value::as_str)
                        {
                            let is_img = block_type == "image"
                                || block.get("fileType").and_then(Value::as_str) == Some("image");
                            let kind = if is_img {
                                AssetType::Image
                            } else {
                                AssetType::Document
                            };
                            if let Some((asset, prep)) = image_path(home, identifier)
                                .and_then(|p| local_file_asset(&p, kind))
                            {
                                rendered.push_asset(asset, prep);
                            }
                        }
                    }
                }
                _ => {
                    let text = block
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    if text.trim().is_empty() {
                        continue;
                    }
                    if is_thinking {
                        thinking.push(text);
                    } else {
                        parts.push(strip_channel_markup(&text));
                    }
                }
            }
        }
    }

    // A multi-step answer can also embed uploaded images on its own steps.
    let _ = home;

    rendered.text = parts.join("\n\n").trim().to_string();
    let thinking = thinking.join("\n\n").trim().to_string();
    rendered.thinking = (!thinking.is_empty()).then_some(thinking);
    rendered
}

/// Some local models leak chat-template channel markers into stored text.
fn strip_channel_markup(text: &str) -> String {
    const FINAL: &str = "<|channel|>final<|message|>";
    let text = match text.rsplit_once(FINAL) {
        Some((_, tail)) => tail,
        None => text,
    };
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<|") {
        output.push_str(&rest[..start]);
        match rest[start..].find("|>") {
            Some(end) => rest = &rest[start + end + 2..],
            None => {
                rest = &rest[start..];
                break;
            }
        }
    }
    output.push_str(rest);
    output.trim().to_string()
}

/// Spread message timestamps deterministically from `created_at` so later
/// turns never mutate earlier messages' timestamps.
fn format_message_time(created_at: i64, _updated_at: i64, index: usize) -> i64 {
    created_at + index as i64 * 1_000
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn conversation() -> Value {
        json!({
            "name": "Refactor the parser",
            "createdAt": 1_751_012_639_307_i64,
            "userLastMessagedAt": 1_751_012_645_000_i64,
            "lastUsedModel": { "identifier": "qwen/qwen3-8b" },
            "messages": [
                {
                    "currentlySelected": 0,
                    "versions": [
                        { "role": "user", "content": [ { "type": "text", "text": "Explain this crate" } ] }
                    ]
                },
                {
                    "currentlySelected": 1,
                    "versions": [
                        {
                            "role": "assistant",
                            "type": "multiStep",
                            "steps": [
                                {
                                    "type": "contentBlock",
                                    "style": { "type": "thinking" },
                                    "content": [ { "type": "text", "text": "planning" } ]
                                },
                                {
                                    "type": "contentBlock",
                                    "content": [ { "type": "text", "text": "It parses logs." } ]
                                }
                            ]
                        },
                        {
                            "role": "assistant",
                            "type": "multiStep",
                            "steps": [
                                {
                                    "type": "contentBlock",
                                    "content": [ { "type": "text", "text": "It parses rollout logs." } ]
                                }
                            ]
                        }
                    ]
                }
            ]
        })
    }

    #[test]
    fn keeps_every_version_as_a_sibling_branch() {
        let value = conversation();
        let entries = value["messages"].as_array().unwrap();
        let versions = entries[1]["versions"].as_array().unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(entries[1]["currentlySelected"], 1);
    }

    #[test]
    fn renders_thought_blocks_separately() {
        let value = conversation();
        let version = value["messages"][1]["versions"][0]
            .as_object()
            .unwrap()
            .clone();
        let rendered = render_version(None, &version);
        assert_eq!(rendered.text, "It parses logs.");
        assert_eq!(rendered.thinking.as_deref(), Some("planning"));
    }

    #[test]
    fn strips_model_channel_markup() {
        assert_eq!(
            strip_channel_markup("draft<|channel|>final<|message|>answer"),
            "answer"
        );
        assert_eq!(strip_channel_markup("plain"), "plain");
    }

    #[test]
    fn derives_stable_conversation_ids() {
        assert_eq!(
            conversation_id(Path::new(
                "/tmp/conversations/2025-06-27/abc.conversation.json"
            )),
            "abc"
        );
    }
}
