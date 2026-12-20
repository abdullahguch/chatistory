//! Portable `.aivault` archive export and deterministic merge.
//!
//! An `.aivault` file is a standard ZIP archive containing:
//! - `manifest.json` — archive format/version, provenance and counters
//! - `vault.meta.json` — the vault identity/format metadata
//! - `vault.db` — a checkpointed SQLite snapshot
//! - `assets/**` — content-addressed media files referenced by the database
//!
//! Merging is idempotent and deterministic: conversations are matched by
//! `(platform, external_id)`, messages by `(conversation_id, external_message_id)`
//! and assets by `(conversation_id, sha256)`. Internal UUID collisions are
//! remapped, source files are SHA-256 verified before they are copied, and
//! re-merging the same archive changes nothing.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use uuid::Uuid;
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::db::LATEST_SCHEMA_VERSION;
use crate::error::{ChatistoryError, Result};
use crate::util::{now_millis, sha256_hex};

use super::{
    asset_relative_path, is_safe_relative_path, resolve_asset_path, Vault, ASSETS_DIR,
    VAULT_DB_FILE, VAULT_META_FILE,
};

pub const AIVAULT_EXTENSION: &str = "aivault";
pub const ARCHIVE_FORMAT: &str = "chatistory.aivault";
pub const ARCHIVE_VERSION: u32 = 1;

const MAX_ARCHIVE_ENTRY_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_ARCHIVE_TOTAL_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const MAX_REPORTED_WARNINGS: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveManifest {
    pub format: String,
    pub archive_version: u32,
    pub exported_at: i64,
    pub app_version: String,
    pub vault_id: Uuid,
    pub vault_format_version: u32,
    pub schema_version: i64,
    pub conversations: i64,
    pub messages: i64,
    pub assets: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveReport {
    pub path: String,
    pub conversations: i64,
    pub messages: i64,
    pub assets: i64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MergeReport {
    pub source_path: String,
    pub source_kind: String,
    pub source_vault_id: Option<String>,
    pub conversations_seen: usize,
    pub conversations_added: usize,
    pub conversations_updated: usize,
    pub messages_added: usize,
    pub messages_updated: usize,
    pub assets_added: usize,
    pub assets_deduplicated: usize,
    pub skipped: usize,
    pub warnings: Vec<String>,
}

impl MergeReport {
    fn warn(&mut self, message: impl Into<String>) {
        if self.warnings.len() < MAX_REPORTED_WARNINGS {
            self.warnings.push(message.into());
        }
    }
}

/// Export the currently open vault to a portable `.aivault` ZIP archive.
pub fn export_vault(vault: &Vault, destination: &Path) -> Result<ArchiveReport> {
    if destination.as_os_str().is_empty() {
        return Err(ChatistoryError::InvalidPayload(
            "export destination must not be empty".to_string(),
        ));
    }

    let target = export_target(destination)?;
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|error| ChatistoryError::io(parent, error))?;
        }
    }

    // Hold the vault open while snapshotting: the caller owns the vault lock
    // for the duration of the export, and the checkpoint flushes WAL pages.
    vault.checkpoint()?;

    let stats = vault.db().stats()?;
    let manifest = ArchiveManifest {
        format: ARCHIVE_FORMAT.to_string(),
        archive_version: ARCHIVE_VERSION,
        exported_at: now_millis(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        vault_id: vault.meta().vault_id,
        vault_format_version: vault.meta().format_version,
        schema_version: vault.meta().schema_version,
        conversations: stats.conversations,
        messages: stats.messages,
        assets: stats.assets,
    };

    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("chatistory.aivault");
    let parent = target
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let temporary = parent.join(format!(".{file_name}.{}.tmp", Uuid::now_v7()));

    let result = (|| -> Result<()> {
        let file =
            File::create(&temporary).map_err(|error| ChatistoryError::io(&temporary, error))?;
        let mut writer = ZipWriter::new(file);
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .unix_permissions(0o644);

        writer
            .start_file("manifest.json", options)
            .map_err(|error| ChatistoryError::Other(format!("zip error: {error}")))?;
        writer
            .write_all(&serde_json::to_vec_pretty(&manifest)?)
            .map_err(archive_io)?;
        writer.write_all(b"\n").map_err(archive_io)?;

        let meta_bytes = fs::read(vault.root().join(VAULT_META_FILE))
            .map_err(|error| ChatistoryError::io(vault.root().join(VAULT_META_FILE), error))?;
        writer
            .start_file(VAULT_META_FILE, options)
            .map_err(|error| ChatistoryError::Other(format!("zip error: {error}")))?;
        writer.write_all(&meta_bytes).map_err(archive_io)?;

        writer
            .start_file(VAULT_DB_FILE, options)
            .map_err(|error| ChatistoryError::Other(format!("zip error: {error}")))?;
        let db_file_path = vault.root().join(VAULT_DB_FILE);
        let mut db_file =
            File::open(&db_file_path).map_err(|error| ChatistoryError::io(&db_file_path, error))?;
        io::copy(&mut db_file, &mut writer).map_err(archive_io)?;

        let assets_root = vault.assets_dir();
        let mut asset_files = Vec::new();
        if assets_root.is_dir() {
            for entry in WalkDir::new(&assets_root).follow_links(false) {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        return Err(ChatistoryError::Other(format!(
                            "could not walk assets: {error}"
                        )))
                    }
                };
                if !entry.file_type().is_file() {
                    continue;
                }
                if let Some(name) = entry.file_name().to_str() {
                    if name.ends_with(".tmp") || name.starts_with('.') {
                        continue;
                    }
                }
                let relative = entry
                    .path()
                    .strip_prefix(vault.root())
                    .map_err(|_| ChatistoryError::UnsafePath(entry.path().display().to_string()))?
                    .components()
                    .map(|component| component.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                is_safe_relative_path(&relative)?;
                if relative.starts_with(&format!("{ASSETS_DIR}/")) {
                    asset_files.push((relative, entry.path().to_path_buf()));
                }
            }
        }
        asset_files.sort_by(|left, right| left.0.cmp(&right.0));

        for (relative, absolute) in asset_files {
            writer
                .start_file(&relative, options)
                .map_err(|error| ChatistoryError::Other(format!("zip error: {error}")))?;
            let mut source =
                File::open(&absolute).map_err(|error| ChatistoryError::io(&absolute, error))?;
            io::copy(&mut source, &mut writer).map_err(archive_io)?;
        }

        let mut file = writer
            .finish()
            .map_err(|error| ChatistoryError::Other(format!("zip error: {error}")))?;
        file.flush().map_err(archive_io)?;
        file.sync_all().map_err(archive_io)?;
        Ok(())
    })();

    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }

    replace_file(&temporary, &target)?;

    let bytes = fs::metadata(&target)
        .map_err(|error| ChatistoryError::io(&target, error))?
        .len();

    Ok(ArchiveReport {
        path: target.display().to_string(),
        conversations: stats.conversations,
        messages: stats.messages,
        assets: stats.assets,
        bytes,
    })
}

