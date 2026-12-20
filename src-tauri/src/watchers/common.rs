//! Helpers shared by the local-app watchers (LM Studio, Jan, Open WebUI,
//! AnythingLLM).
//!
//! These tools store chat content in several shapes: plain Markdown strings,
//! OpenAI/Anthropic content-block arrays, Jan's `{ "text": { "value": … } }`
//! blocks and SQLite JSON columns. The helpers here normalize all of them into
//! the canonical message fields without leaking one tool's quirks into another
//! adapter.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value};

use crate::error::{ChatistoryError, Result};
use crate::importers::mime_from_filename;
use crate::ingest::{AssetType, IngestAssetRef, MessageRole, PreparedAssetContent};
use crate::util::{decode_base64, parse_rfc3339_millis, truncate_title};

/// Refuse inline base64 payloads larger than this instead of holding them in
/// memory twice.
pub const MAX_INLINE_ASSET_BYTES: usize = 32 * 1024 * 1024;

/// A normalized message body: visible Markdown plus optional reasoning and
/// media assets.
#[derive(Debug, Default)]
pub struct RenderedContent {
    pub text: String,
    pub thinking: Option<String>,
    pub assets: Vec<IngestAssetRef>,
    /// `(asset_index, prepared_content)` so indices always align with `assets`
    /// even when some asset references (e.g. remote URLs) have no local bytes.
    pub prepared: Vec<(usize, PreparedAssetContent)>,
}

impl RenderedContent {
    pub fn push_asset(&mut self, asset: IngestAssetRef, prepared: Option<PreparedAssetContent>) {
        let index = self.assets.len();
        self.assets.push(asset);
        if let Some(prepared) = prepared {
            self.prepared.push((index, prepared));
        }
    }

    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.thinking.is_none() && self.assets.is_empty()
    }

    /// Visible text, or a short placeholder when the message only carried
    /// media/tool output. Keeps messages from being dropped by the pipeline.
    pub fn text_or_placeholder(&self, placeholder: &str) -> String {
        if self.text.trim().is_empty() && !self.assets.is_empty() {
            return placeholder.to_string();
        }
        self.text.clone()
    }
}

pub fn role_from(role: &str) -> MessageRole {
    match role.trim().to_ascii_lowercase().as_str() {
        "assistant" | "model" | "ai" => MessageRole::Assistant,
        "system" | "developer" => MessageRole::System,
        "tool" | "function" => MessageRole::Tool,
        _ => MessageRole::User,
    }
}

/// First non-empty user prompt, used as a title fallback.
pub fn first_user_title(messages: &[crate::ingest::IngestMessage], fallback: &str) -> String {
    messages
        .iter()
        .find(|message| {
            message.role == MessageRole::User && !message.content_markdown.trim().is_empty()
        })
        .map(|message| truncate_title(&message.content_markdown, 80))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

pub fn clean_title(candidate: Option<&str>, fallback: &str) -> String {
    candidate
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| truncate_title(value, 120))
        .unwrap_or_else(|| fallback.to_string())
}

// ---------------------------------------------------------------------------
// Content blocks
// ---------------------------------------------------------------------------

pub fn render_content(content: Option<&Value>) -> RenderedContent {
    render_content_with(content, |_| None)
}

