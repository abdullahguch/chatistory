//! Asset persistence and SHA-256 deduplication.
//!
//! Provider media URLs are ephemeral, so every asset referenced by an ingest
//! payload is written into the vault immediately. Files are content-addressed
//! (`assets/<platform>/<conversation>/<sha256>.<ext>`) and duplicate bytes in the
//! same conversation reuse a single row and a single file.

use std::fs;
use std::io::Write;
use std::path::Path;

use rusqlite::{params, OptionalExtension, Transaction};
use serde::Serialize;
use uuid::Uuid;

use crate::db::Database;
use crate::error::{ChatistoryError, Result};
use crate::util::{now_millis, sha256_hex};
use crate::vault::{asset_relative_path, resolve_asset_path, Vault};

use super::types::{AssetType, IngestConversationPayload};

/// Metadata required to persist one asset row.
pub struct NewAsset<'a> {
    pub conversation_id: &'a str,
    pub message_id: Option<&'a str>,
    pub asset_type: AssetType,
    pub mime_type: &'a str,
    pub original_filename: Option<&'a str>,
    pub source_url: Option<&'a str>,
}

/// A persisted (or deduplicated) asset, returned by the upload endpoint.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StoredAsset {
    pub asset_id: String,
    pub conversation_id: String,
    pub message_id: Option<String>,
    pub asset_type: AssetType,
    pub mime_type: String,
    pub original_filename: Option<String>,
    pub relative_path: String,
    pub source_url: Option<String>,
    pub sha256: String,
    pub byte_size: i64,
    pub created_at: i64,
    /// `true` when identical bytes already existed in this conversation.
    pub deduplicated: bool,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AssetReport {
    pub stored: usize,
    pub deduplicated: usize,
    pub failed: usize,
    pub errors: Vec<String>,
}

/// Bytes prepared for an asset reference before the blocking database phase.
#[derive(Debug, Clone)]
pub enum PreparedAssetContent {
    Bytes {
        bytes: Vec<u8>,
        /// MIME type reported by the remote server, when it differs.
        mime_type: Option<String>,
    },
    /// The bytes were uploaded earlier through `/v1/ingest/asset`.
    PreUploaded {
        sha256: String,
    },
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct PreparedAsset {
    pub message_index: usize,
    pub asset_index: usize,
    pub content: PreparedAssetContent,
}

struct ExistingAsset {
    id: String,
    message_id: Option<String>,
    relative_path: String,
    sha256: String,
    byte_size: i64,
    asset_type: String,
    mime_type: String,
    original_filename: Option<String>,
    source_url: Option<String>,
    created_at: i64,
}

impl ExistingAsset {
    fn into_stored(self, conversation_id: &str, deduplicated: bool) -> StoredAsset {
        StoredAsset {
            asset_id: self.id,
            conversation_id: conversation_id.to_string(),
            message_id: self.message_id,
            asset_type: AssetType::parse(&self.asset_type)
                .unwrap_or_else(|| AssetType::from_mime(&self.mime_type)),
            mime_type: self.mime_type,
            original_filename: self.original_filename,
            relative_path: self.relative_path,
            source_url: self.source_url,
            sha256: self.sha256,
            byte_size: self.byte_size,
            created_at: self.created_at,
            deduplicated,
        }
    }
}

/// Store asset bytes, deduplicating by `(conversation_id, sha256)`.
///
/// The transaction also guards the filesystem write so two concurrent uploads
/// of the same bytes cannot insert duplicate rows.
pub fn store_asset_bytes(
    database: &Database,
    vault_root: &Path,
    asset: NewAsset<'_>,
    bytes: &[u8],
) -> Result<StoredAsset> {
    let sha256 = sha256_hex(bytes);
    let mime_type = normalize_mime(asset.mime_type)?;
    let original_filename = sanitize_filename(asset.original_filename);
    let source_url = sanitize_source_url(asset.source_url)?;
    let byte_size = i64::try_from(bytes.len()).unwrap_or(i64::MAX);

    database.with_transaction(|transaction| {
        let platform = conversation_platform(transaction, asset.conversation_id)?;

        if let Some(message_id) = asset.message_id {
            ensure_message_exists(transaction, asset.conversation_id, message_id)?;
        }

        if let Some(existing) = find_existing_asset_for_message(
            transaction,
            asset.conversation_id,
            asset.message_id,
            &sha256,
        )? {
            let mut existing = existing;
            if let Some(message_id) = asset.message_id {
                if existing.message_id.is_none() {
                    transaction.execute(
                        "UPDATE assets SET message_id = ?1 WHERE id = ?2",
                        params![message_id, existing.id],
                    )?;
                    existing.message_id = Some(message_id.to_string());
                }
            }
            return Ok(existing.into_stored(asset.conversation_id, true));
        }

        let reusable = find_existing_asset(transaction, asset.conversation_id, &sha256)?;
        let (relative_path, effective_mime, effective_byte_size) = match &reusable {
            Some(existing) => {
                let target = resolve_asset_path(vault_root, &existing.relative_path)?;
                if !target.is_file() {
                    write_asset_file(&target, bytes)?;
                }
                (
                    existing.relative_path.clone(),
                    if mime_type == "application/octet-stream" {
                        existing.mime_type.clone()
                    } else {
                        mime_type.clone()
                    },
                    existing.byte_size,
                )
            }
            None => {
                let relative_path =
                    asset_relative_path(&platform, asset.conversation_id, &sha256, &mime_type)?;
                let target = resolve_asset_path(vault_root, &relative_path)?;
                write_asset_file(&target, bytes)?;
                (relative_path, mime_type.clone(), byte_size)
            }
        };

        let id = Uuid::now_v7().to_string();
        let created_at = now_millis();

        transaction.execute(
            "INSERT INTO assets (
                id, conversation_id, message_id, asset_type, mime_type,
                original_filename, relative_path, source_url, sha256,
                byte_size, download_status, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'completed', ?11)",
            params![
                id,
                asset.conversation_id,
                asset.message_id,
                asset.asset_type.as_str(),
                effective_mime,
                original_filename,
                relative_path,
                source_url,
                sha256,
                effective_byte_size,
                created_at,
            ],
        )?;

        Ok(StoredAsset {
            asset_id: id,
            conversation_id: asset.conversation_id.to_string(),
            message_id: asset.message_id.map(str::to_string),
            asset_type: asset.asset_type,
            mime_type: effective_mime,
            original_filename,
            relative_path,
            source_url: source_url.clone(),
            sha256,
            byte_size: effective_byte_size,
            created_at,
            deduplicated: reusable.is_some(),
        })
    })
}