fn export_target(destination: &Path) -> Result<PathBuf> {
    if destination.is_dir() {
        let suffix = Uuid::now_v7().simple().to_string();
        let name = format!("chatistory-{}.{AIVAULT_EXTENSION}", &suffix[..8]);
        return Ok(destination.join(name));
    }

    let has_extension = destination
        .extension()
        .and_then(|value| value.to_str())
        .is_some();
    if has_extension {
        Ok(destination.to_path_buf())
    } else {
        let name = destination
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("chatistory");
        Ok(destination.with_file_name(format!("{name}.{AIVAULT_EXTENSION}")))
    }
}

fn replace_file(source: &Path, target: &Path) -> Result<()> {
    match fs::rename(source, target) {
        Ok(()) => Ok(()),
        Err(_) => {
            if target.exists() {
                fs::remove_file(target).map_err(|error| ChatistoryError::io(target, error))?;
            }
            fs::rename(source, target).map_err(|error| {
                let _ = fs::remove_file(source);
                ChatistoryError::io(target, error)
            })
        }
    }
}

struct ExtractedSource {
    root: PathBuf,
    kind: &'static str,
    vault_id: Option<String>,
    _temp: Option<TempDir>,
}

fn prepare_source(source: &Path) -> Result<ExtractedSource> {
    if source.is_file() {
        let temp = tempfile::tempdir().map_err(|error| {
            ChatistoryError::Other(format!("could not create temp dir: {error}"))
        })?;
        extract_archive(source, temp.path())?;
        let vault_id = read_source_vault_id(temp.path()).ok();
        return Ok(ExtractedSource {
            root: temp.path().to_path_buf(),
            kind: "archive",
            vault_id,
            _temp: Some(temp),
        });
    }

    if source.is_dir() {
        let canonical =
            fs::canonicalize(source).map_err(|error| ChatistoryError::io(source, error))?;
        let vault_id = read_source_vault_id(&canonical).ok();
        return Ok(ExtractedSource {
            root: canonical,
            kind: "directory",
            vault_id,
            _temp: None,
        });
    }

    Err(ChatistoryError::NotFound(source.display().to_string()))
}

