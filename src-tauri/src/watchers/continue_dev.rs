//! Continue.dev session adapter (`~/.continue/sessions/*.json`).
//!
//! Continue stores one JSON document per chat session:
//!
//! ```json
//! {
//!   "sessionId": "…",
//!   "title": "…",
//!   "workspaceDirectory": "/repo",
//!   "history": [
//!     { "message": { "role": "user", "content": [{ "type": "text", "text": "hi" }] } },
//!     { "message": { "role": "assistant", "content": "hello" } }
//!   ]
//! }
//! ```
//!
//! Sessions have no per-message timestamps, so messages are ordered by their
//! position in `history` and the file modification time anchors the conversation.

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
use crate::util::{decode_base64, now_millis, truncate_title};
use crate::vault::Vault;

use super::AdapterScan;

const MAX_SESSION_BYTES: u64 = 128 * 1024 * 1024;
const MAX_INLINE_ASSET_BYTES: usize = 32 * 1024 * 1024;
const MAX_SCAN_DEPTH: usize = 3;

/// Placeholder titles Continue writes before the first exchange.
const GENERIC_TITLES: [&str; 4] = ["new session", "untitled", "new chat", "session"];

pub fn is_relevant(root: &Path, path: &Path) -> bool {
    path.starts_with(root)
        && path.extension().and_then(|extension| extension.to_str()) == Some("json")
}

