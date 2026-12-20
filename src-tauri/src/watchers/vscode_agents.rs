//! VS Code AI agent task adapter (Cline, Roo Code, Kilo Code).
//!
//! These extensions share the same on-disk task layout:
//!
//! ```text
//! <editor>/User/globalStorage/<extension-id>/tasks/<task-id>/
//!   api_conversation_history.json   # Anthropic-style messages
//!   ui_messages.json                # UI events (older tasks only)
//!   task_metadata.json              # model + environment history
//! ```
//!
//! The adapter watches every editor's `globalStorage` directory (stable VS Code,
//! Insiders, VSCodium and Cursor) and maps the extension id to a platform:
//!
//! - `saoudrizwan.claude-dev` → `cline`
//! - `rooveterinaryinc.roo-cline` → `roo_code`
//! - `kilocode.kilo-code` → `kilo_code`
//!
//! Task folders are keyed by their id, so appending to a running task updates the
//! same conversation instead of duplicating it.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::error::{ChatistoryError, Result};
use crate::ingest::{
    persist_payload_assets, process_payload, AssetType, IngestAssetRef, IngestConversationPayload,
    IngestMessage, MessageRole, Platform, PreparedAsset, PreparedAssetContent, SourceType,
};
use crate::util::{decode_base64, now_millis, sha256_hex, truncate_title};
use crate::vault::Vault;

use super::AdapterScan;

const HISTORY_FILE: &str = "api_conversation_history.json";
const UI_MESSAGES_FILE: &str = "ui_messages.json";
const TASK_METADATA_FILE: &str = "task_metadata.json";
const MAX_TASK_BYTES: u64 = 128 * 1024 * 1024;
const MAX_INLINE_ASSET_BYTES: usize = 32 * 1024 * 1024;

/// Known extension ids, longest first so `…-nightly` matches before the base id.
const EXTENSIONS: [(&str, Platform); 3] = [
    ("saoudrizwan.claude-dev", Platform::Cline),
    ("rooveterinaryinc.roo-cline", Platform::RooCode),
    ("kilocode.kilo-code", Platform::KiloCode),
];

/// Platform for an extension id component, tolerating nightly/preview suffixes.
fn platform_for_component(component: &str) -> Option<Platform> {
    EXTENSIONS
        .iter()
        .find(|(id, _)| {
            component == *id
                || component
                    .strip_prefix(id)
                    .is_some_and(|rest| rest.starts_with('-'))
        })
        .map(|(_, platform)| *platform)
}

pub(crate) fn platform_for_path(path: &Path) -> Option<Platform> {
    path.ancestors()
        .filter_map(|ancestor| ancestor.file_name().and_then(|name| name.to_str()))
        .find_map(platform_for_component)
}

/// The task directory that owns a history file.
pub(crate) fn task_dir(path: &Path) -> Option<&Path> {
    let parent = path.parent()?;
    let parent_name = parent.file_name().and_then(|name| name.to_str())?;
    if parent_name == "tasks" {
        return None;
    }
    Some(parent)
}

fn is_task_file(name: &str) -> bool {
    name == HISTORY_FILE || name == UI_MESSAGES_FILE
}

/// Whether a path is a task history file under one of the watched editors.
pub fn is_relevant(root: &Path, path: &Path) -> bool {
    if !path.starts_with(root) {
        return false;
    }
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if !is_task_file(name) {
        return false;
    }
    platform_for_path(path).is_some()
}

pub fn scan_root(vault: &Vault, root: &Path) -> AdapterScan {
    let mut scan = AdapterScan::default();
    if !root.is_dir() {
        return scan;
    }

    for dir in task_dirs(root, None) {
        match ingest_task(vault, &dir) {
            Ok(Some((conversations, messages))) => {
                scan.conversations += conversations;
                scan.messages += messages;
            }
            Ok(None) => {}
            Err(error) => scan.record_error(format!("{}: {error}", dir.display())),
        }
    }

    scan
}