fn extract_archive(archive_path: &Path, target_root: &Path) -> Result<()> {
    let file =
        File::open(archive_path).map_err(|error| ChatistoryError::io(archive_path, error))?;
    let mut archive = ZipArchive::new(file).map_err(|error| {
        ChatistoryError::InvalidPayload(format!(
            "{} is not a valid .aivault zip archive: {error}",
            archive_path.display()
        ))
    })?;

    let mut total_written: u64 = 0;
    let mut has_meta = false;
    let mut has_db = false;

    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| ChatistoryError::InvalidPayload(format!("zip error: {error}")))?;
        if entry.is_dir() {
            continue;
        }

        let raw_name = entry.name().replace('\\', "/");
        let allowed = raw_name == "manifest.json"
            || raw_name == VAULT_META_FILE
            || raw_name == VAULT_DB_FILE
            || raw_name.starts_with(&format!("{ASSETS_DIR}/"));
        if !allowed {
            continue;
        }
        is_safe_relative_path(&raw_name)?;

        let declared_size = entry.size();
        if declared_size > MAX_ARCHIVE_ENTRY_BYTES {
            return Err(ChatistoryError::InvalidPayload(format!(
                "archive entry {raw_name} is too large ({declared_size} bytes)"
            )));
        }
        let remaining = MAX_ARCHIVE_TOTAL_BYTES.saturating_sub(total_written);
        let entry_cap = MAX_ARCHIVE_ENTRY_BYTES.min(remaining);

        let destination = target_root.join(&raw_name);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|error| ChatistoryError::io(parent, error))?;
        }
        let mut output =
            File::create(&destination).map_err(|error| ChatistoryError::io(&destination, error))?;
        let mut limited = entry.by_ref().take(entry_cap.saturating_add(1));
        let copied = io::copy(&mut limited, &mut output).map_err(archive_io)?;
        if copied > MAX_ARCHIVE_ENTRY_BYTES {
            return Err(ChatistoryError::InvalidPayload(format!(
                "archive entry {raw_name} exceeds the size limit"
            )));
        }
        total_written = total_written.saturating_add(copied);
        if total_written > MAX_ARCHIVE_TOTAL_BYTES {
            return Err(ChatistoryError::InvalidPayload(
                "archive expands beyond the size limit".to_string(),
            ));
        }

        if raw_name == VAULT_META_FILE {
            has_meta = true;
        } else if raw_name == VAULT_DB_FILE {
            has_db = true;
        }
    }

    if !has_meta || !has_db {
        return Err(ChatistoryError::InvalidPayload(
            "archive is missing vault.meta.json or vault.db".to_string(),
        ));
    }

    if let Ok(contents) = fs::read_to_string(target_root.join("manifest.json")) {
        let manifest: ArchiveManifest = serde_json::from_str(&contents).map_err(|error| {
            ChatistoryError::InvalidPayload(format!("archive manifest is invalid: {error}"))
        })?;
        if manifest.format != ARCHIVE_FORMAT {
            return Err(ChatistoryError::InvalidPayload(format!(
                "unsupported archive format {:?}",
                manifest.format
            )));
        }
        if manifest.archive_version > ARCHIVE_VERSION {
            return Err(ChatistoryError::UnsupportedSchema {
                found: manifest.archive_version as i64,
                supported: ARCHIVE_VERSION as i64,
            });
        }
        if manifest.schema_version > LATEST_SCHEMA_VERSION {
            return Err(ChatistoryError::UnsupportedSchema {
                found: manifest.schema_version,
                supported: LATEST_SCHEMA_VERSION,
            });
        }
    }

    Ok(())
}

fn read_source_vault_id(root: &Path) -> Result<String> {
    let contents = fs::read_to_string(root.join(VAULT_META_FILE))
        .map_err(|error| ChatistoryError::io(root.join(VAULT_META_FILE), error))?;
    let value: serde_json::Value = serde_json::from_str(&contents)?;
    value
        .get("vaultId")
        .and_then(|value| value.as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            ChatistoryError::InvalidPayload("source vault.meta.json has no vaultId".to_string())
        })
}