/// Decode a `data:[<mediatype>][;base64],<data>` URL into `(bytes, mime_type)`.
pub fn decode_data_url(url: &str) -> Option<(Vec<u8>, Option<String>)> {
    let rest = url.trim().strip_prefix("data:")?;
    let (header, data) = rest.split_once(',')?;
    let is_base64 = header
        .split(';')
        .any(|part| part.trim().eq_ignore_ascii_case("base64"));
    let mime = header
        .split(';')
        .next()
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.contains('/'))
        .map(str::to_string);

    let bytes = if is_base64 {
        crate::util::decode_base64(data)?
    } else {
        percent_decode(data)
    };
    Some((bytes, mime))
}

fn percent_decode(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(text) = std::str::from_utf8(&bytes[index + 1..index + 3]) {
                if let Ok(byte) = u8::from_str_radix(text, 16) {
                    output.push(byte);
                    index += 3;
                    continue;
                }
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    output
}

/// `(message_index, asset_index, url, asset_type)` describing a remote asset
/// that still needs to be downloaded over HTTP(S).
pub type RemoteAssetJob = (usize, usize, String, AssetType);

/// Prepare assets that do not require network downloads (`inline_text_content`,
/// `sha256` pre-uploads, and `data:` URLs). Returns `(local_prepared, remote_refs)`.
pub fn prepare_local_assets(
    payload: &IngestConversationPayload,
) -> (Vec<PreparedAsset>, Vec<RemoteAssetJob>) {
    let mut local = Vec::new();
    let mut remote = Vec::new();

    for (message_index, message) in payload.messages.iter().enumerate() {
        for (asset_index, asset) in message.assets.iter().enumerate() {
            if let Some(text) = &asset.inline_text_content {
                local.push(PreparedAsset {
                    message_index,
                    asset_index,
                    content: PreparedAssetContent::Bytes {
                        bytes: text.as_bytes().to_vec(),
                        mime_type: None,
                    },
                });
            } else if let Some(sha256) = &asset.sha256 {
                local.push(PreparedAsset {
                    message_index,
                    asset_index,
                    content: PreparedAssetContent::PreUploaded {
                        sha256: sha256.clone(),
                    },
                });
            } else if let Some(url) = &asset.source_url {
                if url.trim_start().starts_with("data:") {
                    match decode_data_url(url) {
                        Some((bytes, mime_type)) => local.push(PreparedAsset {
                            message_index,
                            asset_index,
                            content: PreparedAssetContent::Bytes { bytes, mime_type },
                        }),
                        None => local.push(PreparedAsset {
                            message_index,
                            asset_index,
                            content: PreparedAssetContent::Failed(
                                "invalid data: URL in asset source_url".to_string(),
                            ),
                        }),
                    }
                } else {
                    remote.push((message_index, asset_index, url.clone(), asset.asset_type));
                }
            } else {
                local.push(PreparedAsset {
                    message_index,
                    asset_index,
                    content: PreparedAssetContent::Failed(
                        "asset has no source_url, inline_text_content or sha256".to_string(),
                    ),
                });
            }
        }
    }

    (local, remote)
}

/// Persist every prepared asset belonging to an ingested payload.
///
/// This runs after [`super::process_payload`] so internal message IDs exist.
pub fn persist_payload_assets(
    vault: &Vault,
    payload: &IngestConversationPayload,
    prepared: &[PreparedAsset],
) -> Result<AssetReport> {
    let database = vault.db();
    let conversation_id = database.with_connection(|connection| {
        connection
            .query_row(
                "SELECT id FROM conversations WHERE platform = ?1 AND external_id = ?2",
                params![payload.platform.as_str(), payload.external_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .ok_or_else(|| {
                ChatistoryError::NotFound(format!(
                    "conversation {}:{}",
                    payload.platform, payload.external_id
                ))
            })
    })?;

    let mut report = AssetReport::default();

    for prepared_asset in prepared {
        let Some(message) = payload.messages.get(prepared_asset.message_index) else {
            report.failed += 1;
            report
                .errors
                .push("asset referenced a message outside the payload".to_string());
            continue;
        };
        let Some(asset_ref) = message.assets.get(prepared_asset.asset_index) else {
            report.failed += 1;
            report.errors.push(format!(
                "message {} referenced an asset outside its list",
                message.external_message_id
            ));
            continue;
        };

        let message_id = database.with_connection(|connection| {
            Ok(connection
                .query_row(
                    "SELECT id FROM messages WHERE conversation_id = ?1 AND external_message_id = ?2",
                    params![conversation_id, message.external_message_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?)
        })?;

        match &prepared_asset.content {
            PreparedAssetContent::Bytes { bytes, mime_type } => {
                let mime = mime_type
                    .as_deref()
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or(&asset_ref.mime_type);
                let new_asset = NewAsset {
                    conversation_id: &conversation_id,
                    message_id: message_id.as_deref(),
                    asset_type: asset_ref.asset_type,
                    mime_type: mime,
                    original_filename: asset_ref.original_filename.as_deref(),
                    source_url: asset_ref.source_url.as_deref(),
                };

                match store_asset_bytes(database, vault.root(), new_asset, bytes) {
                    Ok(stored) if stored.deduplicated => report.deduplicated += 1,
                    Ok(_) => report.stored += 1,
                    Err(error) => {
                        report.failed += 1;
                        report.errors.push(format!(
                            "message {} asset {}: {error}",
                            message.external_message_id, prepared_asset.asset_index
                        ));
                    }
                }
            }
            PreparedAssetContent::PreUploaded { sha256 } => {
                match attach_existing_asset(
                    database,
                    &conversation_id,
                    sha256,
                    message_id.as_deref(),
                ) {
                    Ok(()) => report.deduplicated += 1,
                    Err(error) => {
                        report.failed += 1;
                        report.errors.push(format!(
                            "message {} asset {}: {error}",
                            message.external_message_id, prepared_asset.asset_index
                        ));
                    }
                }
            }
            PreparedAssetContent::Failed(message_text) => {
                report.failed += 1;
                report.errors.push(format!(
                    "message {} asset {}: {message_text}",
                    message.external_message_id, prepared_asset.asset_index
                ));
            }
        }
    }

    Ok(report)
}

/// Link an already-uploaded asset to a message, deduplicating by hash.
fn attach_existing_asset(
    database: &Database,
    conversation_id: &str,
    sha256: &str,
    message_id: Option<&str>,
) -> Result<()> {
    let sha256 = sha256.trim().to_ascii_lowercase();
    if sha256.len() != 64
        || !sha256
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        return Err(ChatistoryError::InvalidPayload(
            "asset sha256 must be 64 hexadecimal characters".to_string(),
        ));
    }

    database.with_transaction(|transaction| {
        if let Some(existing) =
            find_existing_asset_for_message(transaction, conversation_id, message_id, &sha256)?
        {
            if let Some(message_id) = message_id {
                if existing.message_id.is_none() {
                    transaction.execute(
                        "UPDATE assets SET message_id = ?1 WHERE id = ?2",
                        params![message_id, existing.id],
                    )?;
                }
            }
            return Ok(());
        }

        let existing =
            find_existing_asset(transaction, conversation_id, &sha256)?.ok_or_else(|| {
                ChatistoryError::NotFound(format!(
                    "asset {sha256}; upload it through /v1/ingest/asset first"
                ))
            })?;

        if let Some(message_id) = message_id {
            if existing.message_id.is_none() {
                transaction.execute(
                    "UPDATE assets SET message_id = ?1 WHERE id = ?2",
                    params![message_id, existing.id],
                )?;
            } else if existing.message_id.as_deref() != Some(message_id) {
                let id = Uuid::now_v7().to_string();
                transaction.execute(
                    "INSERT INTO assets (
                        id, conversation_id, message_id, asset_type, mime_type,
                        original_filename, relative_path, source_url, sha256,
                        byte_size, download_status, created_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'completed', ?11)",
                    params![
                        id,
                        conversation_id,
                        message_id,
                        existing.asset_type,
                        existing.mime_type,
                        existing.original_filename,
                        existing.relative_path,
                        existing.source_url,
                        existing.sha256,
                        existing.byte_size,
                        now_millis(),
                    ],
                )?;
            }
        }
        Ok(())
    })
}

fn conversation_platform(transaction: &Transaction<'_>, conversation_id: &str) -> Result<String> {
    transaction
        .query_row(
            "SELECT platform FROM conversations WHERE id = ?1",
            params![conversation_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .ok_or_else(|| ChatistoryError::NotFound(format!("conversation {conversation_id}")))
}

fn ensure_message_exists(
    transaction: &Transaction<'_>,
    conversation_id: &str,
    message_id: &str,
) -> Result<()> {
    let exists: bool = transaction.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM messages WHERE conversation_id = ?1 AND id = ?2
         )",
        params![conversation_id, message_id],
        |row| row.get(0),
    )?;

    if exists {
        Ok(())
    } else {
        Err(ChatistoryError::NotFound(format!(
            "message {message_id} in conversation {conversation_id}"
        )))
    }
}

fn find_existing_asset_for_message(
    transaction: &Transaction<'_>,
    conversation_id: &str,
    message_id: Option<&str>,
    sha256: &str,
) -> Result<Option<ExistingAsset>> {
    let exact = match message_id {
        Some(message_id) => transaction
            .query_row(
                "SELECT id, message_id, relative_path, sha256, byte_size, asset_type,
                        mime_type, original_filename, source_url, created_at
                 FROM assets
                 WHERE conversation_id = ?1 AND sha256 = ?2 AND message_id = ?3
                 ORDER BY created_at ASC
                 LIMIT 1",
                params![conversation_id, sha256, message_id],
                row_to_existing_asset,
            )
            .optional()?,
        None => transaction
            .query_row(
                "SELECT id, message_id, relative_path, sha256, byte_size, asset_type,
                        mime_type, original_filename, source_url, created_at
                 FROM assets
                 WHERE conversation_id = ?1 AND sha256 = ?2 AND message_id IS NULL
                 ORDER BY created_at ASC
                 LIMIT 1",
                params![conversation_id, sha256],
                row_to_existing_asset,
            )
            .optional()?,
    };
    if exact.is_some() {
        return Ok(exact);
    }

    if message_id.is_some() {
        return transaction
            .query_row(
                "SELECT id, message_id, relative_path, sha256, byte_size, asset_type,
                        mime_type, original_filename, source_url, created_at
                 FROM assets
                 WHERE conversation_id = ?1 AND sha256 = ?2 AND message_id IS NULL
                 ORDER BY created_at ASC
                 LIMIT 1",
                params![conversation_id, sha256],
                row_to_existing_asset,
            )
            .optional()
            .map_err(ChatistoryError::from);
    }

    Ok(None)
}

fn find_existing_asset(
    transaction: &Transaction<'_>,
    conversation_id: &str,
    sha256: &str,
) -> Result<Option<ExistingAsset>> {
    transaction
        .query_row(
            "SELECT id, message_id, relative_path, sha256, byte_size, asset_type,
                    mime_type, original_filename, source_url, created_at
             FROM assets
             WHERE conversation_id = ?1 AND sha256 = ?2
             ORDER BY created_at ASC
             LIMIT 1",
            params![conversation_id, sha256],
            row_to_existing_asset,
        )
        .optional()
        .map_err(ChatistoryError::from)
}

fn row_to_existing_asset(row: &rusqlite::Row<'_>) -> rusqlite::Result<ExistingAsset> {
    Ok(ExistingAsset {
        id: row.get(0)?,
        message_id: row.get(1)?,
        relative_path: row.get(2)?,
        sha256: row.get(3)?,
        byte_size: row.get(4)?,
        asset_type: row.get(5)?,
        mime_type: row.get(6)?,
        original_filename: row.get(7)?,
        source_url: row.get(8)?,
        created_at: row.get(9)?,
    })
}

/// Resolve an uploaded message reference to its internal ID.
pub fn resolve_message_id(
    database: &Database,
    conversation_id: &str,
    message_external_id: &str,
) -> Result<String> {
    database
        .with_connection(|connection| {
            Ok(connection
                .query_row(
                    "SELECT id FROM messages WHERE conversation_id = ?1 AND external_message_id = ?2",
                    params![conversation_id, message_external_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?)
        })?
        .ok_or_else(|| {
            ChatistoryError::NotFound(format!(
                "message {message_external_id} in conversation {conversation_id}"
            ))
        })
}

/// Verify that a conversation exists and return its platform.
pub fn conversation_platform_by_id(database: &Database, conversation_id: &str) -> Result<String> {
    database
        .with_connection(|connection| {
            Ok(connection
                .query_row(
                    "SELECT platform FROM conversations WHERE id = ?1",
                    params![conversation_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?)
        })?
        .ok_or_else(|| ChatistoryError::NotFound(format!("conversation {conversation_id}")))
}

fn write_asset_file(target: &Path, bytes: &[u8]) -> Result<()> {
    if let Ok(metadata) = fs::metadata(target) {
        if metadata.len() == bytes.len() as u64 {
            // Content-addressed path: same length means the same bytes in
            // practice, and the SHA-256 filename already guarantees identity.
            return Ok(());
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
            fs::File::create(&temporary).map_err(|error| ChatistoryError::io(&temporary, error))?;
        file.write_all(bytes)
            .map_err(|error| ChatistoryError::io(&temporary, error))?;
        file.sync_all()
            .map_err(|error| ChatistoryError::io(&temporary, error))?;
    }

    match fs::rename(&temporary, target) {
        Ok(()) => Ok(()),
        Err(_) => {
            // Windows cannot replace an existing file with rename(2).
            let _ = fs::remove_file(target);
            fs::rename(&temporary, target).map_err(|error| {
                let _ = fs::remove_file(&temporary);
                ChatistoryError::io(target, error)
            })
        }
    }
}

fn normalize_mime(mime_type: &str) -> Result<String> {
    let essence = mime_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();

    if essence.is_empty() {
        return Ok("application/octet-stream".to_string());
    }
    if essence.len() > 255
        || !essence.contains('/')
        || essence
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(ChatistoryError::InvalidPayload(format!(
            "invalid MIME type: {mime_type}"
        )));
    }

    Ok(essence)
}

fn sanitize_filename(filename: Option<&str>) -> Option<String> {
    let filename = filename?.trim();
    if filename.is_empty() {
        return None;
    }

    let normalized = filename.replace('\\', "/");
    let base = normalized.rsplit('/').next().unwrap_or(filename);
    let cleaned: String = base
        .chars()
        .filter(|character| !character.is_control() && *character != '\0')
        .take(255)
        .collect();

    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn sanitize_source_url(source_url: Option<&str>) -> Result<Option<String>> {
    let Some(source_url) = source_url else {
        return Ok(None);
    };
    let source_url = source_url.trim();
    if source_url.is_empty() {
        return Ok(None);
    }
    if source_url.len() > 4096 || source_url.chars().any(char::is_control) {
        return Err(ChatistoryError::InvalidPayload(
            "asset source_url is invalid".to_string(),
        ));
    }
    Ok(Some(source_url.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_mime_essence() {
        assert_eq!(
            normalize_mime("IMAGE/PNG; charset=binary").unwrap(),
            "image/png"
        );
        assert_eq!(normalize_mime("").unwrap(), "application/octet-stream");
        assert!(normalize_mime("not a mime").is_err());
    }

    #[test]
    fn sanitizes_uploaded_filenames() {
        assert_eq!(
            sanitize_filename(Some("../../etc/passwd")).as_deref(),
            Some("passwd")
        );
        assert_eq!(
            sanitize_filename(Some("C:\\temp\\photo.png")).as_deref(),
            Some("photo.png")
        );
        assert_eq!(sanitize_filename(Some("   ")), None);
    }
}
