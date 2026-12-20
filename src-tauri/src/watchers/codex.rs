//! Codex CLI rollout adapter (`~/.codex/sessions/**/rollout-*.jsonl`).
//!
//! Codex appends one JSON object per line with a `type` discriminator:
//!
//! ```text
//! {"timestamp":"...","type":"session_meta","payload":{...}}
//! {"timestamp":"...","type":"turn_context","payload":{...}}
//! {"timestamp":"...","type":"response_item","payload":{...}}
//! {"timestamp":"...","type":"event_msg","payload":{...}}
//! ```
//!
//! Messages, reasoning summaries and tool calls are `response_item` payloads
//! (`message`, `reasoning`, `function_call`, `function_call_output`,
//! `local_shell_call`, `image_generation_call`, ...). The log is linear, so each
//! message points at the previous one, preserving the reading order. Older
//! rollouts that only recorded `event_msg` user/agent messages are supported as
//! a fallback.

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
use crate::util::{decode_base64, now_millis, parse_rfc3339_millis, sha256_hex, truncate_title};
use crate::vault::Vault;

use super::AdapterScan;

const MAX_SESSION_FILE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_BASE64_ASSET_BYTES: usize = 32 * 1024 * 1024;
const MAX_TOOL_TEXT_CHARS: usize = 100_000;
const MAX_SCAN_DEPTH: usize = 6;

/// Whether a path is a Codex rollout log under the watched sessions root.
pub fn is_relevant(root: &Path, path: &Path) -> bool {
    path.starts_with(root)
        && path.extension().and_then(|extension| extension.to_str()) == Some("jsonl")
}

/// Scan every rollout log under the sessions root.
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
        .map(|entry| entry.path().to_path_buf())
        .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("jsonl"))
        .collect();
    if let Some(archived) = root.parent().map(|parent| parent.join("archived_sessions")) {
        if archived.is_dir() && archived != root {
            files.extend(
                WalkDir::new(&archived)
                    .min_depth(1)
                    .max_depth(MAX_SCAN_DEPTH)
                    .into_iter()
                    .flatten()
                    .filter(|entry| entry.file_type().is_file())
                    .map(|entry| entry.path().to_path_buf())
                    .filter(|path| {
                        path.extension().and_then(|value| value.to_str()) == Some("jsonl")
                    }),
            );
        }
    }
    files.sort();
    files.dedup();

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

/// Ingest one Codex rollout log, returning `(conversations, messages)`.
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

struct MessageDraft {
    id: String,
    role: MessageRole,
    content: String,
    thinking: Option<String>,
    model: Option<String>,
    created_at: i64,
    assets: Vec<IngestAssetRef>,
    prepared: Vec<(usize, PreparedAssetContent)>,
}

struct SessionBuilder {
    session_id: Option<String>,
    cwd: Option<String>,
    model: Option<String>,
    originator: Option<String>,
    cli_version: Option<String>,
    session_started_at: Option<i64>,
    messages: Vec<MessageDraft>,
    /// `event_msg` messages, used only if a rollout has no `response_item`s.
    event_messages: Vec<MessageDraft>,
    pending_primary_thinking: Vec<String>,
    pending_fallback_thinking: Vec<String>,
    seen_primary_ids: HashSet<String>,
    seen_fallback_ids: HashSet<String>,
    line_index: usize,
    file_stem: String,
}

impl SessionBuilder {
    fn new(file_stem: String) -> Self {
        Self {
            session_id: None,
            cwd: None,
            model: None,
            originator: None,
            cli_version: None,
            session_started_at: None,
            messages: Vec::new(),
            event_messages: Vec::new(),
            pending_primary_thinking: Vec::new(),
            pending_fallback_thinking: Vec::new(),
            seen_primary_ids: HashSet::new(),
            seen_fallback_ids: HashSet::new(),
            line_index: 0,
            file_stem,
        }
    }

    fn stable_id(
        &self,
        role: MessageRole,
        created_at: i64,
        content: &str,
        explicit_id: Option<&str>,
    ) -> String {
        let prefix = self
            .session_id
            .as_deref()
            .filter(|value| !value.is_empty())
            .unwrap_or(&self.file_stem);
        if let Some(id) = explicit_id.map(str::trim).filter(|value| !value.is_empty()) {
            return format!("{prefix}:{id}");
        }
        let digest = sha256_hex(format!("{}:{created_at}:{content}", role.as_str()).as_bytes());
        format!("{prefix}:h-{}", &digest[..16])
    }

