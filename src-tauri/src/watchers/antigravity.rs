//! Antigravity (Gemini-family agent IDE) transcript adapter.
//!
//! Antigravity keeps plaintext step transcripts under
//! `~/.gemini/antigravity/brain/<conversation-id>/.system_generated/logs/transcript.jsonl`
//! and conversation metadata in `~/.gemini/antigravity/conversation_summaries.db`.
//! Each JSONL line is one agent step (`USER_INPUT`, `PLANNER_RESPONSE`,
//! `GENERIC`, `SYSTEM_MESSAGE`, `ERROR_MESSAGE`, `CHECKPOINT`) identified by
//! `step_index`. Conversation rewinds/edits append a new branch that restarts
//! at an earlier step index; parent links are reconstructed from the latest
//! message at the preceding step so branches are preserved instead of
//! flattened. `transcript_full.jsonl` is only read when `transcript.jsonl` is
//! absent so the same steps are not ingested twice.
//!
//! Messages are stored under `Platform::Gemini` with `origin: "antigravity"`
//! and desktop-generated image/media files are copied into the vault assets
//! directory.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::{Map, Value};
use walkdir::WalkDir;

use crate::error::{ChatistoryError, Result};
use crate::ingest::{
    persist_payload_assets, process_payload, AssetType, IngestAssetRef, IngestConversationPayload,
    IngestMessage, MessageRole, Platform, PreparedAsset, SourceType,
};
use crate::util::{now_millis, truncate_title};
use crate::vault::Vault;

use super::common::{
    local_file_asset, pretty_json, time_millis, time_millis_str, ReadOnlyDb, RenderedContent,
};
use super::AdapterScan;

const MAX_TRANSCRIPT_BYTES: u64 = 256 * 1024 * 1024;
const TRANSCRIPT_FILE: &str = "transcript.jsonl";
const TRANSCRIPT_FULL_FILE: &str = "transcript_full.jsonl";
const SUMMARIES_DB: &str = "conversation_summaries.db";

#[derive(Debug, Default, Clone)]
struct ConversationSummary {
    title: Option<String>,
    parent_conversation_id: Option<String>,
    agent_name: Option<String>,
    workspace_uris: Vec<String>,
    last_modified_time: Option<i64>,
    status: Option<String>,
}

fn brain_root(root: &Path) -> PathBuf {
    if root.file_name().and_then(|name| name.to_str()) == Some("brain") {
        root.to_path_buf()
    } else {
        root.join("brain")
    }
}

fn summaries_db_path(root: &Path) -> Option<PathBuf> {
    if root.file_name().and_then(|name| name.to_str()) == Some("brain") {
        return root
            .parent()
            .map(|parent| parent.join(SUMMARIES_DB))
            .filter(|path| path.is_file());
    }
    let direct = root.join(SUMMARIES_DB);
    if direct.is_file() {
        return Some(direct);
    }
    root.parent()
        .map(|parent| parent.join(SUMMARIES_DB))
        .filter(|path| path.is_file())
}

/// Resolve the conversation id when `path` is an Antigravity transcript file.
fn conversation_id_from_path(root: &Path, path: &Path) -> Option<String> {
    let brain = brain_root(root);
    let relative = path.strip_prefix(&brain).ok()?;
    let mut components = relative.components();
    let conversation_id = components.next()?.as_os_str().to_str()?;
    if conversation_id.is_empty() {
        return None;
    }
    if components.next()?.as_os_str().to_str()? != ".system_generated" {
        return None;
    }
    if components.next()?.as_os_str().to_str()? != "logs" {
        return None;
    }
    let file_name = components.next()?.as_os_str().to_str()?;
    if components.next().is_some() {
        return None;
    }
    match file_name {
        TRANSCRIPT_FILE => Some(conversation_id.to_string()),
        TRANSCRIPT_FULL_FILE => {
            // Avoid double-ingesting the expanded duplicate when the streamed
            // transcript exists next to it.
            let sibling = path.with_file_name(TRANSCRIPT_FILE);
            if sibling.is_file() {
                None
            } else {
                Some(conversation_id.to_string())
            }
        }
        _ => None,
    }
}

