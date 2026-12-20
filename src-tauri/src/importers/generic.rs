//! Generic transcript importer for loosely structured chat logs.
//!
//! Many tools export conversations as Markdown transcripts, JSONL event logs or
//! raw OpenAI-style chat-completion records. Rather than writing one importer per
//! tool, this module recognizes the common shapes and normalizes them into the
//! canonical payload with platform `local_llm` and a `format`/`app` metadata pair
//! so provenance stays visible in the vault.
//!
//! Supported inputs:
//!
//! - `.json` — `{ "messages": [...] }`, an array of such objects, an array of
//!   role messages, or `{ "request": ..., "response": ... }` pairs.
//! - `.jsonl` / `.ndjson` — one chat-completion record per line, or a flat list
//!   of role messages spread across lines.
//! - `.md` / `.markdown` / `.txt` — heading- or label-delimited transcripts
//!   (`## User`, `**Assistant:**`, `User:`), ignoring fences and code blocks.
//! - `.html` / `.htm` — HTML transcripts converted to Markdown first.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use walkdir::WalkDir;

use crate::error::{ChatistoryError, Result};
use crate::ingest::{
    AssetType, IngestAssetRef, IngestConversationPayload, IngestMessage, MessageRole, Platform,
    PreparedAsset, PreparedAssetContent, SourceType,
};
use crate::util::{decode_base64, now_millis, sha256_hex, truncate_title};
use crate::vault::Vault;

use super::html::html_to_markdown;
use super::{ingest_payload, ImportReport};

const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_INLINE_ASSET_BYTES: usize = 32 * 1024 * 1024;
const MAX_SCAN_DEPTH: usize = 4;

/// Extensions handled by the generic importer.
const SUPPORTED_EXTENSIONS: [&str; 8] = [
    "json", "jsonl", "ndjson", "md", "markdown", "txt", "html", "htm",
];

