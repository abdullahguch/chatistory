//! Continue.dev bulk importer for copies of `~/.continue/sessions`.
//!
//! The on-disk format is shared with the live watcher in
//! [`crate::watchers::continue_dev`]; this module only adds directory discovery
//! and `ImportReport` bookkeeping so an archived or copied session store can be
//! imported from the UI.

use std::path::{Path, PathBuf};

use walkdir::WalkDir;

use crate::error::Result;
use crate::ingest::Platform;
use crate::vault::Vault;
use crate::watchers::continue_dev;

use super::{ingest_payload, ImportReport};

const MAX_SCAN_DEPTH: usize = 3;

pub fn import(path: &Path, vault: &Vault) -> Result<ImportReport> {
    let files = collect_files(path)?;
    let mut report = ImportReport::new(Platform::ContinueDev, path);

    for file in files {
        report.conversations_seen += 1;
        match continue_dev::build_payload(&file) {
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
        return Err(crate::error::ChatistoryError::NotFound(format!(
            "no Continue session files inside {}",
            path.display()
        )));
    }

    Ok(report)
}

fn collect_files(path: &Path) -> Result<Vec<PathBuf>> {
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    if !path.is_dir() {
        return Err(crate::error::ChatistoryError::NotFound(
            path.display().to_string(),
        ));
    }

    let mut files: Vec<PathBuf> = WalkDir::new(path)
        .min_depth(1)
        .max_depth(MAX_SCAN_DEPTH)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .filter(|entry| {
            entry
                .path()
                .extension()
                .and_then(|extension| extension.to_str())
                == Some("json")
        })
        .map(|entry| entry.path().to_path_buf())
        .collect();
    files.sort();
    Ok(files)
}