/// Whether `path` is an Antigravity transcript below the watched root.
pub fn is_relevant(root: &Path, path: &Path) -> bool {
    conversation_id_from_path(root, path).is_some()
}

fn query_summaries(conn: &Connection) -> rusqlite::Result<HashMap<String, ConversationSummary>> {
    let full = conn.prepare(
        "SELECT conversation_id,
                COALESCE(title, ''),
                COALESCE(parent_conversation_id, ''),
                COALESCE(agent_name, ''),
                COALESCE(workspace_uris, ''),
                COALESCE(CAST(last_modified_time AS TEXT), ''),
                COALESCE(CAST(status AS TEXT), '')
         FROM conversation_summaries",
    );
    let mut summaries = HashMap::new();
    if let Ok(mut statement) = full {
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
            ))
        })?;
        for row in rows {
            let (id, title, parent, agent, workspaces, modified, status) = row?;
            if id.trim().is_empty() {
                continue;
            }
            let workspace_uris = serde_json::from_str::<Vec<String>>(workspaces.trim())
                .unwrap_or_default()
                .into_iter()
                .filter(|uri| !uri.trim().is_empty())
                .collect();
            summaries.insert(
                id,
                ConversationSummary {
                    title: non_empty(title),
                    parent_conversation_id: non_empty(parent),
                    agent_name: non_empty(agent),
                    workspace_uris,
                    last_modified_time: time_millis_str(&modified),
                    status: non_empty(status),
                },
            );
        }
        return Ok(summaries);
    }

    // Older schema: only conversation_id and title.
    let mut statement =
        conn.prepare("SELECT conversation_id, COALESCE(title, '') FROM conversation_summaries")?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (id, title) = row?;
        if id.trim().is_empty() {
            continue;
        }
        summaries.insert(
            id,
            ConversationSummary {
                title: non_empty(title),
                ..ConversationSummary::default()
            },
        );
    }
    Ok(summaries)
}

fn non_empty(value: String) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn load_summaries(root: &Path) -> HashMap<String, ConversationSummary> {
    let Some(db_path) = summaries_db_path(root) else {
        return HashMap::new();
    };
    let Ok(db) = ReadOnlyDb::open(&db_path) else {
        return HashMap::new();
    };
    if !super::common::table_exists(&db.conn, "conversation_summaries") {
        return HashMap::new();
    }
    query_summaries(&db.conn).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Transcript rendering
// ---------------------------------------------------------------------------

fn hex_value(byte: u8) -> Option<u8> {
    Some(match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => return None,
    })
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
            {
                output.push((high << 4) | low);
                index += 3;
                continue;
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri
        .strip_prefix("file://localhost")
        .or_else(|| uri.strip_prefix("file://"))?;
    let decoded = percent_decode(rest);
    if decoded.trim().is_empty() {
        return None;
    }
    #[cfg(target_os = "windows")]
    let decoded = {
        let trimmed = decoded.strip_prefix('/').unwrap_or(&decoded);
        let bytes = trimmed.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'/' || bytes[2] == b'\\')
        {
            trimmed.to_string()
        } else {
            decoded
        }
    };
    Some(PathBuf::from(decoded))
}

fn extract_tag<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let rest = &text[start..];
    let end = rest.find(&close).unwrap_or(rest.len());
    Some(rest[..end].trim())
}

fn extract_user_request(text: &str) -> String {
    let trimmed = text.trim();
    if let Some(inner) = extract_tag(trimmed, "USER_REQUEST") {
        if !inner.is_empty() {
            return inner.to_string();
        }
    }
    trimmed.to_string()
}

fn clean_system_message(text: &str) -> String {
    let mut working = text.trim();
    // Antigravity wraps injected system context in a fixed explanatory
    // preamble followed by one or more `<SYSTEM_MESSAGE>` blocks.
    if working.starts_with("The following is a <SYSTEM_MESSAGE>") {
        if let Some(position) = working.find("pay attention to.") {
            working = working[position + "pay attention to.".len()..].trim();
        }
    }
    if let Some(inner) = extract_tag(working, "SYSTEM_MESSAGE") {
        if !inner.is_empty() {
            return inner.to_string();
        }
    }
    working.to_string()
}