    fn push(
        &mut self,
        target: Target,
        role: MessageRole,
        content: String,
        created_at: i64,
        assets: Vec<IngestAssetRef>,
        prepared: Vec<(usize, PreparedAssetContent)>,
    ) {
        self.push_with_id(target, role, content, created_at, assets, prepared, None);
    }

    #[allow(clippy::too_many_arguments)]
    fn push_with_id(
        &mut self,
        target: Target,
        role: MessageRole,
        content: String,
        created_at: i64,
        assets: Vec<IngestAssetRef>,
        prepared: Vec<(usize, PreparedAssetContent)>,
        explicit_id: Option<String>,
    ) {
        if content.trim().is_empty() && assets.is_empty() {
            return;
        }
        let thinking = self.take_thinking(target, role);
        let id = self.stable_id(role, created_at, &content, explicit_id.as_deref());
        let draft = MessageDraft {
            id,
            role,
            content,
            thinking,
            model: self.model.clone(),
            created_at,
            assets,
            prepared,
        };
        let seen = match target {
            Target::Primary => &mut self.seen_primary_ids,
            Target::Fallback => &mut self.seen_fallback_ids,
        };
        if !seen.insert(draft.id.clone()) {
            return;
        }
        match target {
            Target::Primary => self.messages.push(draft),
            Target::Fallback => self.event_messages.push(draft),
        }
    }

    /// Reasoning summaries describe the next assistant answer; keep them
    /// pending across interleaved tool calls.
    fn take_thinking(&mut self, target: Target, role: MessageRole) -> Option<String> {
        if role != MessageRole::Assistant {
            return None;
        }
        let pending = match target {
            Target::Primary => &mut self.pending_primary_thinking,
            Target::Fallback => &mut self.pending_fallback_thinking,
        };
        if pending.is_empty() {
            return None;
        }
        Some(std::mem::take(pending).join("\n\n"))
    }

    fn visit_line(&mut self, object: &Map<String, Value>) {
        self.line_index += 1;
        let line_type = object
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let created_at = object
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_millis)
            .unwrap_or(0);
        let Some(payload) = object.get("payload").and_then(Value::as_object) else {
            return;
        };