/// Render `content` while letting the caller resolve tool-specific media
/// blocks (for example LM Studio file identifiers stored on disk).
pub fn render_content_with<F>(content: Option<&Value>, mut local_asset: F) -> RenderedContent
where
    F: FnMut(&Map<String, Value>) -> Option<(IngestAssetRef, Option<PreparedAssetContent>)>,
{
    let mut rendered = RenderedContent::default();
    let mut parts: Vec<String> = Vec::new();
    let mut thinking: Vec<String> = Vec::new();

    let mut push_block = |block: &Value,
                          parts: &mut Vec<String>,
                          thinking: &mut Vec<String>,
                          rendered: &mut RenderedContent| {
        match block {
            Value::String(text) => {
                if !text.trim().is_empty() {
                    parts.push(text.clone());
                }
            }
            Value::Object(object) => {
                let block_type = object
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("text")
                    .to_ascii_lowercase();

                if matches!(block_type.as_str(), "thinking" | "reasoning") {
                    if let Some(text) = block_text(object) {
                        if !text.trim().is_empty() {
                            thinking.push(text);
                        }
                    }
                    return;
                }

                if is_image_type(&block_type) || is_media_file_block(&block_type, object) {
                    if let Some((asset, prepared)) = image_asset(object, rendered.assets.len()) {
                        rendered.push_asset(asset, prepared);
                        return;
                    }
                    if let Some((asset, prepared)) = local_asset(object) {
                        rendered.push_asset(asset, prepared);
                        return;
                    }
                }

                if matches!(block_type.as_str(), "audio" | "input_audio") {
                    if let Some((asset, prepared)) = audio_asset(object) {
                        rendered.push_asset(asset, prepared);
                        return;
                    }
                }

                if matches!(
                    block_type.as_str(),
                    "tool_use" | "tool_call" | "function_call" | "tool-call"
                ) {
                    if let Some(markdown) = tool_call_block(object) {
                        parts.push(markdown);
                    }
                    return;
                }

                if matches!(
                    block_type.as_str(),
                    "tool_result" | "tool-output" | "function_result" | "tool-result"
                ) {
                    if let Some(markdown) = tool_result_block(object) {
                        parts.push(markdown);
                    }
                    return;
                }

                if block_type == "file" {
                    // Documents are rendered as a reference; images were
                    // handled above when the tool flags them.
                    if let Some(name) = object
                        .get("name")
                        .or_else(|| object.get("filename"))
                        .and_then(Value::as_str)
                    {
                        parts.push(format!("📎 {name}"));
                        return;
                    }
                }

                if let Some(text) = block_text(object) {
                    if !text.trim().is_empty() {
                        parts.push(text);
                    }
                }
            }
            _ => {}
        }
    };

    match content {
        Some(Value::Array(blocks)) => {
            for block in blocks {
                push_block(block, &mut parts, &mut thinking, &mut rendered);
            }
        }
        Some(single @ Value::Object(_)) | Some(single @ Value::String(_)) => {
            push_block(single, &mut parts, &mut thinking, &mut rendered);
        }
        _ => {}
    }

    rendered.text = parts.join("\n\n").trim().to_string();
    let thinking = thinking.join("\n\n").trim().to_string();
    rendered.thinking = (!thinking.is_empty()).then_some(thinking);
    rendered
}

fn is_image_type(block_type: &str) -> bool {
    matches!(
        block_type,
        "image" | "image_url" | "input_image" | "output_image"
    )
}

/// LM Studio and Cherry Studio describe uploads as `{ "type": "file",
/// "fileType": "image" }` instead of a dedicated image block.
fn is_media_file_block(block_type: &str, object: &Map<String, Value>) -> bool {
    if block_type != "file" && block_type != "attachment" {
        return false;
    }
    let file_type = object.get("fileType").and_then(Value::as_str);
    let mime = object
        .get("mimeType")
        .or_else(|| object.get("mime_type"))
        .or_else(|| object.get("contentType"))
        .and_then(Value::as_str);
    file_type
        .map(|value| value.eq_ignore_ascii_case("image"))
        .unwrap_or(false)
        || mime
            .map(|value| value.starts_with("image/"))
            .unwrap_or(false)
}

fn block_text(object: &Map<String, Value>) -> Option<String> {
    for key in ["text", "content", "markdown", "value"] {
        match object.get(key) {
            Some(Value::String(text)) => return Some(text.clone()),
            Some(Value::Object(nested)) => {
                if let Some(Value::String(text)) = nested.get("value") {
                    return Some(text.clone());
                }
                if let Some(Value::String(text)) = nested.get("text") {
                    return Some(text.clone());
                }
            }
            _ => {}
        }
    }
    // Anthropic `thinking` blocks use `thinking` instead of `text`.
    if let Some(Value::String(text)) = object.get("thinking") {
        return Some(text.clone());
    }
    None
}