fn normalize_tool_args(value: Option<&Value>) -> String {
    match value {
        Some(Value::Object(map)) => {
            let mut normalized = Map::new();
            for (key, value) in map {
                let parsed = value
                    .as_str()
                    .and_then(|text| serde_json::from_str::<Value>(text).ok());
                normalized.insert(key.clone(), parsed.unwrap_or_else(|| value.clone()));
            }
            pretty_json(&Value::Object(normalized))
        }
        Some(other) => pretty_json(other),
        None => "{}".to_string(),
    }
}

fn render_tool_calls(value: Option<&Value>) -> Option<String> {
    let calls = value?.as_array()?;
    let mut rendered = Vec::new();
    for call in calls {
        let Some(object) = call.as_object() else {
            let text = call.as_str().map(str::trim).unwrap_or_default();
            if !text.is_empty() {
                rendered.push(text.to_string());
            }
            continue;
        };
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or("tool");
        let arguments = normalize_tool_args(object.get("args").or_else(|| object.get("arguments")));
        rendered.push(format!("**Tool call: {name}**\n```json\n{arguments}\n```"));
    }
    (!rendered.is_empty()).then(|| rendered.join("\n\n"))
}

fn media_asset(
    media: &Value,
) -> Option<(IngestAssetRef, Option<crate::ingest::PreparedAssetContent>)> {
    let object = media.as_object()?;
    let uri = object.get("uri").and_then(Value::as_str)?.trim();
    let path = file_uri_to_path(uri)?;
    let mime_type = object
        .get("mime_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let asset_type = mime_type
        .as_deref()
        .map(AssetType::from_mime)
        .unwrap_or(AssetType::Image);
    let (mut asset, prepared) = local_file_asset(&path, asset_type)?;
    if let Some(mime) = mime_type {
        asset.mime_type = mime.clone();
        if let Some(prepared) = prepared {
            match prepared {
                crate::ingest::PreparedAssetContent::Bytes { bytes, .. } => {
                    return Some((
                        asset,
                        Some(crate::ingest::PreparedAssetContent::Bytes {
                            bytes,
                            mime_type: Some(mime),
                        }),
                    ));
                }
                other => return Some((asset, Some(other))),
            }
        }
    }
    Some((asset, prepared))
}

fn step_index_of(object: &Map<String, Value>) -> Option<i64> {
    let value = object.get("step_index")?;
    value
        .as_i64()
        .or_else(|| value.as_u64().map(|number| number as i64))
        .or_else(|| value.as_f64().map(|number| number as i64))
}

fn append_section(target: &mut Vec<String>, text: Option<&str>) {
    if let Some(text) = text {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            target.push(trimmed.to_string());
        }
    }
}

fn step_role(object: &Map<String, Value>) -> MessageRole {
    let step_type = object
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let source = object
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match step_type {
        "USER_INPUT" => MessageRole::User,
        "PLANNER_RESPONSE" | "GENERIC" => MessageRole::Assistant,
        "SYSTEM_MESSAGE" | "ERROR_MESSAGE" | "CHECKPOINT" => MessageRole::System,
        _ => match source {
            "USER_EXPLICIT" | "USER" => MessageRole::User,
            "SYSTEM" => MessageRole::System,
            _ => MessageRole::Assistant,
        },
    }
}