struct SrcConversation {
    id: String,
    platform: String,
    source_type: String,
    external_id: String,
    title: String,
    model_slug: Option<String>,
    workspace_path: Option<String>,
    created_at: i64,
    updated_at: i64,
    archived_at: Option<i64>,
    metadata_json: String,
}

struct SrcMessage {
    id: String,
    external_message_id: String,
    parent_message_id: Option<String>,
    role: String,
    content_markdown: String,
    thinking_markdown: Option<String>,
    model_slug: Option<String>,
    created_at: i64,
    raw_payload_json: Option<String>,
}

struct SrcAsset {
    id: String,
    message_id: Option<String>,
    asset_type: String,
    mime_type: String,
    original_filename: Option<String>,
    relative_path: String,
    source_url: Option<String>,
    sha256: String,
    created_at: i64,
}

struct TargetConversation {
    id: String,
    title: String,
    model_slug: Option<String>,
    workspace_path: Option<String>,
    updated_at: i64,
    archived_at: Option<i64>,
    metadata_json: String,
}

struct TargetMessage {
    id: String,
    parent_message_id: Option<String>,
    role: String,
    content_markdown: String,
    thinking_markdown: Option<String>,
    model_slug: Option<String>,
    created_at: i64,
    raw_payload_json: Option<String>,
}