fn image_asset(
    block: &Map<String, Value>,
    index: usize,
) -> Option<(IngestAssetRef, Option<PreparedAssetContent>)> {
    // `image_url` may be a string or `{ "url": … }`.
    if let Some(value) = block.get("image_url").or_else(|| block.get("imageUrl")) {
        let url = match value {
            Value::String(url) => url.clone(),
            Value::Object(object) => object.get("url").and_then(Value::as_str)?.to_string(),
            _ => return None,
        };
        return url_asset(&url, index, AssetType::Image);
    }

    // Anthropic `{ "source": { "type": "base64", "media_type": …, "data": … } }`.
    if let Some(source) = block.get("source").and_then(Value::as_object) {
        if let Some(data) = source.get("data").and_then(Value::as_str) {
            let mime = source
                .get("media_type")
                .and_then(Value::as_str)
                .unwrap_or("image/png");
            let bytes = decode_base64(data)?;
            if bytes.len() > MAX_INLINE_ASSET_BYTES {
                return None;
            }
            return Some((
                IngestAssetRef {
                    external_asset_id: None,
                    asset_type: AssetType::Image,
                    mime_type: mime.to_string(),
                    original_filename: None,
                    source_url: None,
                    inline_text_content: None,
                    sha256: None,
                },
                Some(PreparedAssetContent::Bytes {
                    bytes,
                    mime_type: Some(mime.to_string()),
                }),
            ));
        }
    }

    // OpenAI-style `{ "image": "<base64 or data URL>" }`.
    for key in ["image", "data"] {
        if let Some(Value::String(value)) = block.get(key) {
            if value.starts_with("data:") || value.starts_with("http") {
                return url_asset(value, index, AssetType::Image);
            }
            let bytes = decode_base64(value)?;
            if bytes.len() > MAX_INLINE_ASSET_BYTES {
                return None;
            }
            return Some((
                IngestAssetRef {
                    external_asset_id: None,
                    asset_type: AssetType::Image,
                    mime_type: "image/png".to_string(),
                    original_filename: None,
                    source_url: None,
                    inline_text_content: None,
                    sha256: None,
                },
                Some(PreparedAssetContent::Bytes {
                    bytes,
                    mime_type: None,
                }),
            ));
        }
    }

    None
}

fn audio_asset(
    block: &Map<String, Value>,
) -> Option<(IngestAssetRef, Option<PreparedAssetContent>)> {
    let input = block.get("input_audio").or_else(|| block.get("audio"))?;
    let (data, mime) = match input {
        Value::String(url) => return url_asset(url, 0, AssetType::Audio),
        Value::Object(object) => {
            let data = object
                .get("data")
                .or_else(|| object.get("audio"))
                .and_then(Value::as_str)?;
            let format = object
                .get("format")
                .and_then(Value::as_str)
                .unwrap_or("wav");
            (data, format!("audio/{format}"))
        }
        _ => return None,
    };
    let bytes = decode_base64(data)?;
    if bytes.len() > MAX_INLINE_ASSET_BYTES {
        return None;
    }
    Some((
        IngestAssetRef {
            external_asset_id: None,
            asset_type: AssetType::Audio,
            mime_type: mime.clone(),
            original_filename: None,
            source_url: None,
            inline_text_content: None,
            sha256: None,
        },
        Some(PreparedAssetContent::Bytes {
            bytes,
            mime_type: Some(mime),
        }),
    ))
}

/// Turn a `data:` URL or HTTP(S) URL into an asset reference. Inline base64
/// bytes are decoded immediately so the vault never depends on the cache.
pub fn url_asset(
    url: &str,
    index: usize,
    asset_type: AssetType,
) -> Option<(IngestAssetRef, Option<PreparedAssetContent>)> {
    if let Some(rest) = url.strip_prefix("data:") {
        let (header, data) = rest.split_once(',')?;
        let mime_type = header
            .split(';')
            .next()
            .filter(|value| !value.is_empty())
            .unwrap_or("application/octet-stream")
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
                asset_type,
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
                asset_type,
                mime_type: "application/octet-stream".to_string(),
                original_filename: Some(format!("{}-{index}", asset_type.as_str())),
                source_url: Some(url.to_string()),
                inline_text_content: None,
                sha256: None,
            },
            None,
        ));
    }

    None
}

/// Read a local media file into an asset. Used by tools that keep uploads on
/// disk next to their database.
pub fn local_file_asset(
    path: &Path,
    asset_type: AssetType,
) -> Option<(IngestAssetRef, Option<PreparedAssetContent>)> {
    const MAX_LOCAL_ASSET_BYTES: u64 = 128 * 1024 * 1024;
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_LOCAL_ASSET_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("attachment");
    let mime = mime_from_filename(file_name);
    Some((
        IngestAssetRef {
            external_asset_id: None,
            asset_type,
            mime_type: mime.to_string(),
            original_filename: Some(file_name.to_string()),
            source_url: None,
            inline_text_content: None,
            sha256: None,
        },
        Some(PreparedAssetContent::Bytes {
            bytes,
            mime_type: Some(mime.to_string()),
        }),
    ))
}