/// Task folders for the supported editor extensions under a `globalStorage`
/// root, an extension directory, or a `tasks` directory. Only known extension
/// directories are visited so unrelated editor state is never walked, and an
/// optional `platform` filter restricts the result to a single agent when bulk
/// importing.
pub fn task_dirs(root: &Path, platform: Option<Platform>) -> Vec<PathBuf> {
    let mut directories = Vec::new();
    if !root.is_dir() {
        return directories;
    }

    let folder = root.file_name().and_then(|name| name.to_str());
    if let Some(folder) = folder {
        // `<extension>` directory: its tasks live in `<extension>/tasks`.
        if let Some(found) = platform_for_component(folder) {
            if platform.map_or(true, |expected| expected == found) {
                collect_task_children(&root.join("tasks"), &mut directories);
            }
            directories.sort();
            return directories;
        }

        // `<extension>/tasks` directory: resolve the platform from the parent.
        if folder == "tasks" {
            let found = platform_for_path(root);
            let allowed = found.map_or(true, |found| {
                platform.map_or(true, |expected| expected == found)
            });
            if allowed {
                collect_task_children(root, &mut directories);
            }
            directories.sort();
            return directories;
        }
    }

    // `globalStorage`: one sub-directory per installed extension.
    let Ok(entries) = fs::read_dir(root) else {
        return directories;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|file_type| file_type.is_dir()) {
            continue;
        }
        let folder = entry.file_name();
        let Some(folder) = folder.to_str() else {
            continue;
        };
        let Some(folder_platform) = platform_for_component(folder) else {
            continue;
        };
        if platform.is_some_and(|expected| expected != folder_platform) {
            continue;
        }
        collect_task_children(&entry.path().join("tasks"), &mut directories);
    }

    directories.sort();
    directories
}

fn collect_task_children(tasks: &Path, directories: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(tasks) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|file_type| file_type.is_dir()) {
            continue;
        }
        let directory = entry.path();
        // `ui_messages.json` alone only appears on older tasks, so a task with
        // just that file is still importable.
        if directory.join(HISTORY_FILE).is_file() || directory.join(UI_MESSAGES_FILE).is_file() {
            directories.push(directory);
        }
    }
}

pub fn ingest_file(vault: &Vault, root: &Path, path: &Path) -> Result<(u64, u64)> {
    if !path.starts_with(root) {
        return Err(ChatistoryError::InvalidPayload(format!(
            "{} is outside the watched root",
            path.display()
        )));
    }
    let Some(dir) = task_dir(path) else {
        return Ok((0, 0));
    };
    Ok(ingest_task(vault, dir)?.unwrap_or((0, 0)))
}

fn ingest_task(vault: &Vault, dir: &Path) -> Result<Option<(u64, u64)>> {
    let Some((payload, prepared)) = build_task(dir)? else {
        return Ok(None);
    };
    let outcome = process_payload(vault.db(), &payload)?;
    if !prepared.is_empty() {
        persist_payload_assets(vault, &payload, &prepared)?;
    }
    Ok(Some((
        1,
        (outcome.inserted_messages + outcome.updated_messages) as u64,
    )))
}

/// Normalize one task folder. Returns `None` for empty or unrecognized tasks.
pub fn build_task(dir: &Path) -> Result<Option<(IngestConversationPayload, Vec<PreparedAsset>)>> {
    let platform = platform_for_path(dir).ok_or_else(|| {
        ChatistoryError::InvalidPayload(format!(
            "{} is not inside a supported editor extension",
            dir.display()
        ))
    })?;
    build_task_with_platform(dir, platform)
}