pub fn scan_root(vault: &Vault, root: &Path) -> AdapterScan {
    let mut scan = AdapterScan::default();
    if !root.is_dir() {
        return scan;
    }

    let mut files: Vec<PathBuf> = WalkDir::new(root)
        .min_depth(1)
        .max_depth(MAX_SCAN_DEPTH)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .filter(|entry| entry.path().extension().and_then(|value| value.to_str()) == Some("json"))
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

pub fn ingest_file(vault: &Vault, path: &Path) -> Result<(u64, u64)> {
    let Some((payload, prepared)) = build_payload(path)? else {
        return Ok((0, 0));
    };
    let outcome = process_payload(vault.db(), &payload)?;
    if !prepared.is_empty() {
        persist_payload_assets(vault, &payload, &prepared)?;
    }
    Ok((
        1,
        (outcome.inserted_messages + outcome.updated_messages) as u64,
    ))
}

/// Normalize one Continue session file. Returns `None` for files that are not
/// sessions (index metadata, config blobs, empty histories).
pub fn build_payload(
    path: &Path,
) -> Result<Option<(IngestConversationPayload, Vec<PreparedAsset>)>> {
    let metadata = fs::metadata(path).map_err(|error| ChatistoryError::io(path, error))?;
    if metadata.len() > MAX_SESSION_BYTES {
        return Err(ChatistoryError::InvalidPayload(format!(
            "{} is {} bytes, above the {} byte limit",
            path.display(),
            metadata.len(),
            MAX_SESSION_BYTES
        )));
    }
    let contents = fs::read_to_string(path).map_err(|error| ChatistoryError::io(path, error))?;
    let Ok(value) = serde_json::from_str::<Value>(&contents) else {
        return Ok(None);
    };
    let Some(object) = value.as_object() else {
        return Ok(None);
    };
    let Some(history) = object.get("history").and_then(Value::as_array) else {
        return Ok(None);
    };
    if history.is_empty() {
        return Ok(None);
    }

    let file_stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("session");
    let session_id = object
        .get("sessionId")
        .or_else(|| object.get("session_id"))
        .or_else(|| object.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(file_stem)
        .to_string();

    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or_else(now_millis);
    let session_base_ts = object
        .get("dateCreated")
        .or_else(|| object.get("createdAt"))
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str().and_then(|s| s.parse::<i64>().ok()))
                .or_else(|| value.as_str().and_then(crate::util::parse_rfc3339_millis))
        })
        .unwrap_or(modified);

    let mut messages = Vec::new();
    let mut prepared = Vec::new();
    let mut previous: Option<String> = None;
    let mut seen = HashSet::new();
    let mut model: Option<String> = None;

    for (index, item) in history.iter().enumerate() {
        let Some(item) = item.as_object() else {
            continue;
        };
        let message = item
            .get("message")
            .and_then(Value::as_object)
            .unwrap_or(item);
        let rendered = render_content(message.get("content"));
        let role = role_from(
            message
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("user"),
        );
        let mut text = rendered.text;
        let mut thinking = rendered.thinking;
        if thinking.is_none() {
            if let Some(raw_reasoning) = message
                .get("reasoning")
                .or_else(|| message.get("thinking"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                thinking = Some(raw_reasoning.to_string());
            }
        }
        if let Some(context_md) = context_items_markdown(item.get("contextItems")) {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&context_md);
        }
        if let Some(tool_text) = tool_calls_markdown(message.get("toolCalls")) {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&tool_text);
        }
        if let Some(state_text) = tool_call_states_markdown(item.get("toolCallStates")) {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&state_text);
        }

        if text.trim().is_empty() && thinking.is_none() && rendered.assets.is_empty() {
            continue;
        }

        let id = format!("{session_id}:msg-{index}");
        if !seen.insert(id.clone()) {
            continue;
        }
        for (asset_index, content) in rendered.prepared {
            prepared.push(PreparedAsset {
                message_index: messages.len(),
                asset_index,
                content,
            });
        }
        if model.is_none() {
            model = message
                .get("model")
                .or_else(|| message.get("modelTitle"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
        }
        let msg_ts = message
            .get("createdAt")
            .or_else(|| item.get("createdAt"))
            .and_then(|value| {
                value
                    .as_i64()
                    .or_else(|| value.as_str().and_then(crate::util::parse_rfc3339_millis))
            })
            .unwrap_or_else(|| session_base_ts + index as i64 * 1_000);

        messages.push(IngestMessage {
            external_message_id: id.clone(),
            external_parent_id: previous.clone(),
            role,
            content_markdown: text,
            thinking_markdown: thinking,
            model_slug: None,
            created_at: msg_ts,
            assets: rendered.assets,
            raw_payload_json: None,
        });
        previous = Some(id);
    }

    if messages.is_empty() {
        return Ok(None);
    }

    let title = object
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|title| {
            !title.is_empty() && !GENERIC_TITLES.contains(&title.to_ascii_lowercase().as_str())
        })
        .map(|title| truncate_title(title, 120))
        .or_else(|| {
            messages
                .iter()
                .find(|message| {
                    message.role == MessageRole::User && !message.content_markdown.trim().is_empty()
                })
                .map(|message| truncate_title(&message.content_markdown, 80))
                .filter(|title| !title.is_empty())
        })
        .unwrap_or_else(|| format!("Continue session {session_id}"));

    let workspace = object
        .get("workspaceDirectory")
        .or_else(|| object.get("workspace_directory"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    let mut metadata = Map::new();
    metadata.insert(
        "origin".to_string(),
        Value::String("continue_dev".to_string()),
    );
    metadata.insert("session_id".to_string(), Value::String(session_id.clone()));

    Ok(Some((
        IngestConversationPayload {
            schema_version: 1,
            platform: Platform::ContinueDev,
            source_type: SourceType::DesktopWatcher,
            external_id: session_id,
            title,
            model_slug: model,
            workspace_path: workspace,
            created_at: modified,
            updated_at: modified,
            metadata,
            messages,
            replace_messages: false,
        },
        prepared,
    )))
}

fn role_from(role: &str) -> MessageRole {
    match role.trim().to_ascii_lowercase().as_str() {
        "assistant" => MessageRole::Assistant,
        "system" => MessageRole::System,
        "tool" => MessageRole::Tool,
        _ => MessageRole::User,
    }
}

struct RenderedContent {
    text: String,
    thinking: Option<String>,
    assets: Vec<IngestAssetRef>,
    prepared: Vec<(usize, PreparedAssetContent)>,
}

fn render_content(content: Option<&Value>) -> RenderedContent {
    let mut parts: Vec<String> = Vec::new();
    let mut thinking_parts: Vec<String> = Vec::new();
    let mut assets = Vec::new();
    let mut prepared = Vec::new();

    match content {
        Some(Value::String(text)) => {
            if !text.trim().is_empty() {
                parts.push(text.to_string());
            }
        }
        Some(Value::Array(blocks)) => {
            for block in blocks {
                match block {
                    Value::String(text) => {
                        if !text.trim().is_empty() {
                            parts.push(text.to_string());
                        }
                    }
                    Value::Object(object) => {
                        let block_type = object
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or("text")
                            .to_ascii_lowercase();
                        match block_type.as_str() {
                            "text" | "input_text" | "output_text" => {
                                if let Some(text) = object.get("text").and_then(Value::as_str) {
                                    if !text.trim().is_empty() {
                                        parts.push(text.to_string());
                                    }
                                }
                            }
                            "thinking" | "reasoning" => {
                                if let Some(text) = object
                                    .get("thinking")
                                    .or_else(|| object.get("reasoning"))
                                    .or_else(|| object.get("text"))
                                    .and_then(Value::as_str)
                                {
                                    if !text.trim().is_empty() {
                                        thinking_parts.push(text.to_string());
                                    }
                                }
                            }
                            "image" | "image_url" | "input_image" => {
                                if let Some((asset, prepared_content)) =
                                    image_asset(object, assets.len())
                                {
                                    let idx = assets.len();
                                    assets.push(asset);
                                    if let Some(prepared_content) = prepared_content {
                                        prepared.push((idx, prepared_content));
                                    }
                                }
                            }
                            _ => {
                                if let Some(text) = object.get("text").and_then(Value::as_str) {
                                    if !text.trim().is_empty() {
                                        parts.push(text.to_string());
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }

    RenderedContent {
        text: parts.join("\n\n").trim().to_string(),
        thinking: if thinking_parts.is_empty() {
            None
        } else {
            Some(thinking_parts.join("\n\n").trim().to_string())
        },
        assets,
        prepared,
    }
}

fn image_asset(
    block: &Map<String, Value>,
    index: usize,
) -> Option<(IngestAssetRef, Option<PreparedAssetContent>)> {
    let image_url = block.get("imageUrl").or_else(|| block.get("image_url"));
    let url = match image_url {
        Some(Value::String(url)) => url.clone(),
        Some(Value::Object(object)) => object
            .get("url")
            .and_then(Value::as_str)
            .map(str::to_string)?,
        _ => block
            .get("source")
            .and_then(Value::as_object)
            .and_then(|source| {
                let data = source.get("data").and_then(Value::as_str)?;
                let media_type = source
                    .get("media_type")
                    .and_then(Value::as_str)
                    .filter(|s| s.contains('/'))
                    .unwrap_or("image/png");
                Some(format!("data:{media_type};base64,{data}"))
            })?,
    };

    if let Some(rest) = url.strip_prefix("data:") {
        let (header, data) = rest.split_once(',')?;
        let mime_type = header
            .split(';')
            .next()
            .filter(|value| !value.is_empty())
            .unwrap_or("image/png")
            .to_string();
        let bytes = if header.contains(";base64") {
            decode_base64(data)?
        } else {
            data.as_bytes().to_vec()
        };
        if bytes.len() > MAX_INLINE_ASSET_BYTES {
            return None;
        }
        return Some((
            IngestAssetRef {
                external_asset_id: None,
                asset_type: AssetType::Image,
                mime_type: mime_type.clone(),
                original_filename: None,
                source_url: None,
                inline_text_content: None,
                sha256: None,
            },
            Some(PreparedAssetContent::Bytes {
                bytes,
                mime_type: Some(mime_type),
            }),
        ));
    }

    if url.starts_with("http://") || url.starts_with("https://") {
        return Some((
            IngestAssetRef {
                external_asset_id: None,
                asset_type: AssetType::Image,
                mime_type: "image/png".to_string(),
                original_filename: Some(format!("continue-image-{index}")),
                source_url: Some(url),
                inline_text_content: None,
                sha256: None,
            },
            None,
        ));
    }

    None
}

fn tool_calls_markdown(value: Option<&Value>) -> Option<String> {
    let calls = value?.as_array()?;
    let mut blocks = Vec::new();
    for call in calls {
        let Some(object) = call.as_object() else {
            continue;
        };
        let function = object.get("function").and_then(Value::as_object);
        let name = function
            .and_then(|function| function.get("name"))
            .or_else(|| object.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("tool");
        let arguments = function
            .and_then(|function| function.get("arguments"))
            .or_else(|| object.get("arguments"))
            .map(pretty_json)
            .unwrap_or_else(|| "{}".to_string());
        blocks.push(format!("**Tool call: {name}**\n```json\n{arguments}\n```"));
    }
    (!blocks.is_empty()).then(|| blocks.join("\n\n"))
}

fn tool_call_states_markdown(value: Option<&Value>) -> Option<String> {
    let states = value?.as_array()?;
    let mut blocks = Vec::new();
    for state in states {
        let Some(obj) = state.as_object() else {
            continue;
        };
        let call = obj.get("toolCall").and_then(Value::as_object);
        let name = call
            .and_then(|c| c.get("function"))
            .and_then(Value::as_object)
            .and_then(|f| f.get("name"))
            .and_then(Value::as_str)
            .or_else(|| obj.get("name").and_then(Value::as_str))
            .unwrap_or("tool");
        let mut section = format!("**Tool state: {name}**");
        if let Some(output) = obj.get("output").and_then(Value::as_array) {
            let texts: Vec<String> = output
                .iter()
                .filter_map(|item| item.get("content").and_then(Value::as_str))
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .collect();
            if !texts.is_empty() {
                section.push_str(&format!("\n```text\n{}\n```", texts.join("\n")));
            }
        }
        blocks.push(section);
    }
    (!blocks.is_empty()).then(|| blocks.join("\n\n"))
}

fn context_items_markdown(value: Option<&Value>) -> Option<String> {
    let items = value?.as_array()?;
    let mut lines = Vec::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let name = obj
            .get("name")
            .or_else(|| obj.get("description"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(name) = name {
            lines.push(format!("- `{name}`"));
        }
    }
    (!lines.is_empty()).then(|| format!("**Context**\n{}", lines.join("\n")))
}

fn pretty_json(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> Value {
        serde_json::json!({
            "sessionId": "continue-session-1",
            "title": "New Session",
            "workspaceDirectory": "/Users/demo/app",
            "history": [
                { "message": { "role": "user", "content": [{ "type": "text", "text": "Explain this repo" }] } },
                { "message": {
                    "role": "assistant",
                    "content": "It is a Rust app.",
                    "toolCalls": [{
                        "function": { "name": "readFile", "arguments": "{\"path\":\"Cargo.toml\"}" }
                    }]
                } }
            ]
        })
    }

    #[test]
    fn renders_history_roles_and_tool_calls() {
        let value = session();
        let history = value["history"].as_array().unwrap();
        assert_eq!(history.len(), 2);
        let tool = tool_calls_markdown(history[1]["message"].get("toolCalls")).unwrap();
        assert!(tool.contains("Tool call: readFile"));
    }

    #[test]
    fn ignores_non_session_documents() {
        let value = serde_json::json!({ "index": "metadata" });
        assert!(value.get("history").is_none());
    }

    #[test]
    fn maps_roles() {
        assert_eq!(role_from("assistant"), MessageRole::Assistant);
        assert_eq!(role_from("USER"), MessageRole::User);
        assert_eq!(role_from("system"), MessageRole::System);
    }
}