        match line_type {
            "session_meta" => self.absorb_session_meta(payload, created_at),
            "turn_context" => {
                if let Some(model) = non_empty_str(payload.get("model")) {
                    self.model = Some(model);
                }
                if let Some(cwd) = non_empty_str(payload.get("cwd")) {
                    self.cwd.get_or_insert(cwd);
                }
            }
            "response_item" => self.absorb_response_item(payload, created_at),
            "event_msg" => self.absorb_event_msg(payload, created_at),
            _ => {}
        }
    }

    fn absorb_session_meta(&mut self, payload: &Map<String, Value>, created_at: i64) {
        if let Some(id) =
            non_empty_str(payload.get("id")).or_else(|| non_empty_str(payload.get("session_id")))
        {
            self.session_id = Some(id);
        }
        if let Some(cwd) = non_empty_str(payload.get("cwd")) {
            self.cwd = Some(cwd);
        }
        if let Some(originator) = non_empty_str(payload.get("originator")) {
            self.originator = Some(originator);
        }
        if let Some(version) = non_empty_str(payload.get("cli_version")) {
            self.cli_version = Some(version);
        }
        let started_at = payload
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_millis)
            .filter(|value| *value > 0)
            .or(Some(created_at).filter(|value| *value > 0));
        if started_at.is_some() {
            self.session_started_at = started_at;
        }
    }

    fn absorb_response_item(&mut self, payload: &Map<String, Value>, created_at: i64) {
        let item_type = payload
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();

        match item_type {
            "message" => {
                let role = message_role(payload.get("role"));
                let rendered = render_content(payload.get("content"));
                // Codex records injected context (environment/instructions) as a
                // user message; keep it in the tree but de-emphasize it.
                let role = if role == MessageRole::User && is_injected_context(&rendered.text) {
                    MessageRole::System
                } else {
                    role
                };
                let explicit_id = non_empty_str(payload.get("id"));
                self.push_with_id(
                    Target::Primary,
                    role,
                    rendered.text,
                    created_at,
                    rendered.assets,
                    rendered.prepared,
                    explicit_id,
                );
            }
            "reasoning" => {
                let text = reasoning_text(payload);
                if !text.is_empty() {
                    self.pending_primary_thinking.push(text);
                }
            }
            "function_call" | "custom_tool_call" | "local_shell_call" | "web_search_call"
            | "tool_search_call" | "mcp_tool_call" => {
                let name =
                    non_empty_str(payload.get("name")).unwrap_or_else(|| item_type.to_string());
                let input = payload
                    .get("arguments")
                    .or_else(|| payload.get("action"))
                    .or_else(|| payload.get("query"))
                    .or_else(|| payload.get("input"))
                    .unwrap_or(&Value::Null);
                let rendered = pretty_json(input);
                let explicit_id = non_empty_str(payload.get("call_id"))
                    .or_else(|| non_empty_str(payload.get("id")));
                let content =
                    clamp_tool_text(format!("**Tool call: {name}**\n```json\n{rendered}\n```"));
                self.push_with_id(
                    Target::Primary,
                    MessageRole::Tool,
                    content,
                    created_at,
                    Vec::new(),
                    Vec::new(),
                    explicit_id.map(|id| format!("call-{id}")),
                );
            }
            "function_call_output" | "custom_tool_call_output" | "local_shell_call_output" => {
                let raw_output = payload.get("output").or_else(|| payload.get("content"));
                let mut output_assets = Vec::new();
                let mut output_prepared = Vec::new();
                let output = match raw_output {
                    Some(Value::Array(_)) => {
                        let rendered = render_content(raw_output);
                        output_assets = rendered.assets;
                        output_prepared = rendered.prepared;
                        rendered.text
                    }
                    Some(value) => flatten_output(value),
                    None => String::new(),
                };
                if output.trim().is_empty() && output_assets.is_empty() {
                    return;
                }
                let content = if output.trim().is_empty() {
                    String::new()
                } else {
                    clamp_tool_text(fence_text(&output))
                };
                let explicit_id = non_empty_str(payload.get("call_id"))
                    .or_else(|| non_empty_str(payload.get("id")))
                    .map(|id| format!("out-{id}"));
                self.push_with_id(
                    Target::Primary,
                    MessageRole::Tool,
                    content,
                    created_at,
                    output_assets,
                    output_prepared,
                    explicit_id,
                );
            }
            "image_generation_call" => {
                if let Some(result) = payload.get("result").and_then(Value::as_str) {
                    let decoded = if result.trim_start().starts_with("data:") {
                        crate::ingest::decode_data_url(result)
                            .map(|(b, m)| (b, m.unwrap_or_else(|| "image/png".to_string())))
                    } else {
                        decode_base64(result).map(|b| (b, "image/png".to_string()))
                    };
                    if let Some((bytes, mime_type)) = decoded {
                        if bytes.len() <= MAX_BASE64_ASSET_BYTES {
                            let asset = IngestAssetRef {
                                external_asset_id: Some(format!(
                                    "codex-image-{}",
                                    sha256_hex(&bytes)
                                )),
                                asset_type: AssetType::Image,
                                mime_type: mime_type.clone(),
                                original_filename: None,
                                source_url: None,
                                inline_text_content: None,
                                sha256: None,
                            };
                            let prepared = vec![(
                                0,
                                PreparedAssetContent::Bytes {
                                    bytes,
                                    mime_type: Some(mime_type),
                                },
                            )];
                            let explicit_id = non_empty_str(payload.get("id"));
                            self.push_with_id(
                                Target::Primary,
                                MessageRole::Assistant,
                                String::new(),
                                created_at,
                                vec![asset],
                                prepared,
                                explicit_id,
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn absorb_event_msg(&mut self, payload: &Map<String, Value>, created_at: i64) {
        let event_type = payload
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match event_type {
            "user_message" => {
                let text = non_empty_str(payload.get("message")).unwrap_or_default();
                let role = if is_injected_context(&text) {
                    MessageRole::System
                } else {
                    MessageRole::User
                };
                let mut assets = Vec::new();
                let mut prepared = Vec::new();
                for field in ["images", "local_images"] {
                    if let Some(items) = payload.get(field).and_then(Value::as_array) {
                        for item in items {
                            if let Some(raw) =
                                item.as_str().map(str::trim).filter(|s| !s.is_empty())
                            {
                                if raw.starts_with("data:") {
                                    if let Some((bytes, mime)) = crate::ingest::decode_data_url(raw)
                                    {
                                        let mime_type =
                                            mime.unwrap_or_else(|| "image/png".to_string());
                                        let idx = assets.len();
                                        prepared.push((
                                            idx,
                                            PreparedAssetContent::Bytes {
                                                bytes,
                                                mime_type: Some(mime_type.clone()),
                                            },
                                        ));
                                        assets.push(IngestAssetRef {
                                            external_asset_id: None,
                                            asset_type: AssetType::Image,
                                            mime_type,
                                            original_filename: None,
                                            source_url: None,
                                            inline_text_content: None,
                                            sha256: None,
                                        });
                                    }
                                } else if raw.starts_with("http://") || raw.starts_with("https://")
                                {
                                    assets.push(IngestAssetRef {
                                        external_asset_id: None,
                                        asset_type: AssetType::Image,
                                        mime_type: "image/png".to_string(),
                                        original_filename: None,
                                        source_url: Some(raw.to_string()),
                                        inline_text_content: None,
                                        sha256: None,
                                    });
                                } else if let Some((asset, prep)) =
                                    crate::watchers::common::local_file_asset(
                                        Path::new(raw),
                                        AssetType::Image,
                                    )
                                {
                                    let idx = assets.len();
                                    assets.push(asset);
                                    if let Some(prep) = prep {
                                        prepared.push((idx, prep));
                                    }
                                }
                            }
                        }
                    }
                }
                self.push(Target::Fallback, role, text, created_at, assets, prepared);
            }
            "agent_message" => {
                let text = non_empty_str(payload.get("message")).unwrap_or_default();
                self.push(
                    Target::Fallback,
                    MessageRole::Assistant,
                    text,
                    created_at,
                    Vec::new(),
                    Vec::new(),
                );
            }
            "agent_reasoning" => {
                if let Some(text) = non_empty_str(payload.get("text")) {
                    self.pending_fallback_thinking.push(text);
                }
            }
            _ => {}
        }
    }

    fn finish(
        self,
        root: &Path,
        path: &Path,
    ) -> Result<(IngestConversationPayload, Vec<PreparedAsset>)> {
        let (mut messages_source, mut leftover_thinking) = if !self.messages.is_empty() {
            (self.messages, self.pending_primary_thinking)
        } else {
            (self.event_messages, self.pending_fallback_thinking)
        };
        // Flush trailing reasoning traces if the turn ended on tool calls or aborted.
        if !leftover_thinking.is_empty() {
            let leftover = std::mem::take(&mut leftover_thinking).join("\n\n");
            if let Some(last) = messages_source.last_mut() {
                last.thinking = Some(match last.thinking.take() {
                    Some(existing) if !existing.trim().is_empty() => {
                        format!("{existing}\n\n{leftover}")
                    }
                    _ => leftover,
                });
            }
        }
        if messages_source.is_empty() {
            return Err(ChatistoryError::InvalidPayload(format!(
                "Codex rollout {} has no messages",
                path.display()
            )));
        }

        let session_id = self.session_id.unwrap_or_else(|| {
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("codex-session")
                .to_string()
        });

        let mut created_at: Option<i64> = self.session_started_at.filter(|value| *value > 0);
        let mut updated_at = 0i64;
        let mut prepared_assets = Vec::new();
        let mut messages = Vec::with_capacity(messages_source.len());
        let mut previous_id: Option<String> = None;

        for (message_index, draft) in messages_source.into_iter().enumerate() {
            if draft.created_at > 0 {
                created_at = Some(
                    created_at.map_or(draft.created_at, |current| current.min(draft.created_at)),
                );
                updated_at = updated_at.max(draft.created_at);
            }
            for (asset_index, content) in draft.prepared {
                prepared_assets.push(PreparedAsset {
                    message_index,
                    asset_index,
                    content,
                });
            }
            messages.push(IngestMessage {
                external_message_id: draft.id.clone(),
                external_parent_id: previous_id.clone(),
                role: draft.role,
                content_markdown: draft.content,
                thinking_markdown: draft.thinking,
                model_slug: draft.model.or_else(|| self.model.clone()),
                created_at: draft.created_at,
                assets: draft.assets,
                raw_payload_json: None,
            });
            previous_id = Some(draft.id);
        }

        let created_at = created_at.unwrap_or_else(now_millis);
        let updated_at = updated_at.max(created_at);

        let mut title = messages
            .iter()
            .find(|message| {
                message.role == MessageRole::User && !message.content_markdown.trim().is_empty()
            })
            .map(|message| truncate_title(&message.content_markdown, 80))
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| format!("Codex session {session_id}"));

        if title.trim().is_empty() {
            title = format!("Codex session {session_id}");
        }

        let project = path
            .strip_prefix(root)
            .ok()
            .and_then(|relative| relative.parent())
            .map(|parent| parent.display().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_default();

        let mut metadata = Map::new();
        metadata.insert("origin".to_string(), Value::String("codex".to_string()));
        metadata.insert("session_id".to_string(), Value::String(session_id.clone()));
        if !project.is_empty() {
            metadata.insert("rollout_directory".to_string(), Value::String(project));
        }
        if let Some(originator) = self.originator {
            metadata.insert("originator".to_string(), Value::String(originator));
        }
        if let Some(version) = self.cli_version {
            metadata.insert("cli_version".to_string(), Value::String(version));
        }

        Ok((
            IngestConversationPayload {
                schema_version: 1,
                platform: Platform::Codex,
                source_type: SourceType::DesktopWatcher,
                external_id: session_id,
                title,
                model_slug: self.model,
                workspace_path: self.cwd,
                created_at,
                updated_at,
                metadata,
                messages,
                replace_messages: false,
            },
            prepared_assets,
        ))
    }
}

/// Normalize one rollout log into the canonical payload.
pub fn build_payload(
    root: &Path,
    path: &Path,
) -> Result<(IngestConversationPayload, Vec<PreparedAsset>)> {
    let metadata = fs::metadata(path).map_err(|error| ChatistoryError::io(path, error))?;
    if metadata.len() > MAX_SESSION_FILE_BYTES {
        return Err(ChatistoryError::InvalidPayload(format!(
            "rollout {} is {} bytes, above the {} byte limit",
            path.display(),
            metadata.len(),
            MAX_SESSION_FILE_BYTES
        )));
    }
    let contents = fs::read_to_string(path).map_err(|error| ChatistoryError::io(path, error))?;

    let file_stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("codex-rollout")
        .to_string();

    let mut builder = SessionBuilder::new(file_stem);
    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            // A partially written trailing line must not discard the session.
            continue;
        };
        let Some(object) = value.as_object() else {
            continue;
        };
        builder.visit_line(object);
    }

    builder.finish(root, path)
}

#[derive(Clone, Copy)]
enum Target {
    Primary,
    Fallback,
}

fn non_empty_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn message_role(value: Option<&Value>) -> MessageRole {
    match value.and_then(Value::as_str).unwrap_or_default() {
        "user" => MessageRole::User,
        "assistant" => MessageRole::Assistant,
        "system" | "developer" => MessageRole::System,
        "tool" => MessageRole::Tool,
        _ => MessageRole::Assistant,
    }
}

fn is_injected_context(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with("<environment_context")
        || trimmed.starts_with("<user_instructions")
        || trimmed.starts_with("<permissions")
        || trimmed.starts_with("<AGENTS.md")
        || trimmed.starts_with("# AGENTS.md instructions")
        || trimmed.starts_with("<INSTRUCTIONS")
        || trimmed.starts_with("<turn_aborted>")
}

struct RenderedContent {
    text: String,
    assets: Vec<IngestAssetRef>,
    prepared: Vec<(usize, PreparedAssetContent)>,
}

fn render_content(content: Option<&Value>) -> RenderedContent {
    let mut text_parts = Vec::new();
    let mut assets = Vec::new();
    let mut prepared = Vec::new();

    let blocks: Vec<&Value> = match content {
        Some(Value::Array(items)) => items.iter().collect(),
        _ => Vec::new(),
    };

    if let Some(Value::String(text)) = content {
        if !text.trim().is_empty() {
            text_parts.push(text.clone());
        }
    }

    for block in blocks {
        match block {
            Value::String(text) => {
                if !text.trim().is_empty() {
                    text_parts.push(text.clone());
                }
            }
            Value::Object(object) => {
                let block_type = object.get("type").and_then(Value::as_str).unwrap_or("text");
                match block_type {
                    "input_text" | "output_text" | "text" => {
                        if let Some(text) = object.get("text").and_then(Value::as_str) {
                            if !text.trim().is_empty() {
                                text_parts.push(text.to_string());
                            }
                        }
                    }
                    "input_image" => {
                        if let Some(asset) = media_asset(
                            object,
                            "image_url",
                            AssetType::Image,
                            "image/png",
                            &mut prepared,
                            assets.len(),
                        ) {
                            assets.push(asset);
                        }
                    }
                    "input_audio" => {
                        if let Some(asset) = media_asset(
                            object,
                            "audio_url",
                            AssetType::Audio,
                            "audio/mpeg",
                            &mut prepared,
                            assets.len(),
                        ) {
                            assets.push(asset);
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
            _ => {}
        }
    }

    RenderedContent {
        text: text_parts.join("\n\n").trim().to_string(),
        assets,
        prepared,
    }
}

/// Convert an inline `data:` URL or an absolute URL into an asset reference.
fn media_asset(
    block: &Map<String, Value>,
    url_field: &str,
    asset_type: AssetType,
    fallback_mime: &str,
    prepared: &mut Vec<(usize, PreparedAssetContent)>,
    asset_index: usize,
) -> Option<IngestAssetRef> {
    let raw_url = non_empty_str(block.get(url_field));
    let file_id = non_empty_str(block.get("file_id"));

    if let Some(url) = raw_url {
        if let Some(rest) = url.strip_prefix("data:") {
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
            if bytes.len() > MAX_BASE64_ASSET_BYTES {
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
        if url.starts_with("http://") || url.starts_with("https://") {
            return Some(IngestAssetRef {
                external_asset_id: None,
                asset_type,
                mime_type: fallback_mime.to_string(),
                original_filename: None,
                source_url: Some(url),
                inline_text_content: None,
                sha256: None,
            });
        }
    }

    file_id.map(|id| IngestAssetRef {
        external_asset_id: Some(id),
        asset_type,
        mime_type: fallback_mime.to_string(),
        original_filename: None,
        source_url: None,
        inline_text_content: None,
        sha256: None,
    })
}

fn reasoning_text(payload: &Map<String, Value>) -> String {
    let mut parts = Vec::new();
    for summarised in payload
        .get("summary")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(text) = summarised.get("text").and_then(Value::as_str) {
            if !text.trim().is_empty() {
                parts.push(text.trim().to_string());
            }
        }
    }
    for item in payload
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(text) = item.get("text").and_then(Value::as_str) {
            let text = text.trim();
            if !text.is_empty() && !parts.iter().any(|existing| existing == text) {
                parts.push(text.to_string());
            }
        }
    }
    parts.join("\n\n")
}

fn flatten_output(value: &Value) -> String {
    match value {
        Value::String(text) => {
            // Codex serializes some tool results as a JSON string
            // (`{"output": "...", "metadata": {...}}`); unwrap the payload.
            let trimmed = text.trim();
            if trimmed.starts_with('{') {
                if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
                    if let Some(inner) = parsed.get("output") {
                        if inner.as_str().is_some() {
                            return flatten_output(inner);
                        }
                    }
                }
            }
            text.clone()
        }
        Value::Array(items) => items
            .iter()
            .map(flatten_output)
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        Value::Object(object) => object
            .get("output")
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

fn clamp_tool_text(text: String) -> String {
    if text.chars().count() <= MAX_TOOL_TEXT_CHARS {
        return text;
    }
    let mut truncated: String = text.chars().take(MAX_TOOL_TEXT_CHARS).collect();
    truncated.push_str("\n… (truncated)");
    truncated
}

fn pretty_json(value: &Value) -> String {
    match value {
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(parsed) => serde_json::to_string_pretty(&parsed)
                .unwrap_or_else(|_| serde_json::to_string(&parsed).unwrap_or_default()),
            Err(_) => text.clone(),
        },
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_rollout_paths() {
        let root = Path::new("/home/me/.codex/sessions");
        assert!(is_relevant(
            root,
            Path::new("/home/me/.codex/sessions/2026/01/02/rollout-1.jsonl")
        ));
        assert!(!is_relevant(
            root,
            Path::new("/home/me/.codex/sessions/2026/01/02/rollout-1.json")
        ));
        assert!(!is_relevant(
            root,
            Path::new("/home/me/other/rollout-1.jsonl")
        ));
    }

    #[test]
    fn injected_context_is_detected() {
        assert!(is_injected_context(
            "<environment_context>\ncwd\n</environment_context>"
        ));
        assert!(is_injected_context(
            "<user_instructions>x</user_instructions>"
        ));
        assert!(!is_injected_context("Why does the build fail?"));
    }

    #[test]
    fn tool_outputs_are_fenced_once() {
        assert_eq!(fence_text("error: nope"), "```text\nerror: nope\n```");
        assert_eq!(fence_text("```text\nok\n```"), "```text\nok\n```");
    }
}