/// Merge an `.aivault` archive (or another raw vault directory) into `vault`.
pub fn merge_vault(source: &Path, vault: &Vault) -> Result<MergeReport> {
    let prepared = prepare_source(source)?;
    let source_root = prepared.root.as_path();
    let meta_path = source_root.join(VAULT_META_FILE);
    let db_path = source_root.join(VAULT_DB_FILE);

    if !meta_path.is_file() || !db_path.is_file() {
        return Err(ChatistoryError::InvalidPayload(format!(
            "{} is not an Chatistory vault or .aivault archive",
            source.display()
        )));
    }

    let inspection = crate::db::Database::inspect(&db_path)?;
    if !inspection.integrity_ok {
        return Err(ChatistoryError::InvalidPayload(format!(
            "source database failed integrity check: {}",
            inspection.integrity_message
        )));
    }
    if inspection.schema_version > LATEST_SCHEMA_VERSION {
        return Err(ChatistoryError::UnsupportedSchema {
            found: inspection.schema_version,
            supported: LATEST_SCHEMA_VERSION,
        });
    }
    if !inspection.unsafe_asset_paths.is_empty() {
        return Err(ChatistoryError::InvalidPayload(format!(
            "source database contains unsafe asset paths: {}",
            inspection.unsafe_asset_paths.join(", ")
        )));
    }

    let source_db = crate::watchers::common::ReadOnlyDb::open(&db_path)?;
    let source_conn = &source_db.conn;

    let mut report = MergeReport {
        source_path: source.display().to_string(),
        source_kind: prepared.kind.to_string(),
        source_vault_id: prepared.vault_id.clone(),
        conversations_seen: 0,
        conversations_added: 0,
        conversations_updated: 0,
        messages_added: 0,
        messages_updated: 0,
        assets_added: 0,
        assets_deduplicated: 0,
        skipped: 0,
        warnings: Vec::new(),
    };

    let conversations = load_source_conversations(&source_conn)?;
    report.conversations_seen = conversations.len();

    let target_root = vault.root().to_path_buf();

    vault.db().with_transaction(|transaction| {
        for conversation in &conversations {
            let messages = match load_source_messages(&source_conn, &conversation.id) {
                Ok(messages) => messages,
                Err(error) => {
                    report.skipped += 1;
                    report.warn(format!(
                        "conversation {}: could not read messages: {error}",
                        conversation.external_id
                    ));
                    continue;
                }
            };
            let assets = match load_source_assets(&source_conn, &conversation.id) {
                Ok(assets) => assets,
                Err(error) => {
                    report.skipped += 1;
                    report.warn(format!(
                        "conversation {}: could not read assets: {error}",
                        conversation.external_id
                    ));
                    continue;
                }
            };

            let existing: Option<TargetConversation> = transaction
                .query_row(
                    "SELECT id, title, model_slug, workspace_path, updated_at, archived_at, metadata_json
                     FROM conversations
                     WHERE platform = ?1 AND external_id = ?2",
                    params![conversation.platform, conversation.external_id],
                    |row| {
                        Ok(TargetConversation {
                            id: row.get(0)?,
                            title: row.get(1)?,
                            model_slug: row.get(2)?,
                            workspace_path: row.get(3)?,
                            updated_at: row.get(4)?,
                            archived_at: row.get(5)?,
                            metadata_json: row.get(6)?,
                        })
                    },
                )
                .optional()?;

            let (target_conversation_id, source_wins) = match existing {
                Some(existing) => {
                    let source_wins = conversation.updated_at > existing.updated_at
                        || (conversation.updated_at == existing.updated_at
                            && (conversation.title.len() > existing.title.len()
                                || (conversation.title.len() == existing.title.len()
                                    && conversation.metadata_json > existing.metadata_json)));
                    let next_updated_at = existing.updated_at.max(conversation.updated_at);
                    let next_title = if source_wins {
                        conversation.title.clone()
                    } else {
                        existing.title.clone()
                    };
                    let next_model = if source_wins {
                        conversation.model_slug.clone()
                    } else {
                        existing.model_slug.clone()
                    };
                    let next_workspace = if source_wins {
                        conversation.workspace_path.clone()
                    } else {
                        existing.workspace_path.clone()
                    };
                    let next_archived = if source_wins {
                        conversation.archived_at
                    } else {
                        existing.archived_at
                    };
                    let next_metadata = if source_wins {
                        conversation.metadata_json.clone()
                    } else {
                        existing.metadata_json.clone()
                    };
                    let changed = next_updated_at != existing.updated_at
                        || next_title != existing.title
                        || next_model != existing.model_slug
                        || next_workspace != existing.workspace_path
                        || next_archived != existing.archived_at
                        || next_metadata != existing.metadata_json;
                    if changed {
                        transaction.execute(
                            "UPDATE conversations
                             SET title = ?1, model_slug = ?2, workspace_path = ?3,
                                 updated_at = ?4, archived_at = ?5, metadata_json = ?6
                             WHERE id = ?7",
                            params![
                                next_title,
                                next_model,
                                next_workspace,
                                next_updated_at,
                                next_archived,
                                next_metadata,
                                existing.id,
                            ],
                        )?;
                        report.conversations_updated += 1;
                    }
                    (existing.id, source_wins)
                }
                None => {
                    let id_taken: bool = transaction.query_row(
                        "SELECT EXISTS(SELECT 1 FROM conversations WHERE id = ?1)",
                        params![conversation.id],
                        |row| row.get(0),
                    )?;
                    let target_id = if id_taken {
                        Uuid::now_v7().to_string()
                    } else {
                        conversation.id.clone()
                    };
                    transaction.execute(
                        "INSERT INTO conversations (
                            id, platform, source_type, external_id, title, model_slug,
                            workspace_path, created_at, updated_at, archived_at, metadata_json
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                        params![
                            target_id,
                            conversation.platform,
                            conversation.source_type,
                            conversation.external_id,
                            conversation.title,
                            conversation.model_slug,
                            conversation.workspace_path,
                            conversation.created_at,
                            conversation.updated_at,
                            conversation.archived_at,
                            conversation.metadata_json,
                        ],
                    )?;
                    report.conversations_added += 1;
                    (target_id, true)
                }
            };

            // Load existing target messages keyed by external id.
            let mut existing_messages: HashMap<String, TargetMessage> = HashMap::new();
            {
                let mut statement = transaction.prepare(
                    "SELECT external_message_id, id, parent_message_id, role, content_markdown,
                            thinking_markdown, model_slug, created_at, raw_payload_json
                     FROM messages
                     WHERE conversation_id = ?1",
                )?;
                let rows = statement.query_map(params![target_conversation_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        TargetMessage {
                            id: row.get(1)?,
                            parent_message_id: row.get(2)?,
                            role: row.get(3)?,
                            content_markdown: row.get(4)?,
                            thinking_markdown: row.get(5)?,
                            model_slug: row.get(6)?,
                            created_at: row.get(7)?,
                            raw_payload_json: row.get(8)?,
                        },
                    ))
                })?;
                for row in rows {
                    let (external_id, message) = row?;
                    existing_messages.insert(external_id, message);
                }
            }

            // Pass 1: map every source message id to a target message id.
            let mut id_map: HashMap<String, String> = HashMap::new();
            let mut missing: Vec<&SrcMessage> = Vec::new();
            for message in &messages {
                if let Some(existing) = existing_messages.get(&message.external_message_id) {
                    id_map.insert(message.id.clone(), existing.id.clone());
                } else {
                    let id_taken: bool = transaction.query_row(
                        "SELECT EXISTS(SELECT 1 FROM messages WHERE id = ?1)",
                        params![message.id],
                        |row| row.get(0),
                    )?;
                    let target_id = if id_taken {
                        Uuid::now_v7().to_string()
                    } else {
                        message.id.clone()
                    };
                    id_map.insert(message.id.clone(), target_id);
                    missing.push(message);
                }
            }

            // Pass 2: insert missing messages with resolved parent links.
            for message in missing {
                let target_id = id_map
                    .get(&message.id)
                    .cloned()
                    .expect("message id was mapped");
                let parent = message
                    .parent_message_id
                    .as_ref()
                    .and_then(|parent| id_map.get(parent))
                    .cloned();
                transaction.execute(
                    "INSERT INTO messages (
                        id, conversation_id, external_message_id, parent_message_id,
                        role, content_markdown, thinking_markdown, model_slug,
                        created_at, raw_payload_json
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![
                        target_id,
                        target_conversation_id,
                        message.external_message_id,
                        parent,
                        message.role,
                        message.content_markdown,
                        message.thinking_markdown,
                        message.model_slug,
                        message.created_at,
                        message.raw_payload_json,
                    ],
                )?;
                report.messages_added += 1;
            }

            // Pass 3: update existing messages when the incoming snapshot wins.
            if source_wins {
                for message in &messages {
                    let Some(existing) = existing_messages.get(&message.external_message_id) else {
                        continue;
                    };
                    let parent = message
                        .parent_message_id
                        .as_ref()
                        .and_then(|parent| id_map.get(parent))
                        .cloned();
                    let next_parent = parent.or_else(|| existing.parent_message_id.clone());
                    let changed = existing.parent_message_id != next_parent
                        || existing.role != message.role
                        || existing.content_markdown != message.content_markdown
                        || existing.thinking_markdown != message.thinking_markdown
                        || existing.model_slug != message.model_slug
                        || existing.created_at != message.created_at
                        || existing.raw_payload_json != message.raw_payload_json;
                    if changed {
                        transaction.execute(
                            "UPDATE messages
                             SET parent_message_id = ?1, role = ?2, content_markdown = ?3,
                                 thinking_markdown = ?4, model_slug = ?5, created_at = ?6,
                                 raw_payload_json = ?7
                             WHERE id = ?8",
                            params![
                                next_parent,
                                message.role,
                                message.content_markdown,
                                message.thinking_markdown,
                                message.model_slug,
                                message.created_at,
                                message.raw_payload_json,
                                existing.id,
                            ],
                        )?;
                        report.messages_updated += 1;
                    }
                }
            }

            // Assets: dedupe by (conversation, sha256), verify bytes and copy.
            for asset in &assets {
                let sha256 = asset.sha256.trim().to_ascii_lowercase();
                if sha256.len() != 64
                    || !sha256
                        .chars()
                        .all(|character| character.is_ascii_hexdigit())
                {
                    report.skipped += 1;
                    report.warn(format!(
                        "conversation {}: asset {} has an invalid sha256",
                        conversation.external_id, asset.id
                    ));
                    continue;
                }

                let target_message_id = asset
                    .message_id
                    .as_ref()
                    .and_then(|message_id| id_map.get(message_id))
                    .cloned();

                // 1) Exact match on (conversation, sha256, message_id) -> already present.
                let exact_match: Option<String> = transaction
                    .query_row(
                        "SELECT id FROM assets
                         WHERE conversation_id = ?1 AND sha256 = ?2 AND message_id IS ?3
                         LIMIT 1",
                        params![target_conversation_id, sha256, target_message_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if exact_match.is_some() {
                    report.assets_deduplicated += 1;
                    continue;
                }

                // 2) Existing row with same bytes in this conversation (maybe NULL message_id).
                let existing_asset: Option<(String, Option<String>, String, i64)> = transaction
                    .query_row(
                        "SELECT id, message_id, relative_path, byte_size FROM assets
                         WHERE conversation_id = ?1 AND sha256 = ?2
                         ORDER BY created_at ASC, id ASC LIMIT 1",
                        params![target_conversation_id, sha256],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                    )
                    .optional()?;

                if let Some((existing_id, existing_message_id, existing_rel_path, existing_size)) =
                    existing_asset
                {
                    if existing_message_id.is_none() {
                        if let Some(message_id) = target_message_id {
                            transaction.execute(
                                "UPDATE assets SET message_id = ?1 WHERE id = ?2",
                                params![message_id, existing_id],
                            )?;
                        }
                        report.assets_deduplicated += 1;
                        continue;
                    }
                    // Different message in the same conversation shares identical bytes:
                    // reuse the on-disk file and insert a new DB row linking this message.
                    let mime_type = if asset.mime_type.trim().is_empty() {
                        "application/octet-stream".to_string()
                    } else {
                        asset.mime_type.trim().to_ascii_lowercase()
                    };
                    let id_taken: bool = transaction.query_row(
                        "SELECT EXISTS(SELECT 1 FROM assets WHERE id = ?1)",
                        params![asset.id],
                        |row| row.get(0),
                    )?;
                    let target_asset_id = if id_taken {
                        Uuid::now_v7().to_string()
                    } else {
                        asset.id.clone()
                    };
                    transaction.execute(
                        "INSERT INTO assets (
                            id, conversation_id, message_id, asset_type, mime_type,
                            original_filename, relative_path, source_url, sha256,
                            byte_size, download_status, created_at
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'completed', ?11)",
                        params![
                            target_asset_id,
                            target_conversation_id,
                            target_message_id,
                            asset.asset_type,
                            mime_type,
                            asset.original_filename,
                            existing_rel_path,
                            asset.source_url,
                            sha256,
                            existing_size,
                            asset.created_at,
                        ],
                    )?;
                    report.assets_added += 1;
                    continue;
                }

                let source_relative = match is_safe_relative_path(&asset.relative_path) {
                    Ok(()) if asset.relative_path.starts_with(&format!("{ASSETS_DIR}/")) => {
                        asset.relative_path.clone()
                    }
                    _ => {
                        report.skipped += 1;
                        report.warn(format!(
                            "conversation {}: asset {} uses an unsafe path",
                            conversation.external_id, asset.id
                        ));
                        continue;
                    }
                };
                let source_path = match resolve_asset_path(source_root, &source_relative) {
                    Ok(path) => path,
                    Err(error) => {
                        report.skipped += 1;
                        report.warn(format!(
                            "conversation {}: asset {} path rejected: {error}",
                            conversation.external_id, asset.id
                        ));
                        continue;
                    }
                };
                let bytes = match fs::read(&source_path) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        report.skipped += 1;
                        report.warn(format!(
                            "conversation {}: asset {} file is missing ({error})",
                            conversation.external_id, asset.id
                        ));
                        continue;
                    }
                };
                if sha256_hex(&bytes) != sha256 {
                    report.skipped += 1;
                    report.warn(format!(
                        "conversation {}: asset {} failed SHA-256 verification",
                        conversation.external_id, asset.id
                    ));
                    continue;
                }

                let mime_type = if asset.mime_type.trim().is_empty() {
                    "application/octet-stream".to_string()
                } else {
                    asset.mime_type.trim().to_ascii_lowercase()
                };
                let relative_path = match asset_relative_path(
                    &conversation.platform,
                    &target_conversation_id,
                    &sha256,
                    &mime_type,
                ) {
                    Ok(path) => path,
                    Err(error) => {
                        report.skipped += 1;
                        report.warn(format!(
                            "conversation {}: asset {} path could not be built: {error}",
                            conversation.external_id, asset.id
                        ));
                        continue;
                    }
                };
                let target_path = resolve_asset_path(&target_root, &relative_path)?;
                if let Err(error) = write_asset_file(&target_path, &bytes) {
                    report.skipped += 1;
                    report.warn(format!(
                        "conversation {}: asset {} could not be written: {error}",
                        conversation.external_id, asset.id
                    ));
                    continue;
                }

                let id_taken: bool = transaction.query_row(
                    "SELECT EXISTS(SELECT 1 FROM assets WHERE id = ?1)",
                    params![asset.id],
                    |row| row.get(0),
                )?;
                let target_asset_id = if id_taken {
                    Uuid::now_v7().to_string()
                } else {
                    asset.id.clone()
                };
                let byte_size = i64::try_from(bytes.len()).unwrap_or(i64::MAX);
                transaction.execute(
                    "INSERT INTO assets (
                        id, conversation_id, message_id, asset_type, mime_type,
                        original_filename, relative_path, source_url, sha256,
                        byte_size, download_status, created_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'completed', ?11)",
                    params![
                        target_asset_id,
                        target_conversation_id,
                        target_message_id,
                        asset.asset_type,
                        mime_type,
                        asset.original_filename,
                        relative_path,
                        asset.source_url,
                        sha256,
                        byte_size,
                        asset.created_at,
                    ],
                )?;
                report.assets_added += 1;
            }
        }
        Ok(())
    })?;

    Ok(report)
}