pub fn import(path: &Path, vault: &Vault) -> Result<ImportReport> {
    let files = collect_files(path)?;
    let mut report = ImportReport::new(Platform::LocalLlm, path);

    for file in files {
        match import_file(&file, vault, &mut report) {
            Ok(true) => {}
            Ok(false) => report.skipped += 1,
            Err(error) => {
                report.skipped += 1;
                report.record_error(format!("{}: {error}", file.display()));
            }
        }
    }

    if report.conversations_seen == 0 && report.errors.is_empty() {
        return Err(ChatistoryError::NotFound(format!(
            "no importable transcripts inside {}",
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
        .filter(|entry| is_supported(entry.path()))
        .map(|entry| entry.path().to_path_buf())
        .collect();
    files.sort();
    Ok(files)
}

fn is_supported(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase())
        .is_some_and(|extension| SUPPORTED_EXTENSIONS.contains(&extension.as_str()))
}

fn import_file(file: &Path, vault: &Vault, report: &mut ImportReport) -> Result<bool> {
    let metadata = fs::metadata(file).map_err(|error| ChatistoryError::io(file, error))?;
    if metadata.len() > MAX_FILE_BYTES {
        return Err(ChatistoryError::InvalidPayload(format!(
            "{} is {} bytes, above the {} byte limit",
            file.display(),
            metadata.len(),
            MAX_FILE_BYTES
        )));
    }

    let conversations = parse_file(file)?;
    if conversations.is_empty() {
        return Ok(false);
    }

    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or_else(now_millis);
    let source_key = file.to_string_lossy().to_string();

    for (index, conversation) in conversations.into_iter().enumerate() {
        report.conversations_seen += 1;
        let (payload, prepared) =
            match build_payload(&conversation, file, &source_key, index, modified) {
                Some(pair) => pair,
                None => {
                    report.skipped += 1;
                    continue;
                }
            };
        if let Err(error) = ingest_payload(vault, &payload, &prepared, report) {
            report.skipped += 1;
            report.record_error(format!("{}: {error}", file.display()));
        }
    }

    Ok(true)
}

// ---------------------------------------------------------------------------
// Normalized shapes
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct ParsedConversation {
    external_id: Option<String>,
    title: Option<String>,
    created_at: Option<i64>,
    updated_at: Option<i64>,
    model: Option<String>,
    messages: Vec<ParsedMessage>,
}

#[derive(Debug)]
struct ParsedMessage {
    role: MessageRole,
    text: String,
    thinking: Option<String>,
    created_at: i64,
    assets: Vec<IngestAssetRef>,
    prepared: Vec<(usize, PreparedAssetContent)>,
}

impl Default for ParsedMessage {
    fn default() -> Self {
        Self {
            role: MessageRole::User,
            text: String::new(),
            thinking: None,
            created_at: 0,
            assets: Vec::new(),
            prepared: Vec::new(),
        }
    }
}

impl ParsedMessage {
    fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.thinking.is_none() && self.assets.is_empty()
    }
}

fn parse_file(file: &Path) -> Result<Vec<ParsedConversation>> {
    let extension = file
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let contents = fs::read_to_string(file).map_err(|error| ChatistoryError::io(file, error))?;

    let conversations = match extension.as_str() {
        "json" => match serde_json::from_str::<Value>(&contents) {
            Ok(value) => conversations_from_value(&value),
            Err(_) => Vec::new(),
        },
        "jsonl" | "ndjson" => conversations_from_jsonl(&contents),
        "html" | "htm" => markdown_conversations(&html_to_markdown(&contents)),
        _ => markdown_conversations(&contents),
    };

    Ok(conversations
        .into_iter()
        .filter(|conversation| !conversation.messages.is_empty())
        .collect())
}

fn build_payload(
    conversation: &ParsedConversation,
    file: &Path,
    source_key: &str,
    index: usize,
    fallback_created_at: i64,
) -> Option<(IngestConversationPayload, Vec<PreparedAsset>)> {
    let file_stem = file
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("transcript");

    let external_id = conversation
        .external_id
        .clone()
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(|| {
            format!(
                "generic-{}-{index}",
                &sha256_hex(source_key.as_bytes())[..12]
            )
        });

    let mut messages = Vec::with_capacity(conversation.messages.len());
    let mut previous: Option<String> = None;
    let mut prepared_assets = Vec::new();

    for (message_index, message) in conversation.messages.iter().enumerate() {
        if message.is_empty() {
            continue;
        }
        let id = format!("{external_id}:msg-{message_index}");
        for (asset_index, content) in &message.prepared {
            prepared_assets.push(PreparedAsset {
                message_index: messages.len(),
                asset_index: *asset_index,
                content: content.clone(),
            });
        }
        messages.push(IngestMessage {
            external_message_id: id.clone(),
            external_parent_id: previous.clone(),
            role: message.role,
            content_markdown: message.text.clone(),
            thinking_markdown: message.thinking.clone(),
            model_slug: conversation.model.clone(),
            created_at: message.created_at,
            assets: message.assets.clone(),
            raw_payload_json: None,
        });
        previous = Some(id);
    }

    if messages.is_empty() {
        return None;
    }

    let created_at = conversation
        .created_at
        .or_else(|| {
            messages
                .iter()
                .map(|message| message.created_at)
                .find(|value| *value > 0)
        })
        .unwrap_or(fallback_created_at)
        .max(0);
    let updated_at = conversation
        .updated_at
        .or_else(|| {
            messages
                .iter()
                .map(|message| message.created_at)
                .max()
                .filter(|value| *value > 0)
        })
        .unwrap_or(created_at)
        .max(created_at);

    let title = conversation
        .title
        .as_deref()
        .map(|title| truncate_title(title.trim(), 120))
        .filter(|title| !title.is_empty())
        .or_else(|| {
            messages
                .iter()
                .find(|message| {
                    message.role == MessageRole::User && !message.content_markdown.trim().is_empty()
                })
                .map(|message| truncate_title(&message.content_markdown, 80))
                .filter(|title| !title.is_empty())
        })
        .unwrap_or_else(|| truncate_title(file_stem, 80));

    let mut metadata = Map::new();
    metadata.insert(
        "origin".to_string(),
        Value::String("generic_import".to_string()),
    );
    metadata.insert("format".to_string(), Value::String(format_of(file)));
    if let Some(app) = guess_app(file) {
        metadata.insert("app".to_string(), Value::String(app));
    }

    Some((
        IngestConversationPayload {
            schema_version: 1,
            platform: Platform::LocalLlm,
            source_type: SourceType::BulkImport,
            external_id,
            title,
            model_slug: conversation.model.clone(),
            workspace_path: None,
            created_at,
            updated_at,
            metadata,
            messages,
            replace_messages: false,
        },
        prepared_assets,
    ))
}

fn format_of(file: &Path) -> String {
    match file
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "json" => "json",
        "jsonl" | "ndjson" => "jsonl",
        "html" | "htm" => "html",
        _ => "markdown",
    }
    .to_string()
}

/// Best-effort provenance from the archive folder/file name.
fn guess_app(file: &Path) -> Option<String> {
    let haystack = file
        .components()
        .map(|component| component.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("/");
    const APPS: [(&str, &str); 8] = [
        ("open-webui", "open_webui"),
        ("openwebui", "open_webui"),
        ("lm-studio", "lm_studio"),
        ("lmstudio", "lm_studio"),
        ("anythingllm", "anythingllm"),
        ("cherry-studio", "cherry_studio"),
        ("cherrystudio", "cherry_studio"),
        ("chatbox", "chatbox"),
    ];
    APPS.iter()
        .find(|(needle, _)| haystack.contains(needle))
        .map(|(_, app)| (*app).to_string())
        .or_else(|| haystack.contains("/jan/").then(|| "jan".to_string()))
}

// ---------------------------------------------------------------------------
// JSON / JSONL shapes
// ---------------------------------------------------------------------------

fn conversations_from_value(value: &Value) -> Vec<ParsedConversation> {
    match value {
        Value::Array(items) => {
            if items.is_empty() {
                return Vec::new();
            }
            let all_role_messages = items.iter().all(looks_like_message);
            if all_role_messages {
                return vec![ParsedConversation {
                    messages: items.iter().filter_map(message_from_value).collect(),
                    ..ParsedConversation::default()
                }];
            }
            items
                .iter()
                .flat_map(conversations_from_value)
                .filter(|conversation| !conversation.messages.is_empty())
                .collect()
        }
        Value::Object(object) => conversation_from_object(object),
        _ => Vec::new(),
    }
}

fn conversation_from_object(object: &Map<String, Value>) -> Vec<ParsedConversation> {
    // OpenAI chat-completion request/response pair.
    if object.contains_key("request") || object.contains_key("response") {
        let mut conversation = ParsedConversation {
            external_id: string_field(object, &["id", "request_id", "conversation_id"]),
            title: string_field(object, &["title", "name", "summary"]),
            created_at: millis_field(object, &["created", "created_at", "timestamp"]),
            model: string_field(object, &["model", "model_slug"]),
            ..ParsedConversation::default()
        };

        if let Some(request) = object.get("request").and_then(Value::as_object) {
            conversation.model = conversation
                .model
                .take()
                .or_else(|| string_field(request, &["model"]));
            if let Some(messages) = request.get("messages") {
                conversation.messages.extend(messages_from_value(messages));
            } else if let Some(prompt) = request
                .get("prompt")
                .or_else(|| request.get("input"))
                .and_then(Value::as_str)
            {
                conversation
                    .messages
                    .push(simple_message(MessageRole::User, prompt));
            }
        }

        if let Some(response) = object.get("response") {
            conversation.messages.extend(response_messages(response));
        }

        if conversation.messages.is_empty() {
            return Vec::new();
        }
        return vec![conversation];
    }

    // Nested wrappers: { conversation: { messages: [...] } } / { chat: {...} }.
    for key in ["conversation", "chat", "data"] {
        if let Some(nested) = object.get(key).and_then(Value::as_object) {
            if nested.contains_key("messages") || nested.contains_key("history") {
                return conversation_from_object(nested);
            }
        }
    }

    let messages = object
        .get("messages")
        .or_else(|| object.get("history"))
        .map(messages_from_value)
        .unwrap_or_default();
    if messages.is_empty() {
        // Simple { prompt, response } logs.
        if let Some(prompt) = object.get("prompt").or_else(|| object.get("question")) {
            let mut conversation = ParsedConversation {
                title: string_field(object, &["title", "name"]),
                created_at: millis_field(object, &["created", "created_at", "timestamp"]),
                ..ParsedConversation::default()
            };
            if let Some(text) = prompt.as_str() {
                conversation
                    .messages
                    .push(simple_message(MessageRole::User, text));
            }
            if let Some(response) = object.get("response").or_else(|| object.get("answer")) {
                conversation.messages.extend(response_messages(response));
            }
            if conversation.messages.is_empty() {
                return Vec::new();
            }
            return vec![conversation];
        }
        return Vec::new();
    }

    let mut conversation = ParsedConversation {
        external_id: string_field(
            object,
            &[
                "id",
                "conversation_id",
                "conversationId",
                "session_id",
                "uuid",
            ],
        ),
        title: string_field(object, &["title", "name", "summary"]),
        created_at: millis_field(
            object,
            &["created", "created_at", "createdAt", "timestamp", "date"],
        ),
        updated_at: millis_field(object, &["updated", "updated_at", "updatedAt"]),
        model: string_field(object, &["model", "model_slug", "modelSlug"]),
        messages,
    };
    if conversation.created_at.is_none() {
        conversation.created_at = conversation
            .messages
            .iter()
            .map(|message| message.created_at)
            .find(|value| *value > 0);
    }
    vec![conversation]
}

fn conversations_from_jsonl(contents: &str) -> Vec<ParsedConversation> {
    let mut records: Vec<Value> = Vec::new();
    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            records.push(value);
        }
    }
    if records.is_empty() {
        return Vec::new();
    }

    if records.iter().all(looks_like_message) {
        return vec![ParsedConversation {
            messages: records.iter().filter_map(message_from_value).collect(),
            ..ParsedConversation::default()
        }];
    }

    records
        .iter()
        .flat_map(conversations_from_value)
        .filter(|conversation| !conversation.messages.is_empty())
        .collect()
}

