//! Gemini Desktop (macOS app) encrypted-cache detector.
//!
//! Google Gemini Desktop stores conversations in SwiftData/SQLite caches at
//! `~/Library/Caches/com.google.GeminiMacOS/Gemini/user<N>/ChatInfo2.store`
//! with encrypted protobuf blobs (`ZENCRYPTEDPROTOBYTES`). The encryption key
//! lives in the login Keychain under an access-control list restricted to
//! `/Applications/Gemini.app`, so this adapter cannot decrypt the store
//! without bypassing the OS security boundary or asking the user to approve
//! Keychain access. Neither is acceptable for a background watcher, so the
//! adapter reports a clear status error when encrypted stores are present
//! instead of failing silently. Plaintext Gemini-family conversations are
//! captured by the Antigravity adapter when that tool is installed.

use std::path::{Path, PathBuf};

use walkdir::WalkDir;

use crate::error::Result;
use crate::vault::Vault;

use super::AdapterScan;

const GEMINI_STORE_FILE: &str = "ChatInfo2.store";
const MAX_STORE_DEPTH: usize = 6;

/// Report whether `path` should trigger ingestion. Encrypted caches are
/// scanned once at attach time and never ingested; returning `false` keeps
/// live cache writes from clearing the adapter's detection warning.
pub fn is_relevant(_root: &Path, _path: &Path) -> bool {
    false
}

fn encrypted_stores(root: &Path) -> Vec<PathBuf> {
    if !root.is_dir() {
        return Vec::new();
    }
    let mut stores: Vec<PathBuf> = WalkDir::new(root)
        .min_depth(1)
        .max_depth(MAX_STORE_DEPTH)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name == GEMINI_STORE_FILE)
        })
        .map(|entry| entry.path().to_path_buf())
        .collect();
    stores.sort();
    stores
}

/// Scan for Gemini Desktop encrypted caches and report them in the watcher
/// status. Nothing is ingested by this adapter.
pub fn scan_root(_vault: &Vault, root: &Path) -> AdapterScan {
    let mut scan = AdapterScan::default();
    let stores = encrypted_stores(root);
    if !stores.is_empty() {
        scan.record_error(format!(
            "{} Gemini Desktop encrypted ChatInfo2.store cache(s) found under {}; automatic decryption is unavailable because the Keychain key is restricted to /Applications/Gemini.app. Gemini-family chats are captured from Antigravity transcripts when installed.",
            stores.len(),
            root.display()
        ));
    }
    scan
}

/// Unreachable while `is_relevant` returns `false`; kept for the adapter
/// interface.
pub fn ingest_file(_vault: &Vault, _root: &Path, _path: &Path) -> Result<(u64, u64)> {
    Ok((0, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_chatinfo2_store_and_ignores_sidecars() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("com.google.GeminiMacOS");
        let user_dir = root.join("Gemini/user1");
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::write(user_dir.join("ChatInfo2.store"), b"encrypted").unwrap();
        std::fs::write(user_dir.join("ChatInfo2.store-wal"), b"wal").unwrap();
        assert_eq!(encrypted_stores(&root).len(), 1);
        assert_eq!(encrypted_stores(&root)[0], user_dir.join("ChatInfo2.store"));
    }

    #[test]
    fn relevance_never_ingests_encrypted_cache_events() {
        let root = Path::new("/tmp/gemini");
        assert!(!is_relevant(
            root,
            &root.join("Gemini/user1/ChatInfo2.store")
        ));
    }
}