fn step_model(object: &Map<String, Value>) -> Option<String> {
    object
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Render one transcript step into `rendered`. Returns `false` when the step
/// contains no user-visible content, reasoning, tool call or media.
fn render_step(object: &Map<String, Value>, rendered: &mut RenderedContent) -> bool {
    let step_type = object
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let content_raw = object
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let error_text = object.get("error").and_then(Value::as_str);
    let tool_calls = render_tool_calls(object.get("tool_calls"));

    let mut text_parts: Vec<String> = Vec::new();
    match step_type {
        "USER_INPUT" => {
            let request = extract_user_request(content_raw);
            append_section(&mut text_parts, Some(&request));
        }
        "PLANNER_RESPONSE" => {
            append_section(&mut text_parts, Some(content_raw));
            append_section(&mut text_parts, tool_calls.as_deref());
        }
        "GENERIC" => {
            let mut text = content_raw.trim().to_string();
            if text.is_empty() {
                if let Some(error) = error_text.map(str::trim).filter(|v| !v.is_empty()) {
                    text = error.to_string();
                } else if let Some(exit_code) = object.get("exit_code").and_then(Value::as_i64) {
                    text = format!("Command exited with code {exit_code}");
                }
            }
            append_section(&mut text_parts, Some(&text));
            append_section(&mut text_parts, tool_calls.as_deref());
        }
        "SYSTEM_MESSAGE" => {
            let cleaned = clean_system_message(content_raw);
            append_section(&mut text_parts, Some(&cleaned));
        }
        "ERROR_MESSAGE" => {
            let text = error_text
                .filter(|value| !value.trim().is_empty())
                .unwrap_or(content_raw);
            append_section(&mut text_parts, Some(text));
        }
        "CHECKPOINT" => {
            append_section(&mut text_parts, Some(content_raw));
        }
        _ => {
            append_section(&mut text_parts, Some(content_raw));
            append_section(&mut text_parts, tool_calls.as_deref());
        }
    }

    rendered.text = text_parts.join("\n\n").trim().to_string();
    rendered.thinking = object
        .get("thinking")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    if let Some(media_list) = object.get("media").and_then(Value::as_array) {
        for media in media_list {
            if let Some((asset, prepared)) = media_asset(media) {
                rendered.push_asset(asset, prepared);
            }
        }
    }

    !rendered.is_empty()
}

// ---------------------------------------------------------------------------
// Scanning and ingestion
// ---------------------------------------------------------------------------

/// Scan every Antigravity transcript below `root`.
pub fn scan_root(vault: &Vault, root: &Path) -> AdapterScan {
    let mut scan = AdapterScan::default();
    let brain = brain_root(root);
    if !brain.is_dir() {
        return scan;
    }
    let summaries = load_summaries(root);

    let mut files: Vec<PathBuf> = WalkDir::new(&brain)
        .min_depth(1)
        .max_depth(4)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.path().to_path_buf())
        .filter(|path| is_relevant(root, path))
        .collect();
    files.sort();

    for path in files {
        match ingest_file_with_summaries(vault, root, &path, &summaries) {
            Ok((conversations, messages)) => {
                scan.conversations += conversations;
                scan.messages += messages;
            }
            Err(error) => scan.record_error(format!("{}: {error}", path.display())),
        }
    }

    scan
}

/// Ingest one Antigravity transcript file.
pub fn ingest_file(vault: &Vault, root: &Path, path: &Path) -> Result<(u64, u64)> {
    let summaries = load_summaries(root);
    ingest_file_with_summaries(vault, root, path, &summaries)
}

fn ingest_file_with_summaries(
    vault: &Vault,
    root: &Path,
    path: &Path,
    summaries: &HashMap<String, ConversationSummary>,
) -> Result<(u64, u64)> {
    let (payload, prepared) = build_payload(root, path, summaries)?;
    let outcome = process_payload(vault.db(), &payload)?;
    if !prepared.is_empty() {
        persist_payload_assets(vault, &payload, &prepared)?;
    }
    Ok((
        1,
        (outcome.inserted_messages + outcome.updated_messages) as u64,
    ))
}

