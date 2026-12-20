//! Live watcher for Cursor IDE (`state.vscdb` in `globalStorage/` and
//! `workspaceStorage/*/`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use walkdir::WalkDir;

use crate::error::Result;
use crate::importers::cursor::read_cursor_db;
use crate::ingest::{process_payload, SourceType};
use crate::vault::Vault;

use super::AdapterScan;

type SeenKey = (PathBuf, String);
type SeenValue = (i64, usize);

fn seen_cache() -> &'static Mutex<HashMap<SeenKey, SeenValue>> {
    static SEEN: OnceLock<Mutex<HashMap<SeenKey, SeenValue>>> = OnceLock::new();
    SEEN.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn is_relevant(_root: &Path, path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    lower == "state.vscdb" || lower == "state.vscdb-wal" || lower == "state.vscdb-shm"
}

fn db_path_for(path: &Path) -> PathBuf {
    let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
        return path.to_path_buf();
    };
    if let Some(stem) = name
        .strip_suffix("-wal")
        .or_else(|| name.strip_suffix("-shm"))
    {
        return path.with_file_name(stem);
    }
    path.to_path_buf()
}

pub fn scan_root(vault: &Vault, root: &Path) -> AdapterScan {
    let mut scan = AdapterScan::default();
    if !root.is_dir() {
        return scan;
    }

    let mut databases = Vec::new();
    let global_db = root.join("globalStorage").join("state.vscdb");
    if global_db.is_file() {
        databases.push(global_db);
    }

    let workspaces = root.join("workspaceStorage");
    if workspaces.is_dir() {
        for entry in WalkDir::new(&workspaces)
            .min_depth(1)
            .max_depth(3)
            .into_iter()
            .flatten()
        {
            if entry.file_type().is_file()
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case("state.vscdb"))
            {
                databases.push(entry.path().to_path_buf());
            }
        }
    }

    for db_path in databases {
        match ingest_file(vault, &db_path) {
            Ok((conversations, messages)) => {
                scan.conversations += conversations;
                scan.messages += messages;
            }
            Err(error) => scan.record_error(format!("{}: {error}", db_path.display())),
        }
    }

    scan
}

pub fn ingest_file(vault: &Vault, path: &Path) -> Result<(u64, u64)> {
    let db_path = db_path_for(path);
    if !db_path.is_file() {
        return Ok((0, 0));
    }
    let conversations = read_cursor_db(&db_path, SourceType::DesktopWatcher)?;
    let vault_root = vault.root().to_path_buf();
    let mut ingested_conversations = 0u64;
    let mut ingested_messages = 0u64;

    for (payload, _prepared) in conversations {
        let key = (vault_root.clone(), payload.external_id.clone());
        let stamp = (payload.updated_at, payload.messages.len());
        if let Ok(cache) = seen_cache().lock() {
            if cache.get(&key) == Some(&stamp) {
                continue;
            }
        }

        let outcome = process_payload(vault.db(), &payload)?;
        if let Ok(mut cache) = seen_cache().lock() {
            cache.insert(key, stamp);
        }
        if outcome.created_conversation
            || outcome.inserted_messages > 0
            || outcome.updated_messages > 0
        {
            ingested_conversations += 1;
            ingested_messages += (outcome.inserted_messages + outcome.updated_messages) as u64;
        }
    }

    Ok((ingested_conversations, ingested_messages))
}
