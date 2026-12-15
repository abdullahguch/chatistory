//! Bulk importer for an AnythingLLM `anythingllm.db` database.
//!
//! Accepts the database file itself or the desktop `storage` directory that
//! contains it.

use std::path::{Path, PathBuf};

use walkdir::WalkDir;

use crate::error::{ChatistoryError, Result};
use crate::ingest::Platform;
use crate::vault::Vault;
use crate::watchers::anythingllm;

use super::{ingest_payload, ImportReport};

const MAX_SCAN_DEPTH: usize = 3;

pub fn import(path: &Path, vault: &Vault) -> Result<ImportReport> {
    let db_path = resolve(path)?;
    let conversations = anythingllm::read_conversations(&db_path)?;

    let mut report = ImportReport::new(Platform::Anythingllm, path);
    for conversation in conversations {
        report.conversations_seen += 1;
        if let Err(error) = ingest_payload(
            vault,
            &conversation.payload,
            &conversation.prepared,
            &mut report,
        ) {
            report.skipped += 1;
            report.record_error(format!("{}: {error}", conversation.payload.external_id));
        }
    }

    if report.conversations_seen == 0 {
        return Err(ChatistoryError::NotFound(format!(
            "no AnythingLLM chats inside {}",
            db_path.display()
        )));
    }

    Ok(report)
}

fn resolve(path: &Path) -> Result<PathBuf> {
    if !path.exists() {
        return Err(ChatistoryError::NotFound(path.display().to_string()));
    }
    if path.is_file() {
        return Ok(path.to_path_buf());
    }

    let direct = path.join(anythingllm::DB_NAME);
    if direct.is_file() {
        return Ok(direct);
    }

    let found = WalkDir::new(path)
        .max_depth(MAX_SCAN_DEPTH)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .find(|entry| entry.file_name().to_str() == Some(anythingllm::DB_NAME))
        .map(|entry| entry.path().to_path_buf());

    found.ok_or_else(|| {
        ChatistoryError::NotFound(format!("anythingllm.db inside {}", path.display()))
    })
}