fn load_source_conversations(connection: &Connection) -> Result<Vec<SrcConversation>> {
    let mut statement = connection.prepare(
        "SELECT id, platform, source_type, external_id, title, model_slug,
                workspace_path, created_at, updated_at, archived_at, metadata_json
         FROM conversations
         ORDER BY platform ASC, external_id ASC, id ASC",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(SrcConversation {
            id: row.get(0)?,
            platform: row.get(1)?,
            source_type: row.get(2)?,
            external_id: row.get(3)?,
            title: row.get(4)?,
            model_slug: row.get(5)?,
            workspace_path: row.get(6)?,
            created_at: row.get(7)?,
            updated_at: row.get(8)?,
            archived_at: row.get(9)?,
            metadata_json: row.get(10)?,
        })
    })?;
    let mut conversations = Vec::new();
    for row in rows {
        conversations.push(row?);
    }
    Ok(conversations)
}

fn load_source_messages(connection: &Connection, conversation_id: &str) -> Result<Vec<SrcMessage>> {
    let mut statement = connection.prepare(
        "SELECT id, external_message_id, parent_message_id, role, content_markdown,
                thinking_markdown, model_slug, created_at, raw_payload_json
         FROM messages
         WHERE conversation_id = ?1
         ORDER BY created_at ASC, external_message_id ASC, id ASC",
    )?;
    let rows = statement.query_map(params![conversation_id], |row| {
        Ok(SrcMessage {
            id: row.get(0)?,
            external_message_id: row.get(1)?,
            parent_message_id: row.get(2)?,
            role: row.get(3)?,
            content_markdown: row.get(4)?,
            thinking_markdown: row.get(5)?,
            model_slug: row.get(6)?,
            created_at: row.get(7)?,
            raw_payload_json: row.get(8)?,
        })
    })?;
    let mut messages = Vec::new();
    for row in rows {
        messages.push(row?);
    }
    Ok(messages)
}

