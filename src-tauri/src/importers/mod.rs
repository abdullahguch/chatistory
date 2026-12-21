//! Bulk importers for provider export archives.
//!
//! Each importer normalizes its provider-native archive into
//! [`IngestConversationPayload`] values and feeds them through the same
//! idempotent pipeline used by the HTTP bridge and the file watchers.
//! Malformed entries are recorded in [`ImportReport::errors`] and skipped so a
//! single bad conversation never aborts a large archive import.

mod aider;
mod anythingllm;
mod chatbox;
pub(crate) mod chatgpt;
mod cherry_studio;
mod claude;
mod continue_dev;
pub(crate) mod cursor;
mod gemini;
mod generic;
mod html;
mod jan;
mod lm_studio;
mod open_webui;
mod vscode_agents;

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;
use walkdir::WalkDir;

use crate::error::{ChatistoryError, Result};
use crate::ingest::{
    persist_payload_assets, process_payload, AssetReport, IngestConversationPayload, IngestOutcome,
    Platform, PreparedAsset,
};
use crate::vault::Vault;

/// Refuse absurdly large export files instead of exhausting memory.
const MAX_EXPORT_FILE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_REPORTED_ERRORS: usize = 50;

/// Outcome of importing one provider archive.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImportReport {
    pub platform: String,
    pub source_path: String,
    pub conversations_seen: usize,
    pub conversations_imported: usize,
    pub created_conversations: usize,
    pub messages_inserted: usize,
    pub messages_updated: usize,
    pub messages_unchanged: usize,
    pub assets_stored: usize,
    pub assets_deduplicated: usize,
    /// Asset references without downloadable bytes in the archive (for example
    /// ChatGPT `file-service://` pointers).
    pub pending_assets: usize,
    pub skipped: usize,
    pub errors: Vec<String>,
}

impl ImportReport {
    fn new(platform: Platform, source_path: &Path) -> Self {
        Self {
            platform: platform.as_str().to_string(),
            source_path: source_path.display().to_string(),
            ..Self::default()
        }
    }

    pub(crate) fn record_error(&mut self, message: impl Into<String>) {
        if self.errors.len() < MAX_REPORTED_ERRORS {
            self.errors.push(message.into());
        }
    }

    fn record_ingest(&mut self, outcome: &IngestOutcome, assets: &AssetReport) {
        self.conversations_imported += 1;
        if outcome.created_conversation {
            self.created_conversations += 1;
        }
        self.messages_inserted += outcome.inserted_messages;
        self.messages_updated += outcome.updated_messages;
        self.messages_unchanged += outcome.unchanged_messages;
        self.assets_stored += assets.stored;
        self.assets_deduplicated += assets.deduplicated;
        let resolved_assets = assets.stored + assets.deduplicated;
        self.pending_assets += outcome.pending_assets.saturating_sub(resolved_assets);
        for error in &assets.errors {
            self.record_error(error.clone());
        }
    }
}

/// Import an archive for one of the supported providers.
///
/// `path` may point either at the archive directory or directly at its primary
/// JSON file.
pub fn import_export(platform: Platform, path: &Path, vault: &Vault) -> Result<ImportReport> {
    match platform {
        Platform::Chatgpt => chatgpt::import(path, vault),
        Platform::Claude => claude::import(path, vault),
        Platform::Gemini => gemini::import(path, vault),
        Platform::Aider => aider::import(path, vault),
        Platform::ContinueDev => continue_dev::import(path, vault),
        Platform::Cline | Platform::RooCode | Platform::KiloCode => {
            vscode_agents::import(platform, path, vault)
        }
        Platform::LmStudio => lm_studio::import(path, vault),
        Platform::Jan => jan::import(path, vault),
        Platform::OpenWebUi => open_webui::import(path, vault),
        Platform::Anythingllm => anythingllm::import(path, vault),
        Platform::CherryStudio => cherry_studio::import(path, vault),
        Platform::Chatbox => chatbox::import(path, vault),
        Platform::Cursor => cursor::import(path, vault),
        Platform::LocalLlm => generic::import(path, vault),
        other => Err(ChatistoryError::InvalidPayload(format!(
            "no bulk importer exists for platform {other}"
        ))),
    }
}

/// Ingest one normalized payload and persist any assets whose bytes were found
/// locally in the export archive.
pub(crate) fn ingest_payload(
    vault: &Vault,
    payload: &IngestConversationPayload,
    prepared: &[PreparedAsset],
    report: &mut ImportReport,
) -> Result<()> {
    let outcome = process_payload(vault.db(), payload)?;
    let assets = if prepared.is_empty() {
        AssetReport::default()
    } else {
        persist_payload_assets(vault, payload, prepared)?
    };
    report.record_ingest(&outcome, &assets);
    Ok(())
}

