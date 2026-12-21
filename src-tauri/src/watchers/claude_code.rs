//! Claude Code session log adapter (`~/.claude/projects/**/*.jsonl`).
//!
//! Each JSONL file is one session. Lines with `type: "user" | "assistant"` carry
//! `uuid`, `parentUuid`, `timestamp` and a `message` object; `type: "summary"`
//! lines carry the session title. `uuid` maps to `external_message_id` and
//! `parentUuid` to `external_parent_id`, preserving branches and sidechains.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use walkdir::WalkDir;

use crate::error::{ChatistoryError, Result};
use crate::ingest::{
    persist_payload_assets, process_payload, AssetType, IngestAssetRef, IngestConversationPayload,
    IngestMessage, MessageRole, Platform, PreparedAsset, PreparedAssetContent, SourceType,
};
use crate::util::{decode_base64, now_millis, parse_rfc3339_millis, truncate_title};
use crate::vault::Vault;

use super::AdapterScan;

const MAX_SESSION_FILE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_BASE64_IMAGE_BYTES: usize = 32 * 1024 * 1024;

/// Whether a path is a Claude Code session log under the watched projects root.
pub fn is_relevant(root: &Path, path: &Path) -> bool {
    path.starts_with(root)
        && path.extension().and_then(|extension| extension.to_str()) == Some("jsonl")
}

/// Scan every session log under the projects root.
pub fn scan_root(vault: &Vault, root: &Path) -> AdapterScan {
    let mut scan = AdapterScan::default();
    if !root.is_dir() {
        return scan;
    }

    let mut files: Vec<PathBuf> = WalkDir::new(root)
        .min_depth(1)
        .max_depth(4)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.path().to_path_buf())
        .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("jsonl"))
        .collect();
    files.sort();

    for path in files {
        match ingest_file(vault, root, &path) {
            Ok((conversations, messages)) => {
                scan.conversations += conversations;
                scan.messages += messages;
            }
            Err(error) => scan.record_error(format!("{}: {error}", path.display())),
        }
    }

    scan
}

/// Ingest one Claude Code session log, returning `(conversations, messages)`.
pub fn ingest_file(vault: &Vault, root: &Path, path: &Path) -> Result<(u64, u64)> {
    let (payload, prepared) = build_payload(root, path)?;
    let outcome = process_payload(vault.db(), &payload)?;
    if !prepared.is_empty() {
        persist_payload_assets(vault, &payload, &prepared)?;
    }
    Ok((
        1,
        (outcome.inserted_messages + outcome.updated_messages) as u64,
    ))
}

struct ParsedLine {
    message_id: String,
    parent_id: Option<String>,
    role: MessageRole,
    content: String,
    thinking: Option<String>,
    model_slug: Option<String>,
    created_at: i64,
    assets: Vec<IngestAssetRef>,
    prepared: Vec<(usize, PreparedAssetContent)>,
}

/// Conversation-level fields that differ between Claude Code sessions and
/// Claude Desktop's embedded Cowork/Code transcripts.
pub(crate) struct SessionContext {
    pub platform: Platform,
    pub origin: &'static str,
    pub external_id: String,
    pub session_id: String,
    pub fallback_label: &'static str,
    pub initial_workspace_path: Option<String>,
    pub project: Option<String>,
}

/// Normalize one JSONL session log into the canonical payload.
pub fn build_payload(
    root: &Path,
    path: &Path,
) -> Result<(IngestConversationPayload, Vec<PreparedAsset>)> {
    let contents = read_session_file(path)?;

    let rel = path.strip_prefix(root).ok();
    let is_subagent = rel.is_some_and(|r| {
        r.components()
            .any(|c| c.as_os_str().to_string_lossy() == "subagents")
    });
    let base_stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("session");
    let session_id = if is_subagent {
        if let Some(rel_path) = rel {
            let parent_session = rel_path
                .components()
                .nth(1)
                .map(|c| c.as_os_str().to_string_lossy().to_string())
                .unwrap_or_default();
            if !parent_session.is_empty() && parent_session != "subagents" {
                format!("{parent_session}:{base_stem}")
            } else {
                base_stem.to_string()
            }
        } else {
            base_stem.to_string()
        }
    } else {
        base_stem.to_string()
    };
    let project_dir = rel
        .and_then(|relative| relative.components().next())
        .map(|component| component.as_os_str().to_string_lossy().to_string())
        .unwrap_or_default();

    let context = SessionContext {
        platform: Platform::ClaudeCode,
        origin: "claude_code",
        external_id: session_id.clone(),
        session_id,
        fallback_label: "Claude Code session",
        initial_workspace_path: decode_project_dir(&project_dir),
        project: (!project_dir.is_empty()).then_some(project_dir),
    };
    build_from_contents(path, &contents, context)
}

