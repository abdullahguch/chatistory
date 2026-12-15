//! Bulk importer for Cline / Roo Code / Kilo Code task folders.
//!
//! Users can point the importer at a copied `globalStorage` directory, at a
//! single extension folder, at its `tasks` directory, or at one task directory.
//! Only tasks belonging to the selected platform are ingested so importing
//! "Cline" never pulls in Roo Code conversations by accident.

use std::path::{Path, PathBuf};

use crate::error::{ChatistoryError, Result};
use crate::ingest::Platform;
use crate::vault::Vault;
use crate::watchers::vscode_agents;

use super::{ingest_payload, ImportReport};

pub fn import(platform: Platform, path: &Path, vault: &Vault) -> Result<ImportReport> {
    let mut report = ImportReport::new(platform, path);

    for directory in task_dirs(platform, path)? {
        report.conversations_seen += 1;
        match vscode_agents::build_task(&directory) {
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
            "no {} task folders inside {}",
            platform.as_str(),
            path.display()
        )));
    }

    Ok(report)
}

fn task_dirs(platform: Platform, path: &Path) -> Result<Vec<PathBuf>> {
    if !path.exists() {
        return Err(ChatistoryError::NotFound(path.display().to_string()));
    }

    // A single task folder contains the history files directly.
    if path.is_dir()
        && (path.join("api_conversation_history.json").is_file()
            || path.join("ui_messages.json").is_file())
    {
        return Ok(match vscode_agents::platform_for_path(path) {
            Some(found) if found == platform => vec![path.to_path_buf()],
            _ => Vec::new(),
        });
    }

    Ok(vscode_agents::task_dirs(path, Some(platform)))
}