fn looks_like_message(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|object| object.contains_key("role") && object.contains_key("content"))
}

fn messages_from_value(value: &Value) -> Vec<ParsedMessage> {
    match value {
        Value::Array(items) => items.iter().filter_map(message_from_value).collect(),
        Value::String(text) => vec![simple_message(MessageRole::User, text)],
        Value::Object(_) => message_from_value(value).into_iter().collect(),
        _ => Vec::new(),
    }
}

fn message_from_value(value: &Value) -> Option<ParsedMessage> {
    let object = value.as_object()?;
    let role = role_from(object.get("role").and_then(Value::as_str).unwrap_or("user"));
    let rendered = render_content(object.get("content"));
    let mut message = ParsedMessage {
        role,
        text: rendered.text,
        thinking: rendered.thinking,
        created_at: millis_field(
            object,
            &["created_at", "createdAt", "timestamp", "ts", "time"],
        )
        .unwrap_or(0),
        assets: rendered.assets,
        prepared: rendered.prepared,
    };

    if let Some(tool_calls) = object.get("tool_calls").and_then(Value::as_array) {
        for call in tool_calls {
            if let Some(block) = tool_call_block(call) {
                message.text.push_str(&block);
            }
        }
    }
    if message.text.trim().is_empty() && message.role == MessageRole::Tool {
        if let Some(name) = object.get("name").and_then(Value::as_str) {
            message.text = format!("**Tool: {name}**");
        }
    }
    if message.is_empty() {
        return None;
    }
    Some(message)
}