/// Normalize a Claude Desktop transcript with desktop-specific identity.
pub(crate) fn build_payload_with(
    path: &Path,
    context: SessionContext,
) -> Result<(IngestConversationPayload, Vec<PreparedAsset>)> {
    let contents = read_session_file(path)?;
    build_from_contents(path, &contents, context)
}

fn read_session_file(path: &Path) -> Result<String> {
    let metadata = fs::metadata(path).map_err(|error| ChatistoryError::io(path, error))?;
    if metadata.len() > MAX_SESSION_FILE_BYTES {
        return Err(ChatistoryError::InvalidPayload(format!(
            "session log {} is {} bytes, above the {} byte limit",
            path.display(),
            metadata.len(),
            MAX_SESSION_FILE_BYTES
        )));
    }
    fs::read_to_string(path).map_err(|error| ChatistoryError::io(path, error))
}

fn build_from_contents(
    path: &Path,
    contents: &str,
    context: SessionContext,
) -> Result<(IngestConversationPayload, Vec<PreparedAsset>)> {
    let _ = path;
    let session_id = context.session_id.clone();
    let mut workspace_path = context.initial_workspace_path.clone();
    let mut saw_cwd = false;

    let mut summary_title: Option<String> = None;
    let mut parsed: Vec<ParsedLine> = Vec::new();
    let mut index_by_id: HashMap<String, usize> = HashMap::new();
    // Track ALL line uuid -> parentUuid edges (even skipped progress/compact
    // lines) so surviving messages walk up to their nearest kept ancestor
    // instead of flattening branches and sidechains.
    let mut all_parents: HashMap<String, String> = HashMap::new();

    for (line_number, raw_line) in contents.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(object) = value.as_object() else {
            continue;
        };

        if let (Some(uid), Some(pid)) = (
            object
                .get("uuid")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty()),
            object
                .get("parentUuid")
                .or_else(|| object.get("parent_uuid"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty()),
        ) {
            if uid != pid {
                all_parents.insert(uid.to_string(), pid.to_string());
            }
        }

        if !saw_cwd {
            if let Some(cwd) = object
                .get("cwd")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                workspace_path = Some(cwd.to_string());
                saw_cwd = true;
            }
        }

        let line_type = object
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();

        if line_type == "summary" || line_type == "custom-title" {
            if let Some(summary) = object
                .get("summary")
                .or_else(|| object.get("customTitle"))
                .or_else(|| object.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                summary_title = Some(summary.to_string());
            }
            continue;
        }

        if !matches!(line_type, "user" | "assistant" | "system") {
            continue;
        }

        let Some(message) = object.get("message").and_then(Value::as_object) else {
            continue;
        };

        let message_id = object
            .get("uuid")
            .and_then(Value::as_str)
            .or_else(|| message.get("id").and_then(Value::as_str))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{session_id}:line-{line_number}"));

        let parent_id = object
            .get("parentUuid")
            .or_else(|| object.get("parent_uuid"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty() && *value != message_id)
            .map(str::to_string);

        let role = match message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or(line_type)
        {
            "assistant" => MessageRole::Assistant,
            "system" => MessageRole::System,
            "tool" => MessageRole::Tool,
            _ => MessageRole::User,
        };

        let rendered = render_message_content(message.get("content"));
        let role = if role == MessageRole::User && rendered.only_tool_results {
            MessageRole::Tool
        } else {
            role
        };

        if rendered.text.trim().is_empty()
            && rendered.thinking.is_none()
            && rendered.assets.is_empty()
        {
            continue;
        }

        let created_at = object
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_millis)
            .unwrap_or(0);
        let model_slug = message
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);

        let parsed_line = ParsedLine {
            message_id: message_id.clone(),
            parent_id,
            role,
            content: rendered.text,
            thinking: rendered.thinking,
            model_slug,
            created_at,
            assets: rendered.assets,
            prepared: rendered.prepared_contents,
        };

        // Streaming assistant messages may append updated lines with the same
        // uuid; keep the latest snapshot in its original position.
        if let Some(existing) = index_by_id.get(&message_id).copied() {
            parsed[existing] = parsed_line;
        } else {
            index_by_id.insert(message_id, parsed.len());
            parsed.push(parsed_line);
        }
    }

    if parsed.is_empty() {
        return Err(ChatistoryError::InvalidPayload(format!(
            "{} {} has no messages",
            context.fallback_label, session_id
        )));
    }

    let known_ids: HashSet<String> = parsed.iter().map(|line| line.message_id.clone()).collect();
    let resolve_ancestor = |start: &str| -> Option<String> {
        let mut visited = HashSet::new();
        let mut cursor = Some(start);
        while let Some(current) = cursor {
            if !visited.insert(current) {
                return None;
            }
            if known_ids.contains(current) {
                return Some(current.to_string());
            }
            cursor = all_parents.get(current).map(String::as_str);
        }
        None
    };

    let mut previous_in_file: Option<String> = None;
    for line in &mut parsed {
        // Walk through skipped progress/compact/empty lines to the nearest kept
        // ancestor so branching sidechains stay attached properly.
        if let Some(parent) = line.parent_id.clone() {
            line.parent_id = resolve_ancestor(&parent);
        }
        if line.parent_id.is_none() {
            line.parent_id = previous_in_file.clone();
        }
        if line.parent_id.as_deref() == Some(line.message_id.as_str()) {
            line.parent_id = previous_in_file.clone();
        }
        previous_in_file = Some(line.message_id.clone());
    }

    let mut created_at: Option<i64> = None;
    let mut updated_at = 0i64;
    let mut prepared_assets = Vec::new();
    let mut messages = Vec::with_capacity(parsed.len());
    let mut seen = HashSet::new();

    for (message_index, mut line) in parsed.into_iter().enumerate() {
        if !seen.insert(line.message_id.clone()) {
            continue;
        }
        if line.created_at > 0 {
            created_at =
                Some(created_at.map_or(line.created_at, |current| current.min(line.created_at)));
            updated_at = updated_at.max(line.created_at);
        }
        for (asset_index, content) in line.prepared.drain(..) {
            prepared_assets.push(PreparedAsset {
                message_index,
                asset_index,
                content,
            });
        }
        messages.push(IngestMessage {
            external_message_id: line.message_id,
            external_parent_id: line.parent_id,
            role: line.role,
            content_markdown: line.content,
            thinking_markdown: line.thinking,
            model_slug: line.model_slug,
            created_at: line.created_at,
            assets: line.assets,
            raw_payload_json: None,
        });
    }

    let created_at = created_at.unwrap_or_else(now_millis);
    let updated_at = updated_at.max(created_at);

    let mut title = summary_title
        .map(|summary| truncate_title(&summary, 200))
        .filter(|title| !title.is_empty())
        .unwrap_or_default();
    if title.is_empty() {
        title = messages
            .iter()
            .find(|message| {
                message.role == MessageRole::User && !message.content_markdown.trim().is_empty()
            })
            .map(|message| truncate_title(&message.content_markdown, 80))
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| format!("{} {}", context.fallback_label, session_id));
    }

    let model_slug = messages
        .iter()
        .find_map(|message| message.model_slug.clone());

    let mut metadata = Map::new();
    metadata.insert(
        "origin".to_string(),
        Value::String(context.origin.to_string()),
    );
    metadata.insert("session_id".to_string(), Value::String(session_id.clone()));
    if let Some(project) = context.project.clone() {
        metadata.insert("project".to_string(), Value::String(project));
    }

    Ok((
        IngestConversationPayload {
            schema_version: 1,
            platform: context.platform,
            source_type: SourceType::DesktopWatcher,
            external_id: context.external_id,
            title,
            model_slug,
            workspace_path,
            created_at,
            updated_at,
            metadata,
            messages,
            replace_messages: false,
        },
        prepared_assets,
    ))
}