fn load_source_assets(connection: &Connection, conversation_id: &str) -> Result<Vec<SrcAsset>> {
    let mut statement = connection.prepare(
        "SELECT id, message_id, asset_type, mime_type, original_filename, relative_path,
                source_url, sha256, created_at
         FROM assets
         WHERE conversation_id = ?1
         ORDER BY created_at ASC, sha256 ASC, id ASC",
    )?;
    let rows = statement.query_map(params![conversation_id], |row| {
        Ok(SrcAsset {
            id: row.get(0)?,
            message_id: row.get(1)?,
            asset_type: row.get(2)?,
            mime_type: row.get(3)?,
            original_filename: row.get(4)?,
            relative_path: row.get(5)?,
            source_url: row.get(6)?,
            sha256: row.get(7)?,
            created_at: row.get(8)?,
        })
    })?;
    let mut assets = Vec::new();
    for row in rows {
        assets.push(row?);
    }
    Ok(assets)
}

fn archive_io(error: io::Error) -> ChatistoryError {
    ChatistoryError::Other(format!("archive I/O error: {error}"))
}

fn write_asset_file(target: &Path, bytes: &[u8]) -> Result<()> {
    if let Ok(metadata) = fs::metadata(target) {
        if metadata.len() == bytes.len() as u64 {
            if let Ok(existing) = fs::read(target) {
                if sha256_hex(&existing) == sha256_hex(bytes) {
                    return Ok(());
                }
            }
        }
    }

    let parent = target
        .parent()
        .ok_or_else(|| ChatistoryError::UnsafePath(target.display().to_string()))?;
    fs::create_dir_all(parent).map_err(|error| ChatistoryError::io(parent, error))?;
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("asset");
    let temporary = parent.join(format!(".{file_name}.{}.tmp", Uuid::now_v7()));

    {
        let mut file =
            File::create(&temporary).map_err(|error| ChatistoryError::io(&temporary, error))?;
        file.write_all(bytes)
            .map_err(|error| ChatistoryError::io(&temporary, error))?;
        file.sync_all()
            .map_err(|error| ChatistoryError::io(&temporary, error))?;
    }

    replace_file(&temporary, target)
}