fn tool_call_block(object: &Map<String, Value>) -> Option<String> {
    let function = object.get("function").and_then(Value::as_object);
    let name = function
        .and_then(|function| function.get("name"))
        .or_else(|| object.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("tool");
    let arguments = function
        .and_then(|function| function.get("arguments"))
        .or_else(|| object.get("arguments"))
        .or_else(|| object.get("input"))
        .or_else(|| object.get("parameters"))
        .map(pretty_json)
        .unwrap_or_else(|| "{}".to_string());
    Some(format!("**Tool call: {name}**\n```json\n{arguments}\n```"))
}

fn tool_result_block(object: &Map<String, Value>) -> Option<String> {
    let content = object.get("content")?;
    let text = match content {
        Value::String(text) => text.clone(),
        other => pretty_json(other),
    };
    if text.trim().is_empty() {
        return None;
    }
    Some(format!(
        "**Tool result**\n```text\n{}\n```",
        text.trim_end()
    ))
}

pub fn pretty_json(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Timestamps
// ---------------------------------------------------------------------------

/// Normalize an epoch value whose unit is ambiguous into milliseconds.
pub fn normalize_epoch_millis(value: i64) -> i64 {
    let abs = value.unsigned_abs();
    if abs >= 100_000_000_000_000_000 {
        value / 1_000_000
    } else if abs >= 100_000_000_000_000 {
        value / 1_000
    } else if abs >= 100_000_000_000 {
        value
    } else if abs >= 1_000_000_000 {
        value * 1_000
    } else {
        value
    }
}

/// Parse a JSON timestamp: number (seconds, ms, µs or ns) or RFC 3339 string.
pub fn time_millis(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))
            .map(normalize_epoch_millis),
        Value::String(text) => time_millis_str(text),
        _ => None,
    }
}

pub fn time_millis_str(text: &str) -> Option<i64> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(value) = text.parse::<i64>() {
        return Some(normalize_epoch_millis(value));
    }
    parse_rfc3339_millis(text).or_else(|| {
        // SQLite/Prisma and some exports write `YYYY-MM-DD HH:MM:SS[.fff] +00:00`
        // or omit the zone entirely.
        parse_rfc3339_millis(&normalize_datetime(text))
    })
}

fn normalize_datetime(text: &str) -> String {
    let mut value = text.trim().to_string();
    if value.len() > 10 && value.as_bytes().get(10) == Some(&b' ') {
        value.replace_range(10..11, "T");
    }
    if let Some(position) = value.rfind(' ') {
        let rest = &value[position + 1..];
        if rest.starts_with('+') || rest.starts_with('-') {
            value.remove(position);
        }
    }
    // Assume UTC when the export omits an offset.
    let has_zone = value.ends_with('Z')
        || value.ends_with('z')
        || value
            .split_once('T')
            .map(|(_, time)| time.contains('+') || time.contains('-'))
            .unwrap_or(false);
    if !has_zone {
        value.push('Z');
    }
    value
}

pub fn file_modified_millis(path: &Path) -> Option<i64> {
    fs::metadata(path)
        .ok()?
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
}

// ---------------------------------------------------------------------------
// SQLite
// ---------------------------------------------------------------------------

/// A read-only SQLite connection plus the temporary copy that keeps it alive
/// when the live database is locked or mid-WAL-recovery.
#[derive(Debug)]
pub struct ReadOnlyDb {
    pub conn: Connection,
    _copy_dir: Option<tempfile::TempDir>,
}

impl ReadOnlyDb {
    pub fn open(path: &Path) -> Result<Self> {
        if !path.is_file() {
            return Err(ChatistoryError::NotFound(path.display().to_string()));
        }

        match open_direct(path) {
            Ok(conn) => Ok(Self {
                conn,
                _copy_dir: None,
            }),
            Err(_) => open_copy(path),
        }
    }

    /// Copy the database and any `-wal`/`-shm` sidecars into a temp directory
    /// and open the snapshot read-write long enough for WAL recovery, then
    /// enable `PRAGMA query_only = ON`.
    pub fn open_copy(path: &Path) -> Result<Self> {
        open_copy(path)
    }
}

