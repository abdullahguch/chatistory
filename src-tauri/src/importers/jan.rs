//! Bulk importer for Jan threads.
//!
//! Accepts a single thread directory, the `threads` directory, or the whole Jan
//! data folder. Parsing is shared with the live watcher.

use std::fs;
use std::path::{Path, PathBuf};

use walkdir::WalkDir;

use crate::error::{ChatistoryError, Result};
use crate::ingest::Platform;
use crate::vault::Vault;
use crate::watchers::jan;

use super::{ingest_payload, ImportReport};

const MAX_SCAN_DEPTH: usize = 3;

pub fn import(path: &Path, vault: &Vault) -> Result<ImportReport> {
    let threads = collect(path)?;
    let mut report = ImportReport::new(Platform::Jan, path);

    for directory in threads {
        report.conversations_seen += 1;
        match jan::build_thread(&directory) {
            Ok(Some((payload, prepared))) => {
                if let Err(error) = ingest_payload(vault, &payload, &prepared, &mut report) {
                    report.skipped += 1;
                    report.record_error(format!("{}: {error}", directory.display()));
                }
            }
            Ok(None) => report.skipped += 1,
            Err(error) => {
                report.skipped += 1;
                report.record_error(format!("{}: {error}", directory.display()));
            }
        }
    }

    if report.conversations_seen == 0 {
        return Err(ChatistoryError::NotFound(format!(
            "no Jan thread folders inside {}",
            path.display()
        )));
    }

    Ok(report)
}

fn collect(path: &Path) -> Result<Vec<PathBuf>> {
    if !path.exists() {
        return Err(ChatistoryError::NotFound(path.display().to_string()));
    }
    if path.is_dir() && is_thread_dir(path) {
        return Ok(vec![path.to_path_buf()]);
    }

    let root = if path.join("threads").is_dir() {
        path.join("threads")
    } else {
        path.to_path_buf()
    };

    let mut threads: Vec<PathBuf> = WalkDir::new(root)
        .min_depth(1)
        .max_depth(MAX_SCAN_DEPTH)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_dir() && is_thread_dir(entry.path()))
        .map(|entry| entry.path().to_path_buf())
        .collect();
    threads.sort();
    threads.dedup();
    Ok(threads)
}

fn is_thread_dir(path: &Path) -> bool {
    fs::metadata(path)
        .map(|metadata| metadata.is_dir())
        .unwrap_or(false)
        && (path.join("messages.jsonl").is_file() || path.join("messages.json").is_file())
}