fn role_from(role: &str) -> MessageRole {
    match role.trim().to_ascii_lowercase().as_str() {
        "system" | "developer" => MessageRole::System,
        "assistant" | "ai" | "model" | "bot" => MessageRole::Assistant,
        "tool" | "function" => MessageRole::Tool,
        _ => MessageRole::User,
    }
}

fn simple_message(role: MessageRole, text: &str) -> ParsedMessage {
    ParsedMessage {
        role,
        text: text.to_string(),
        ..ParsedMessage::default()
    }
}

fn response_messages(response: &Value) -> Vec<ParsedMessage> {
    match response {
        Value::String(text) => vec![simple_message(MessageRole::Assistant, text)],
        Value::Array(items) => items.iter().flat_map(response_messages).collect(),
        Value::Object(object) => {
            if let Some(choices) = object.get("choices").and_then(Value::as_array) {
                return choices
                    .iter()
                    .filter_map(|choice| choice.get("message"))
                    .filter_map(message_from_value)
                    .collect();
            }
            if object.contains_key("content") || object.contains_key("role") {
                return message_from_value(response).into_iter().collect();
            }
            object
                .get("output")
                .or_else(|| object.get("text"))
                .or_else(|| object.get("message"))
                .map(response_messages)
                .unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

fn tool_call_block(call: &Value) -> Option<String> {
    let object = call.as_object()?;
    let function = object.get("function").and_then(Value::as_object);
    let name = function
        .and_then(|function| function.get("name"))
        .or_else(|| object.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("tool");
    let arguments = function
        .and_then(|function| function.get("arguments"))
        .or_else(|| object.get("arguments"))
        .or_else(|| object.get("input"));
    let rendered = arguments
        .map(pretty_json)
        .unwrap_or_else(|| "{}".to_string());
    Some(format!(
        "\n\n**Tool call: {name}**\n```json\n{rendered}\n```"
    ))
}

// ---------------------------------------------------------------------------
// Content rendering
// ---------------------------------------------------------------------------

#[derive(Default)]
struct RenderedContent {
    text: String,
    thinking: Option<String>,
    assets: Vec<IngestAssetRef>,
    prepared: Vec<(usize, PreparedAssetContent)>,
}

fn render_content(content: Option<&Value>) -> RenderedContent {
    let mut text_parts: Vec<String> = Vec::new();
    let mut thinking_parts: Vec<String> = Vec::new();
    let mut assets: Vec<IngestAssetRef> = Vec::new();
    let mut prepared: Vec<(usize, PreparedAssetContent)> = Vec::new();

    match content {
        Some(Value::String(text)) => push_text(&mut text_parts, text),
        Some(Value::Array(blocks)) => {
            for block in blocks {
                match block {
                    Value::String(text) => push_text(&mut text_parts, text),
                    Value::Object(object) => {
                        let block_type = object
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or("text")
                            .to_ascii_lowercase();
                        match block_type.as_str() {
                            "text" | "input_text" | "output_text" | "markdown" | "message" => {
                                if let Some(text) = object.get("text").and_then(Value::as_str) {
                                    push_text(&mut text_parts, text);
                                }
                            }
                            "thinking" | "reasoning" | "reasoning_text" => {
                                if let Some(text) = object
                                    .get("thinking")
                                    .or_else(|| object.get("text"))
                                    .and_then(Value::as_str)
                                {
                                    push_text(&mut thinking_parts, text);
                                }
                            }
                            "image_url" | "input_image" | "image" => {
                                if let Some(asset) = media_asset(
                                    object,
                                    AssetType::Image,
                                    "image/png",
                                    &mut prepared,
                                    assets.len(),
                                ) {
                                    assets.push(asset);
                                }
                            }
                            "input_audio" | "audio" => {
                                if let Some(asset) = media_asset(
                                    object,
                                    AssetType::Audio,
                                    "audio/mpeg",
                                    &mut prepared,
                                    assets.len(),
                                ) {
                                    assets.push(asset);
                                }
                            }
                            "tool_use" | "tool_call" | "function_call" => {
                                let name =
                                    object.get("name").and_then(Value::as_str).unwrap_or("tool");
                                let input = object
                                    .get("input")
                                    .or_else(|| object.get("arguments"))
                                    .map(pretty_json)
                                    .unwrap_or_else(|| "{}".to_string());
                                push_text(
                                    &mut text_parts,
                                    &format!("**Tool call: {name}**\n```json\n{input}\n```"),
                                );
                            }
                            "tool_result" | "function_call_output" => {
                                let output = object
                                    .get("content")
                                    .or_else(|| object.get("output"))
                                    .map(flatten_output)
                                    .unwrap_or_default();
                                if !output.trim().is_empty() {
                                    push_text(&mut text_parts, &fence_text(&output));
                                }
                            }
                            _ => {
                                if let Some(text) = object.get("text").and_then(Value::as_str) {
                                    push_text(&mut text_parts, text);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Some(Value::Object(object)) => {
            let rendered = render_content(Some(&Value::Array(vec![Value::Object(object.clone())])));
            return rendered;
        }
        _ => {}
    }

    RenderedContent {
        text: text_parts.join("\n\n").trim().to_string(),
        thinking: if thinking_parts.is_empty() {
            None
        } else {
            Some(thinking_parts.join("\n\n").trim().to_string())
        },
        assets,
        prepared,
    }
}

fn push_text(parts: &mut Vec<String>, text: &str) {
    if !text.trim().is_empty() {
        parts.push(text.to_string());
    }
}

fn media_asset(
    block: &Map<String, Value>,
    asset_type: AssetType,
    fallback_mime: &str,
    prepared: &mut Vec<(usize, PreparedAssetContent)>,
    asset_index: usize,
) -> Option<IngestAssetRef> {
    let candidate = block
        .get("image_url")
        .or_else(|| block.get("audio_url"))
        .or_else(|| block.get("url"))
        .or_else(|| block.get("imageUrl"));
    let raw_url = match candidate {
        Some(Value::String(url)) => Some(url.clone()),
        Some(Value::Object(object)) => object
            .get("url")
            .and_then(Value::as_str)
            .map(str::to_string),
        _ => block
            .get("source")
            .and_then(Value::as_object)
            .and_then(|source| {
                let data = source.get("data").and_then(Value::as_str)?;
                let media_type = source
                    .get("media_type")
                    .and_then(Value::as_str)
                    .filter(|s| s.contains('/'))
                    .unwrap_or(fallback_mime);
                Some(format!("data:{media_type};base64,{data}"))
            }),
    }?;

    if let Some(rest) = raw_url.strip_prefix("data:") {
        let (header, data) = rest.split_once(',')?;
        let mime_type = header
            .split(';')
            .next()
            .filter(|value| !value.is_empty())
            .unwrap_or(fallback_mime)
            .to_string();
        let bytes = if header.contains(";base64") {
            decode_base64(data)?
        } else {
            data.as_bytes().to_vec()
        };
        if bytes.len() > MAX_INLINE_ASSET_BYTES {
            return None;
        }
        prepared.push((
            asset_index,
            PreparedAssetContent::Bytes {
                bytes,
                mime_type: Some(mime_type.clone()),
            },
        ));
        return Some(IngestAssetRef {
            external_asset_id: None,
            asset_type,
            mime_type,
            original_filename: None,
            source_url: None,
            inline_text_content: None,
            sha256: None,
        });
    }

    if raw_url.starts_with("http://") || raw_url.starts_with("https://") {
        return Some(IngestAssetRef {
            external_asset_id: None,
            asset_type,
            mime_type: fallback_mime.to_string(),
            original_filename: None,
            source_url: Some(raw_url),
            inline_text_content: None,
            sha256: None,
        });
    }

    None
}

fn flatten_output(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(flatten_output)
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        Value::Object(object) => object
            .get("text")
            .or_else(|| object.get("output"))
            .or_else(|| object.get("content"))
            .map(flatten_output)
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| pretty_json(value)),
        _ => String::new(),
    }
}

fn fence_text(text: &str) -> String {
    if text.trim_start().starts_with("```") {
        return text.to_string();
    }
    format!("```text\n{}\n```", text.trim_end())
}

fn pretty_json(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Markdown transcripts
// ---------------------------------------------------------------------------

fn markdown_conversations(contents: &str) -> Vec<ParsedConversation> {
    let mut blocks: Vec<(MessageRole, Vec<String>)> = Vec::new();
    let mut current_role: Option<MessageRole> = None;
    let mut current_lines: Vec<String> = Vec::new();
    let mut in_fence = false;
    let mut saw_role_header = false;

    let flush = |role: Option<MessageRole>,
                 lines: &mut Vec<String>,
                 blocks: &mut Vec<(MessageRole, Vec<String>)>| {
        let text = lines.join("\n").trim().to_string();
        lines.clear();
        if text.is_empty() {
            return;
        }
        // Content before the first role header is a title or export banner when it
        // consists only of headings; prose is still kept as a user prompt.
        if role.is_none()
            && text
                .lines()
                .all(|line| line.trim().is_empty() || line.trim_start().starts_with('#'))
        {
            return;
        }
        blocks.push((role.unwrap_or(MessageRole::User), vec![text]));
    };

    for line in contents.lines() {
        let trimmed = line.trim();

        // Track fenced code so `# comment` lines inside code are not headings.
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            current_lines.push(line.to_string());
            continue;
        }

        if !in_fence {
            if let Some((role, inline)) = role_header(trimmed) {
                saw_role_header = true;
                flush(current_role, &mut current_lines, &mut blocks);
                current_role = Some(role);
                if let Some(inline) = inline {
                    current_lines.push(inline);
                }
                continue;
            }
        }

        current_lines.push(line.to_string());
    }
    flush(current_role, &mut current_lines, &mut blocks);

    if !saw_role_header {
        return Vec::new();
    }

    let mut conversation = ParsedConversation::default();
    for (role, lines) in blocks {
        let text = lines.join("\n").trim().to_string();
        if text.is_empty() {
            continue;
        }
        conversation.messages.push(simple_message(role, &text));
    }
    if conversation.messages.is_empty() {
        return Vec::new();
    }
    vec![conversation]
}

/// Recognize a transcript role header such as `## Assistant`, `**User:**` or
/// `User: hello`. Returns the role and any text that followed the label inline.
fn role_header(line: &str) -> Option<(MessageRole, Option<String>)> {
    let trimmed = line.trim();

    // Markdown heading: `### Role`.
    if let Some(rest) = trimmed.strip_prefix('#') {
        let rest = rest.trim_start_matches('#').trim();
        if rest.chars().count() <= 32 {
            return role_word(rest).map(|role| (role, None));
        }
        return None;
    }

    // Bold label: `**Role**`, `**Role:**` or `**Role:** text`.
    if let Some(rest) = trimmed.strip_prefix("**") {
        let (label, tail) = rest.split_once("**")?;
        let role = role_word(label)?;
        let tail = tail.trim_start_matches(':').trim();
        return Some((role, (!tail.is_empty()).then(|| tail.to_string())));
    }

    // Plain label: strict speaker labels (`User: hello`, `Assistant: hi`, `Human:`, `System:`)
    // so prose lines like `Answer: ...` or `Note:` don't falsely split turns.
    if let Some((label, tail)) = trimmed.split_once(':') {
        if label.chars().count() > 16 {
            return None;
        }
        let lower = label.trim().to_ascii_lowercase();
        if !matches!(
            lower.as_str(),
            "user" | "human" | "assistant" | "system" | "chatgpt" | "claude" | "gemini"
        ) {
            return None;
        }
        let role = role_word(label)?;
        let tail = tail.trim();
        return Some((role, (!tail.is_empty()).then(|| tail.to_string())));
    }

    if trimmed.chars().count() <= 16 {
        return role_word(trimmed).map(|role| (role, None));
    }
    None
}

fn role_word(word: &str) -> Option<MessageRole> {
    let normalized = word.trim().to_ascii_lowercase();
    let normalized = normalized.trim_end_matches(':').trim();
    match normalized {
        "user" | "human" | "you" | "prompt" | "me" | "question" => Some(MessageRole::User),
        "assistant" | "ai" | "bot" | "model" | "response" | "answer" | "chatgpt" | "claude"
        | "gemini" => Some(MessageRole::Assistant),
        "system" => Some(MessageRole::System),
        "tool" | "function" | "tool result" => Some(MessageRole::Tool),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Field helpers
// ---------------------------------------------------------------------------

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
    keys.iter().find_map(|key| {
        let value = object.get(*key)?;
        let raw = match value {
            Value::Number(number) => number.as_f64()?,
            Value::String(text) => text.trim().parse::<f64>().ok().or_else(|| {
                crate::util::parse_rfc3339_millis(text.trim()).map(|millis| millis as f64)
            })?,
            _ => return None,
        };
        // Heuristic: seconds vs milliseconds.
        let millis = if raw > 0.0 && raw < 100_000_000_000.0 {
            raw * 1000.0
        } else {
            raw
        };
        Some(millis.round() as i64)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_role_headers_and_ignores_code_fences() {
        let markdown = "## User\nWhy?\n\n## Assistant\nBecause:\n```sh\n# not a heading\n```\n";
        let conversations = markdown_conversations(markdown);
        assert_eq!(conversations.len(), 1);
        let messages = &conversations[0].messages;
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, MessageRole::User);
        assert_eq!(messages[0].text, "Why?");
        assert_eq!(messages[1].role, MessageRole::Assistant);
        assert!(messages[1].text.contains("# not a heading"));
    }

    #[test]
    fn parses_bold_and_inline_labels() {
        let markdown = "**User:** hello\n\n**Assistant:** hi there";
        let conversations = markdown_conversations(markdown);
        assert_eq!(conversations.len(), 1);
        assert_eq!(conversations[0].messages.len(), 2);
        assert_eq!(conversations[0].messages[0].text, "hello");
    }

    #[test]
    fn ignores_markdown_without_roles() {
        assert!(markdown_conversations("# Notes\njust prose").is_empty());
    }

    #[test]
    fn drops_heading_only_preamble_before_first_role() {
        let markdown = "# Exported chat\n\n## You\nhello\n\n## Assistant\nhi";
        let conversations = markdown_conversations(markdown);
        assert_eq!(conversations.len(), 1);
        assert_eq!(conversations[0].messages.len(), 2);
        assert_eq!(conversations[0].messages[0].text, "hello");
    }

    #[test]
    fn keeps_prose_preamble_as_first_prompt() {
        let markdown = "hello there\n\n## Assistant\nhi";
        let conversations = markdown_conversations(markdown);
        assert_eq!(conversations.len(), 1);
        assert_eq!(conversations[0].messages.len(), 2);
        assert_eq!(conversations[0].messages[0].role, MessageRole::User);
        assert_eq!(conversations[0].messages[0].text, "hello there");
    }

    #[test]
    fn reads_openai_style_records() {
        let value = serde_json::json!({
            "messages": [
                { "role": "system", "content": "be brief" },
                { "role": "user", "content": [{ "type": "text", "text": "Hi" }] },
                {
                    "role": "assistant",
                    "content": "Hello",
                    "tool_calls": [{
                        "function": { "name": "lookup", "arguments": "{\"id\":1}" }
                    }]
                }
            ]
        });
        let conversations = conversations_from_value(&value);
        assert_eq!(conversations.len(), 1);
        let messages = &conversations[0].messages;
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1].role, MessageRole::User);
        assert!(messages[2].text.contains("Tool call: lookup"));
    }

    #[test]
    fn reads_request_response_pairs() {
        let value = serde_json::json!({
            "request": { "model": "gpt-4o", "messages": [{ "role": "user", "content": "ping" }] },
            "response": { "choices": [{ "message": { "role": "assistant", "content": "pong" } }] },
            "created": 1_700_000_000
        });
        let conversations = conversations_from_value(&value);
        assert_eq!(conversations.len(), 1);
        assert_eq!(conversations[0].messages.len(), 2);
        assert_eq!(conversations[0].model.as_deref(), Some("gpt-4o"));
        assert_eq!(conversations[0].created_at, Some(1_700_000_000_000));
    }

    #[test]
    fn groups_jsonl_role_lines_into_one_conversation() {
        let contents = "{\"role\":\"user\",\"content\":\"one\"}\n{\"role\":\"assistant\",\"content\":\"two\"}\n";
        let conversations = conversations_from_jsonl(contents);
        assert_eq!(conversations.len(), 1);
        assert_eq!(conversations[0].messages.len(), 2);
    }

    #[test]
    fn guesses_app_provenance_from_path() {
        assert_eq!(
            guess_app(Path::new("/exports/open-webui/chat.jsonl")).as_deref(),
            Some("open_webui")
        );
        assert_eq!(guess_app(Path::new("/exports/notes/chat.md")), None);
    }
}