fn open_direct(path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| ChatistoryError::InvalidPayload(format!("{}: {error}", path.display())))?;
    conn.busy_timeout(Duration::from_millis(750))
        .map_err(|error| ChatistoryError::InvalidPayload(format!("{}: {error}", path.display())))?;
    conn.execute_batch("PRAGMA query_only = ON;")
        .map_err(|error| ChatistoryError::InvalidPayload(format!("{}: {error}", path.display())))?;
    // Touch the schema so a database that needs WAL recovery fails here and
    // falls back to the copied snapshot instead of failing mid-query.
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |row| {
        row.get::<_, i64>(0)
    })
    .map_err(|error| ChatistoryError::InvalidPayload(format!("{}: {error}", path.display())))?;
    Ok(conn)
}

/// Copy `db`, `-wal` and `-shm` into a temp directory and open the snapshot.
/// Opens the **temp copy** read-write long enough for SQLite to replay any
/// uncheckpointed WAL safely without ever touching the live source files, then
/// enables `PRAGMA query_only = ON`.
fn open_copy(path: &Path) -> Result<ReadOnlyDb> {
    let dir = tempfile::Builder::new()
        .prefix("chatistory-source-")
        .tempdir()
        .map_err(|error| ChatistoryError::io(path, error))?;
    let file_name = path
        .file_name()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("source.db"));
    let target = dir.path().join(&file_name);

    fs::copy(path, &target).map_err(|error| ChatistoryError::io(path, error))?;
    for suffix in ["-wal", "-shm"] {
        let source = sidecar_path(path, suffix);
        if source.is_file() {
            let destination = sidecar_path(&target, suffix);
            let _ = fs::copy(&source, &destination);
        }
    }

    let conn = Connection::open_with_flags(
        &target,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| ChatistoryError::InvalidPayload(format!("{}: {error}", path.display())))?;
    conn.busy_timeout(Duration::from_millis(750))
        .map_err(|error| ChatistoryError::InvalidPayload(format!("{}: {error}", path.display())))?;
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |row| {
        row.get::<_, i64>(0)
    })
    .map_err(|error| ChatistoryError::InvalidPayload(format!("{}: {error}", path.display())))?;
    conn.execute_batch("PRAGMA query_only = ON;")
        .map_err(|error| ChatistoryError::InvalidPayload(format!("{}: {error}", path.display())))?;
    Ok(ReadOnlyDb {
        conn,
        _copy_dir: Some(dir),
    })
}

fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

pub fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [table],
        |_| Ok(()),
    )
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn renders_string_and_block_content() {
        let rendered = render_content(Some(&json!("hello")));
        assert_eq!(rendered.text, "hello");

        let rendered = render_content(Some(&json!([
            { "type": "text", "text": "first" },
            { "type": "thinking", "text": "hmm" },
            { "type": "text", "text": { "value": "second" } }
        ])));
        assert_eq!(rendered.text, "first\n\nsecond");
        assert_eq!(rendered.thinking.as_deref(), Some("hmm"));
    }

    #[test]
    fn decodes_inline_image_assets() {
        let rendered = render_content(Some(&json!([
            { "type": "image", "image_url": "data:image/png;base64,aGVsbG8=" }
        ])));
        assert_eq!(rendered.assets.len(), 1);
        assert_eq!(rendered.assets[0].mime_type, "image/png");
        assert!(matches!(
            rendered.prepared.first(),
            Some((0, PreparedAssetContent::Bytes { .. }))
        ));
    }

    #[test]
    fn normalizes_epoch_units() {
        assert_eq!(normalize_epoch_millis(1_751_012_639), 1_751_012_639_000);
        assert_eq!(normalize_epoch_millis(1_751_012_639_000), 1_751_012_639_000);
        assert_eq!(
            normalize_epoch_millis(1_751_012_639_000_000),
            1_751_012_639_000
        );
        assert_eq!(
            time_millis_str("2025-06-27T10:00:00.000Z"),
            Some(1_751_018_400_000)
        );
    }

    #[test]
    fn maps_roles() {
        assert_eq!(role_from("assistant"), MessageRole::Assistant);
        assert_eq!(role_from("MODEL"), MessageRole::Assistant);
        assert_eq!(role_from("system"), MessageRole::System);
        assert_eq!(role_from("user"), MessageRole::User);
        assert_eq!(role_from("tool"), MessageRole::Tool);
    }
}