/// Normalize one task folder using an explicit platform (supports standalone
/// copied task directories during bulk import).
pub fn build_task_with_platform(
    dir: &Path,
    platform: Platform,
) -> Result<Option<(IngestConversationPayload, Vec<PreparedAsset>)>> {
    let task_id = dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("task")
        .to_string();
    let metadata_file = dir.join(TASK_METADATA_FILE);

    let mut messages: Vec<IngestMessage> = Vec::new();
    let mut prepared = Vec::new();
    let mut model: Option<String> = None;
    let mut workspace: Option<String> = None;

    if let Some(object) = read_json_object(&metadata_file) {
        model = object
            .get("model_usage")
            .and_then(|usage| match usage {
                Value::Object(map) => map.keys().next().cloned(),
                Value::Array(items) => items.iter().find_map(|item| {
                    item.get("model_id")
                        .or_else(|| item.get("modelId"))
                        .or_else(|| item.get("model"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                }),
                _ => None,
            })
            .filter(|key| !key.trim().is_empty());
        workspace = object
            .get("environment_history")
            .and_then(Value::as_array)
            .and_then(|history| history.last())
            .and_then(|entry| entry.get("cwd"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
    }

    let history_file = dir.join(HISTORY_FILE);
    if history_file.is_file() {
        collect_from_api_history(&history_file, &task_id, &mut messages, &mut prepared)?;
    }

    if messages.is_empty() {
        let ui_file = dir.join(UI_MESSAGES_FILE);
        if ui_file.is_file() {
            collect_from_ui_messages(&ui_file, &task_id, &mut messages)?;
        }
    }

    if messages.is_empty() {
        return Ok(None);
    }

    // Link messages sequentially; these task logs are linear.
    let mut previous: Option<String> = None;
    for message in &mut messages {
        message.external_parent_id = previous.clone();
        previous = Some(message.external_message_id.clone());
    }

    let fallback_time = dir
        .metadata()
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or_else(now_millis);
    let created_at = task_timestamp(&task_id).unwrap_or(fallback_time);
    let updated_at = messages
        .iter()
        .map(|message| message.created_at)
        .max()
        .filter(|value| *value > 0)
        .unwrap_or(created_at)
        .max(created_at);

    let title = messages
        .iter()
        .find(|message| {
            message.role == MessageRole::User && !message.content_markdown.trim().is_empty()
        })
        .map(|message| truncate_title(&message.content_markdown, 80))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| format!("{} task {task_id}", platform_label(platform)));

    let mut metadata = Map::new();
    metadata.insert(
        "origin".to_string(),
        Value::String("vscode_agent".to_string()),
    );
    metadata.insert("task_id".to_string(), Value::String(task_id.clone()));

    Ok(Some((
        IngestConversationPayload {
            schema_version: 1,
            platform,
            source_type: SourceType::DesktopWatcher,
            external_id: task_id,
            title,
            model_slug: model,
            workspace_path: workspace,
            created_at,
            updated_at,
            metadata,
            messages,
            replace_messages: false,
        },
        prepared,
    )))
}

fn platform_label(platform: Platform) -> &'static str {
    match platform {
        Platform::RooCode => "Roo Code",
        Platform::KiloCode => "Kilo Code",
        _ => "Cline",
    }
}

/// Newer task ids are Unix epoch milliseconds; older ones are UUIDs.
fn task_timestamp(task_id: &str) -> Option<i64> {
    let value: i64 = task_id.parse().ok()?;
    // 2001-09-09 .. 2286-11-20 in milliseconds.
    (1_000_000_000_000..=10_000_000_000_000)
        .contains(&value)
        .then_some(value)
}

fn read_json_object(path: &Path) -> Option<Map<String, Value>> {
    let metadata = fs::metadata(path).ok()?;
    if metadata.len() > MAX_TASK_BYTES {
        return None;
    }
    let contents = fs::read_to_string(path).ok()?;
    serde_json::from_str::<Value>(&contents)
        .ok()?
        .as_object()
        .cloned()
}

fn read_json_array(path: &Path) -> Result<Vec<Value>> {
    let metadata = fs::metadata(path).map_err(|error| ChatistoryError::io(path, error))?;
    if metadata.len() > MAX_TASK_BYTES {
        return Err(ChatistoryError::InvalidPayload(format!(
            "{} is {} bytes, above the {} byte limit",
            path.display(),
            metadata.len(),
            MAX_TASK_BYTES
        )));
    }
    let contents = fs::read_to_string(path).map_err(|error| ChatistoryError::io(path, error))?;
    let value: Value = serde_json::from_str(&contents)?;
    Ok(value.as_array().cloned().unwrap_or_default())
}

fn collect_from_api_history(
    path: &Path,
    task_id: &str,
    messages: &mut Vec<IngestMessage>,
    prepared: &mut Vec<PreparedAsset>,
) -> Result<()> {
    let items = read_json_array(path)?;
    for (index, item) in items.iter().enumerate() {
        let Some(object) = item.as_object() else {
            continue;
        };
        let role = match object.get("role").and_then(Value::as_str).unwrap_or("user") {
            "assistant" => MessageRole::Assistant,
            "system" => MessageRole::System,
            "tool" => MessageRole::Tool,
            _ => MessageRole::User,
        };
        let rendered = render_blocks(object.get("content"), &format!("{task_id}:msg-{index}"));
        if rendered.text.trim().is_empty()
            && rendered.thinking.is_none()
            && rendered.assets.is_empty()
        {
            continue;
        }
        for (asset_index, content) in rendered.prepared {
            prepared.push(PreparedAsset {
                message_index: messages.len(),
                asset_index,
                content,
            });
        }
        let created_at = object
            .get("ts")
            .or_else(|| object.get("timestamp"))
            .and_then(Value::as_i64)
            .filter(|value| *value > 0)
            .unwrap_or(0);
        messages.push(IngestMessage {
            external_message_id: format!("{task_id}:msg-{index}"),
            external_parent_id: None,
            role,
            content_markdown: rendered.text,
            thinking_markdown: rendered.thinking,
            model_slug: None,
            created_at,
            assets: rendered.assets,
            raw_payload_json: None,
        });
    }
    Ok(())
}

/// Fallback for very old tasks that only recorded UI events.
fn collect_from_ui_messages(
    path: &Path,
    task_id: &str,
    messages: &mut Vec<IngestMessage>,
) -> Result<()> {
    let items = read_json_array(path)?;
    let mut seen: HashSet<String> = HashSet::new();
    for (index, item) in items.iter().enumerate() {
        let Some(object) = item.as_object() else {
            continue;
        };
        let kind = object
            .get("say")
            .or_else(|| object.get("ask"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let role = match kind {
            "task" | "user_feedback" => MessageRole::User,
            "text" | "completion_result" | "reasoning" => MessageRole::Assistant,
            "tool" => MessageRole::Tool,
            _ => continue,
        };
        let Some(text) = object
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
        else {
            continue;
        };
        let id = format!("{task_id}:msg-{index}");
        if !seen.insert(id.clone()) {
            continue;
        }
        let (content_markdown, thinking_markdown) = if kind == "reasoning" {
            (String::new(), Some(text.to_string()))
        } else {
            (text.to_string(), None)
        };
        messages.push(IngestMessage {
            external_message_id: id,
            external_parent_id: None,
            role,
            content_markdown,
            thinking_markdown,
            model_slug: None,
            created_at: object
                .get("ts")
                .and_then(Value::as_i64)
                .filter(|value| *value > 0)
                .unwrap_or(0),
            assets: Vec::new(),
            raw_payload_json: None,
        });
    }
    Ok(())
}

struct RenderedBlocks {
    text: String,
    thinking: Option<String>,
    assets: Vec<IngestAssetRef>,
    prepared: Vec<(usize, PreparedAssetContent)>,
}

fn render_blocks(content: Option<&Value>, message_id: &str) -> RenderedBlocks {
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
                let Some(object) = block.as_object() else {
                    if let Some(text) = block.as_str() {
                        if !text.trim().is_empty() {
                            parts.push(text.to_string());
                        }
                    }
                    continue;
                };
                match object.get("type").and_then(Value::as_str).unwrap_or("text") {
                    "text" => {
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
                    "image" => {
                        if let Some((asset, prepared_content)) = image_asset(object, assets.len()) {
                            let idx = assets.len();
                            assets.push(asset);
                            if let Some(prepared_content) = prepared_content {
                                prepared.push((idx, prepared_content));
                            }
                        }
                    }
                    "tool_use" => {
                        let name = object.get("name").and_then(Value::as_str).unwrap_or("tool");
                        let input = object
                            .get("input")
                            .map(pretty_json)
                            .unwrap_or_else(|| "{}".to_string());
                        parts.push(format!("**Tool call: {name}**\n```json\n{input}\n```"));
                    }
                    "tool_result" => {
                        if let Some(Value::Array(items)) = object.get("content") {
                            let mut text_bits = Vec::new();
                            for item in items {
                                if let Some(obj) = item.as_object() {
                                    if obj.get("type").and_then(Value::as_str) == Some("image") {
                                        if let Some((asset, prep)) = image_asset(obj, assets.len())
                                        {
                                            let idx = assets.len();
                                            assets.push(asset);
                                            if let Some(prep) = prep {
                                                prepared.push((idx, prep));
                                            }
                                            continue;
                                        }
                                    }
                                }
                                let flat = flatten_tool_result(item);
                                if !flat.trim().is_empty() {
                                    text_bits.push(flat);
                                }
                            }
                            let output = text_bits.join("\n\n");
                            if !output.trim().is_empty() {
                                parts.push(fence_text(&output));
                            }
                        } else {
                            let output = object
                                .get("content")
                                .map(flatten_tool_result)
                                .unwrap_or_default();
                            if !output.trim().is_empty() {
                                parts.push(fence_text(&output));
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
        }
        _ => {}
    }

    let thinking = if thinking_parts.is_empty() {
        None
    } else {
        Some(thinking_parts.join("\n\n"))
    };

    if parts.is_empty() && thinking.is_none() && assets.is_empty() {
        return RenderedBlocks {
            text: String::new(),
            thinking: None,
            assets,
            prepared,
        };
    }

    let _ = message_id;
    RenderedBlocks {
        text: parts.join("\n\n").trim().to_string(),
        thinking,
        assets,
        prepared,
    }
}

fn image_asset(
    block: &Map<String, Value>,
    index: usize,
) -> Option<(IngestAssetRef, Option<PreparedAssetContent>)> {
    let source = block.get("source").and_then(Value::as_object);
    let media_type = source
        .and_then(|source| source.get("media_type"))
        .and_then(Value::as_str)
        .unwrap_or("image/png")
        .to_string();

    if let Some(source) = source {
        match source.get("type").and_then(Value::as_str) {
            Some("base64") => {
                let data = source.get("data").and_then(Value::as_str)?;
                let bytes = decode_base64(data)?;
                if bytes.len() > MAX_INLINE_ASSET_BYTES {
                    return None;
                }
                return Some((
                    IngestAssetRef {
                        external_asset_id: Some(format!(
                            "vscode-agent-image-{}",
                            &sha256_hex(data.as_bytes())[..16]
                        )),
                        asset_type: AssetType::Image,
                        mime_type: media_type.clone(),
                        original_filename: None,
                        source_url: None,
                        inline_text_content: None,
                        sha256: None,
                    },
                    Some(PreparedAssetContent::Bytes {
                        bytes,
                        mime_type: Some(media_type),
                    }),
                ));
            }
            Some("url") => {
                let url = source.get("url").and_then(Value::as_str)?;
                if !(url.starts_with("http://") || url.starts_with("https://")) {
                    return None;
                }
                return Some((
                    IngestAssetRef {
                        external_asset_id: None,
                        asset_type: AssetType::Image,
                        mime_type: media_type,
                        original_filename: Some(format!("vscode-agent-image-{index}")),
                        source_url: Some(url.to_string()),
                        inline_text_content: None,
                        sha256: None,
                    },
                    None,
                ));
            }
            _ => {}
        }
    }

    None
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

fn fence_text(text: &str) -> String {
    if text.trim_start().starts_with("```") {
        return text.to_string();
    }
    format!("```text\n{}\n```", text.trim_end())
}

fn pretty_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_extension_ids_and_nightlies() {
        assert_eq!(
            platform_for_component("saoudrizwan.claude-dev"),
            Some(Platform::Cline)
        );
        assert_eq!(
            platform_for_component("rooveterinaryinc.roo-cline"),
            Some(Platform::RooCode)
        );
        assert_eq!(
            platform_for_component("kilocode.kilo-code"),
            Some(Platform::KiloCode)
        );
        assert_eq!(
            platform_for_component("kilocode.kilo-code-nightly"),
            Some(Platform::KiloCode)
        );
        assert_eq!(platform_for_component("ms-python.python"), None);
    }

    #[test]
    fn resolves_task_directories() {
        let path = Path::new(
            "/Users/me/Library/Application Support/Code/User/globalStorage/saoudrizwan.claude-dev/tasks/1751234567890/api_conversation_history.json",
        );
        assert_eq!(platform_for_path(path), Some(Platform::Cline));
        assert_eq!(
            task_dir(path)
                .and_then(|dir| dir.file_name())
                .and_then(|name| name.to_str()),
            Some("1751234567890")
        );
    }

    #[test]
    fn parses_epoch_task_ids_only() {
        assert_eq!(task_timestamp("1751234567890"), Some(1_751_234_567_890));
        assert_eq!(task_timestamp("not-a-time"), None);
        assert_eq!(task_timestamp("42"), None);
    }

    #[test]
    fn requires_known_extension_for_relevance() {
        let root = Path::new("/Users/me/Library/Application Support/Code/User/globalStorage");
        let known = Path::new(
            "/Users/me/Library/Application Support/Code/User/globalStorage/kilocode.kilo-code/tasks/1/api_conversation_history.json",
        );
        let unknown = Path::new(
            "/Users/me/Library/Application Support/Code/User/globalStorage/ms-python.python/tasks/1/api_conversation_history.json",
        );
        assert!(is_relevant(root, known));
        assert!(!is_relevant(root, unknown));
    }
}