/// Read and parse a JSON export file with a size guard.
pub(crate) fn read_json_file(path: &Path) -> Result<serde_json::Value> {
    let metadata = fs::metadata(path).map_err(|error| ChatistoryError::io(path, error))?;
    if metadata.len() > MAX_EXPORT_FILE_BYTES {
        return Err(ChatistoryError::InvalidPayload(format!(
            "export file {} is {} bytes, above the {} byte limit",
            path.display(),
            metadata.len(),
            MAX_EXPORT_FILE_BYTES
        )));
    }

    let contents = fs::read_to_string(path).map_err(|error| ChatistoryError::io(path, error))?;
    serde_json::from_str(&contents).map_err(ChatistoryError::from)
}

/// Locate an export archive's primary JSON file from either the directory or
/// the file path itself. Returns `(archive_root, json_file)`.
pub(crate) fn locate_export_file(path: &Path, file_name: &str) -> Result<(PathBuf, PathBuf)> {
    if path.is_file() {
        let root = path.parent().unwrap_or(path).to_path_buf();
        return Ok((root, path.to_path_buf()));
    }
    if path.is_dir() {
        let candidate = path.join(file_name);
        if candidate.is_file() {
            return Ok((path.to_path_buf(), candidate));
        }
        if let Some(found) = find_export_file(path, path, file_name) {
            let root = found.parent().unwrap_or(path).to_path_buf();
            return Ok((root, found));
        }
        return Err(ChatistoryError::NotFound(format!(
            "{file_name} inside {}",
            path.display()
        )));
    }

    Err(ChatistoryError::NotFound(path.display().to_string()))
}

/// Locate an export file by name.
///
/// First checks the directory containing `primary_file` and its parent, then
/// performs a bounded recursive search so archives unpacked with an extra
/// folder layer still resolve.
pub(crate) fn find_export_file(
    primary_file: &Path,
    root: &Path,
    file_name: &str,
) -> Option<PathBuf> {
    let clean = sanitize_file_name(file_name)?;

    let mut direct = Vec::new();
    if let Some(parent) = primary_file.parent() {
        direct.push(parent.join(&clean));
        if let Some(grandparent) = parent.parent() {
            direct.push(grandparent.join(&clean));
        }
    }
    direct.push(root.join(&clean));

    for candidate in direct {
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    for entry in WalkDir::new(root).max_depth(5).into_iter().flatten() {
        if entry.file_type().is_file() && entry.file_name().to_str() == Some(clean.as_str()) {
            return Some(entry.path().to_path_buf());
        }
    }

    None
}

/// Reject absolute paths and traversal segments from provider-supplied names.
pub(crate) fn sanitize_file_name(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }

    let path = Path::new(name);
    if path.is_absolute()
        || name.contains('/')
        || name.contains('\\')
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return None;
    }

    Some(name.to_string())
}

/// Best-effort MIME type for a file name, used for locally imported media.
pub(crate) fn mime_from_filename(file_name: &str) -> &'static str {
    let extension = Path::new(file_name)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "pdf" => "application/pdf",
        "json" => "application/json",
        "md" | "markdown" => "text/markdown",
        "html" | "htm" => "text/html",
        "csv" => "text/csv",
        "txt" | "log" => "text/plain",
        "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "java" | "c" | "h" | "cpp" | "sh"
        | "css" | "sql" | "toml" | "yaml" | "yml" | "xml" => "text/plain",
        _ => "application/octet-stream",
    }
}

/// Read a local media file referenced by an export, refusing oversized files.
pub(crate) fn read_local_asset(path: &Path) -> Option<Vec<u8>> {
    const MAX_LOCAL_ASSET_BYTES: u64 = 128 * 1024 * 1024;

    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_LOCAL_ASSET_BYTES {
        return None;
    }
    fs::read(path).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_traversal_and_absolute_export_file_names() {
        assert!(sanitize_file_name("photo.png").is_some());
        assert!(sanitize_file_name("../secret.txt").is_none());
        assert!(sanitize_file_name("/etc/passwd").is_none());
        assert!(sanitize_file_name("nested/photo.png").is_none());
        assert!(sanitize_file_name("   ").is_none());
    }

    #[test]
    fn maps_common_media_extensions() {
        assert_eq!(mime_from_filename("answer.PNG"), "image/png");
        assert_eq!(mime_from_filename("voice.m4a"), "audio/mp4");
        assert_eq!(
            mime_from_filename("archive.bin"),
            "application/octet-stream"
        );
    }
}