/// Normalize one Antigravity transcript into a canonical Gemini-family
/// conversation.
fn build_payload(
    root: &Path,
    path: &Path,
    summaries: &HashMap<String, ConversationSummary>,
) -> Result<(IngestConversationPayload, Vec<PreparedAsset>)> {
    let conversation_id = conversation_id_from_path(root, path).ok_or_else(|| {
        ChatistoryError::InvalidPayload(format!(
            "{} is not an Antigravity transcript",
            path.display()
        ))
    })?;

    let metadata_fs = fs::metadata(path).map_err(|error| ChatistoryError::io(path, error))?;
    if metadata_fs.len() > MAX_TRANSCRIPT_BYTES {
        return Err(ChatistoryError::InvalidPayload(format!(
            "Antigravity transcript {} is {} bytes, above the {} byte limit",
            path.display(),
            metadata_fs.len(),
            MAX_TRANSCRIPT_BYTES
        )));
    }
    let raw = fs::read(path).map_err(|error| ChatistoryError::io(path, error))?;
    let contents = String::from_utf8_lossy(&raw);

    let mut messages: Vec<IngestMessage> = Vec::new();
    let mut prepared_assets: Vec<PreparedAsset> = Vec::new();
    let mut occurrences: HashMap<i64, usize> = HashMap::new();
    let mut last_by_step: BTreeMap<i64, String> = BTreeMap::new();
    let mut max_step: Option<i64> = None;
    let mut model_slug: Option<String> = None;
    let mut earliest: Option<i64> = None;
    let mut latest: Option<i64> = None;

    for raw_line in contents.lines() {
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

        let step_index = match step_index_of(object) {
            Some(step) => {
                max_step = Some(max_step.map_or(step, |current| current.max(step)));
                step
            }
            None => {
                let next = max_step.map_or(0, |current| current + 1);
                max_step = Some(next);
                next
            }
        };

        let message_model = step_model(object);
        if model_slug.is_none() {
            model_slug = message_model.clone();
        }

        let mut rendered = RenderedContent::default();
        if !render_step(object, &mut rendered) {
            continue;
        }

        let occurrence = *occurrences.entry(step_index).or_insert(0);
        occurrences.insert(step_index, occurrence + 1);
        let message_id = if occurrence == 0 {
            format!("antigravity:{conversation_id}:step-{step_index}")
        } else {
            format!(
                "antigravity:{conversation_id}:step-{step_index}-{}",
                occurrence + 1
            )
        };

        let parent_id = last_by_step
            .range(..step_index)
            .next_back()
            .map(|(_, id)| id.clone());
        last_by_step.insert(step_index, message_id.clone());

        let created_at = object.get("created_at").and_then(time_millis).unwrap_or(0);
        if created_at > 0 {
            earliest = Some(earliest.map_or(created_at, |current| current.min(created_at)));
            latest = Some(latest.map_or(created_at, |current| current.max(created_at)));
        }

        let message_index = messages.len();
        let content_markdown = rendered.text_or_placeholder("[attached media]");
        for (asset_index, content) in std::mem::take(&mut rendered.prepared) {
            prepared_assets.push(PreparedAsset {
                message_index,
                asset_index,
                content,
            });
        }

        messages.push(IngestMessage {
            external_message_id: message_id,
            external_parent_id: parent_id,
            role: step_role(object),
            content_markdown,
            thinking_markdown: rendered.thinking,
            model_slug: message_model,
            created_at,
            assets: rendered.assets,
            raw_payload_json: None,
        });
    }

    if messages.is_empty() {
        return Err(ChatistoryError::InvalidPayload(format!(
            "Antigravity transcript {} has no messages",
            path.display()
        )));
    }

    let summary = summaries.get(&conversation_id);
    let summary_time = summary.and_then(|value| value.last_modified_time);
    let created_at = earliest.or(summary_time).unwrap_or_else(now_millis);
    let updated_at = latest
        .or(summary_time)
        .unwrap_or(created_at)
        .max(created_at);

    let agent_name = summary
        .and_then(|value| value.agent_name.clone())
        .filter(|value| !value.trim().is_empty());
    let parent_summary = summary
        .and_then(|value| value.parent_conversation_id.as_deref())
        .and_then(|parent_id| summaries.get(parent_id));

    let mut title = summary
        .and_then(|value| value.title.as_deref())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| truncate_title(value, 120))
        .unwrap_or_default();
    if title.is_empty() {
        if let Some(first_user) = messages.iter().find(|message| {
            message.role == MessageRole::User && !message.content_markdown.trim().is_empty()
        }) {
            title = truncate_title(&first_user.content_markdown, 80);
        }
    }
    if title.is_empty() {
        if let Some(parent_title) = parent_summary
            .and_then(|value| value.title.as_deref())
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            let suffix = agent_name.as_deref().unwrap_or("subagent");
            title = truncate_title(&format!("{parent_title} ({suffix})"), 120);
        }
    }
    if title.is_empty() {
        title = match &agent_name {
            Some(agent) => format!("Antigravity {agent} conversation"),
            None => format!("Antigravity conversation {conversation_id}"),
        };
    }

    let workspace_uris: Vec<String> = summary
        .map(|value| value.workspace_uris.clone())
        .unwrap_or_default();
    let workspace_path = workspace_uris
        .first()
        .map(|uri| {
            file_uri_to_path(uri)
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| uri.clone())
        })
        .filter(|value| !value.trim().is_empty());

    let mut metadata = Map::new();
    metadata.insert(
        "origin".to_string(),
        Value::String("antigravity".to_string()),
    );
    metadata.insert(
        "conversation_id".to_string(),
        Value::String(conversation_id.clone()),
    );
    if let Some(summary) = summary {
        if let Some(agent) = &agent_name {
            metadata.insert("agent_name".to_string(), Value::String(agent.clone()));
        }
        if let Some(parent) = &summary.parent_conversation_id {
            metadata.insert(
                "parent_conversation_id".to_string(),
                Value::String(parent.clone()),
            );
        }
        if let Some(status) = &summary.status {
            metadata.insert("summary_status".to_string(), Value::String(status.clone()));
        }
    }
    if !workspace_uris.is_empty() {
        metadata.insert(
            "workspace_uris".to_string(),
            Value::Array(
                workspace_uris
                    .iter()
                    .map(|uri| Value::String(uri.clone()))
                    .collect(),
            ),
        );
    }

    Ok((
        IngestConversationPayload {
            schema_version: 1,
            platform: Platform::Gemini,
            source_type: SourceType::DesktopWatcher,
            external_id: format!("antigravity:{conversation_id}"),
            title,
            model_slug,
            workspace_path,
            created_at,
            updated_at,
            metadata,
            replace_messages: false,
            messages,
        },
        prepared_assets,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_request_tag_is_unwrapped_and_metadata_dropped() {
        let raw = "<USER_REQUEST>\nCheck the codebase.\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nnow\n</ADDITIONAL_METADATA>";
        assert_eq!(extract_user_request(raw), "Check the codebase.");
        assert_eq!(extract_user_request("plain prompt"), "plain prompt");
    }

    #[test]
    fn system_message_wrapper_is_stripped() {
        let raw = "The following is a <SYSTEM_MESSAGE> not actually sent by the user. It is provided by the system as important information to pay attention to.\n\n<SYSTEM_MESSAGE>\n[Message] hello\n</SYSTEM_MESSAGE>";
        assert_eq!(clean_system_message(raw), "[Message] hello");
        assert_eq!(
            clean_system_message("<SYSTEM_MESSAGE>direct</SYSTEM_MESSAGE>"),
            "direct"
        );
        assert_eq!(clean_system_message(" plain "), "plain");
    }

    #[test]
    fn file_uri_decoding_handles_percent_escapes() {
        assert_eq!(
            file_uri_to_path("file:///Users/demo/My%20Project/a.jpg"),
            Some(PathBuf::from("/Users/demo/My Project/a.jpg"))
        );
        assert_eq!(file_uri_to_path("https://example.com/a.jpg"), None);
    }

    #[test]
    fn tool_calls_decode_json_encoded_arguments() {
        let value = serde_json::json!([
            { "name": "generate_image", "args": { "AspectRatio": "\"1:1\"", "Prompt": "\"cat\"" } },
            { "name": "read_file" }
        ]);
        let rendered = render_tool_calls(Some(&value)).unwrap();
        assert!(rendered.contains("**Tool call: generate_image**"));
        assert!(rendered.contains("\"AspectRatio\": \"1:1\""));
        assert!(rendered.contains("\"Prompt\": \"cat\""));
        assert!(rendered.contains("**Tool call: read_file**"));
        assert!(rendered.contains("{}"));
    }

    #[test]
    fn transcript_relevance_prefers_transcript_jsonl() {
        let root = Path::new("/root");
        let logs = root.join("brain/conv-1/.system_generated/logs");
        assert!(is_relevant(root, &logs.join("transcript.jsonl")));
        assert!(is_relevant(root, &logs.join("transcript_full.jsonl")));
        assert!(!is_relevant(root, &logs.join("other.jsonl")));
        assert!(!is_relevant(
            root,
            &root.join("brain/conv-1/extra/transcript.jsonl")
        ));
    }
}