/// Best-effort reversal of Claude Code's directory encoding (`-Users-me-app`
/// becomes `/Users/me/app`). Hyphens inside real path segments are ambiguous,
/// which is why this is stored as informational metadata only.
fn decode_project_dir(name: &str) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    if name.starts_with('-') {
        Some(name.replace('-', "/"))
    } else {
        Some(name.to_string())
    }
}

struct RenderedContent {
    text: String,
    thinking: Option<String>,
    assets: Vec<IngestAssetRef>,
    prepared_contents: Vec<(usize, PreparedAssetContent)>,
    only_tool_results: bool,
}

fn render_message_content(content: Option<&Value>) -> RenderedContent {
    let mut text_parts = Vec::new();
    let mut thinking_parts = Vec::new();
    let mut assets = Vec::new();
    let mut prepared_contents = Vec::new();
    let mut block_count = 0usize;
    let mut tool_results = 0usize;

    match content {
        Some(Value::String(text)) => {
            if !text.trim().is_empty() {
                text_parts.push(text.clone());
            }
            block_count = 1;
        }
        Some(Value::Array(blocks)) => {
            for block in blocks {
                let Some(object) = block.as_object() else {
                    if let Some(text) = block.as_str() {
                        if !text.trim().is_empty() {
                            text_parts.push(text.to_string());
                        }
                        block_count += 1;
                    }
                    continue;
                };
                let block_type = object.get("type").and_then(Value::as_str).unwrap_or("text");
                block_count += 1;
                match block_type {
                    "text" => {
                        if let Some(text) = object.get("text").and_then(Value::as_str) {
                            if !text.trim().is_empty() {
                                text_parts.push(text.to_string());
                            }
                        }
                    }
                    "thinking" | "redacted_thinking" => {
                        if let Some(thinking) = object
                            .get("thinking")
                            .or_else(|| object.get("text"))
                            .and_then(Value::as_str)
                        {
                            if !thinking.trim().is_empty() {
                                thinking_parts.push(thinking.to_string());
                            }
                        } else if block_type == "redacted_thinking" {
                            thinking_parts.push("_(redacted thinking)_".to_string());
                        }
                    }
                    "tool_use" | "server_tool_use" => {
                        let name = object.get("name").and_then(Value::as_str).unwrap_or("tool");
                        let input = object
                            .get("input")
                            .map(pretty_json)
                            .unwrap_or_else(|| "{}".to_string());
                        text_parts.push(format!("**Tool call: {name}**\n```json\n{input}\n```"));
                    }
                    "tool_result" => {
                        tool_results += 1;
                        let result = flatten_tool_result_with_assets(
                            object.get("content"),
                            &mut assets,
                            &mut prepared_contents,
                        );
                        if !result.trim().is_empty() {
                            text_parts.push(format!("```text\n{result}\n```"));
                        }
                    }
                    "image" | "document" => {
                        if let Some((asset, prepared)) = image_block_asset(object) {
                            let idx = assets.len();
                            assets.push(asset);
                            if let Some(prepared) = prepared {
                                prepared_contents.push((idx, prepared));
                            }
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
        _ => {}
    }

    RenderedContent {
        text: text_parts.join("\n\n"),
        thinking: if thinking_parts.is_empty() {
            None
        } else {
            Some(thinking_parts.join("\n\n"))
        },
        only_tool_results: block_count > 0 && tool_results == block_count,
        assets,
        prepared_contents,
    }
}

fn flatten_tool_result_with_assets(
    value: Option<&Value>,
    assets: &mut Vec<IngestAssetRef>,
    prepared_contents: &mut Vec<(usize, PreparedAssetContent)>,
) -> String {
    let Some(value) = value else {
        return String::new();
    };
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => {
            let mut parts = Vec::new();
            for item in items {
                if let Some(obj) = item.as_object() {
                    if matches!(
                        obj.get("type").and_then(Value::as_str),
                        Some("image" | "document")
                    ) {
                        if let Some((asset, prep)) = image_block_asset(obj) {
                            let idx = assets.len();
                            assets.push(asset);
                            if let Some(prep) = prep {
                                prepared_contents.push((idx, prep));
                            }
                            continue;
                        }
                    }
                }
                let text = flatten_tool_result(item);
                if !text.trim().is_empty() {
                    parts.push(text);
                }
            }
            parts.join("\n\n")
        }
        other => flatten_tool_result(other),
    }
}

fn flatten_tool_result(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(flatten_tool_result)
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

fn image_block_asset(
    block: &Map<String, Value>,
) -> Option<(IngestAssetRef, Option<PreparedAssetContent>)> {
    let source = block.get("source").and_then(Value::as_object);
    let media_type = source
        .and_then(|source| source.get("media_type"))
        .and_then(Value::as_str)
        .unwrap_or("image/png")
        .to_string();

    let mut prepared = None;
    if let Some(source) = source {
        match source.get("type").and_then(Value::as_str) {
            Some("base64") => {
                if let Some(data) = source.get("data").and_then(Value::as_str) {
                    if let Some(bytes) = decode_base64(data) {
                        if bytes.len() <= MAX_BASE64_IMAGE_BYTES {
                            prepared = Some(PreparedAssetContent::Bytes {
                                bytes,
                                mime_type: Some(media_type.clone()),
                            });
                        }
                    }
                }
            }
            Some("url") => {
                if let Some(url) = source
                    .get("url")
                    .and_then(Value::as_str)
                    .filter(|url| url.starts_with("http://") || url.starts_with("https://"))
                {
                    return Some((
                        IngestAssetRef {
                            external_asset_id: None,
                            asset_type: AssetType::Image,
                            mime_type: media_type,
                            original_filename: None,
                            source_url: Some(url.to_string()),
                            inline_text_content: None,
                            sha256: None,
                        },
                        None,
                    ));
                }
            }
            _ => {}
        }
    }

    // Never emit an unresolvable asset ref when base64 decoding failed.
    prepared.as_ref()?;

    Some((
        IngestAssetRef {
            external_asset_id: Some(format!(
                "claude-code-image-{}",
                crate::util::sha256_hex(
                    source
                        .and_then(|source| source.get("data").and_then(Value::as_str))
                        .unwrap_or_default()
                        .as_bytes(),
                )
            )),
            asset_type: AssetType::Image,
            mime_type: media_type,
            original_filename: None,
            source_url: None,
            inline_text_content: None,
            sha256: None,
        },
        prepared,
    ))
}

fn pretty_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}
