//! Bulk importer for LM Studio conversation files.
//!
//! Accepts a single `*.conversation.json`, the `conversations` directory, or an
//! LM Studio home directory. Parsing is shared with the live watcher.

use std::path::{Path, PathBuf};

use walkdir::WalkDir;

use crate::error::{ChatistoryError, Result};
use crate::ingest::Platform;
use crate::vault::Vault;
use crate::watchers::lm_studio;

use super::{ingest_payload, ImportReport};

const MAX_SCAN_DEPTH: usize = 5;

pub fn import(path: &Path, vault: &Vault) -> Result<ImportReport> {
    let files = collect(path)?;
    let mut report = ImportReport::new(Platform::LmStudio, path);

    for file in files {
        report.conversations_seen += 1;
        match lm_studio::build_payload(&file) {
            Ok(Some((payload, prepared))) => {
                if let Err(error) = ingest_payload(vault, &payload, &prepared, &mut report) {
                    report.skipped += 1;
                    report.record_error(format!("{}: {error}", file.display()));
                }
            }
            Ok(None) => report.skipped += 1,
            Err(error) => {
                report.skipped += 1;
                report.record_error(format!("{}: {error}", file.display()));
            }
        }
    }

    if report.conversations_seen == 0 {
        return Err(ChatistoryError::NotFound(format!(
            "no .conversation.json files inside {}",
            path.display()
        )));
    }

    Ok(report)
}

fn collect(path: &Path) -> Result<Vec<PathBuf>> {
    if !path.exists() {
        return Err(ChatistoryError::NotFound(path.display().to_string()));
    }
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }

    let root = if path.join("conversations").is_dir() {
        path.join("conversations")
    } else {
        path.to_path_buf()
    };

    let mut files: Vec<PathBuf> = WalkDir::new(root)
        .max_depth(MAX_SCAN_DEPTH)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .map(|name| name.ends_with(".conversation.json"))
                .unwrap_or(false)
        })
        .map(|entry| entry.path().to_path_buf())
        .collect();
    files.sort();
    Ok(files)
}
