//! ChatGPT Desktop native conversation adapter.
//!
//! The desktop app keeps one conversation per file inside account profile
//! folders (`conversations-<id>/`, `conversations-v2-<id>/`,
//! `conversations-v3-<id>/`) under its application support directory:
//!
//! - v1 profiles store plaintext `.json` / `.data` files.
//! - v2 and v3 profiles store AES-256-GCM ciphertext: a 12-byte nonce followed
//!   by the ciphertext and 16-byte authentication tag. The key is never
//!   derived from app data; it must be supplied by the user via
//!   `CHATGPT_ENCRYPTION_KEY` (base64, 32 bytes) or a permission-restricted
//!   key file (`~/.config/cass/chatgpt_key.bin`, `~/.cass/chatgpt_key.bin` or
//!   `CHATGPT_ENCRYPTION_KEY_FILE`). Key files must be regular non-symlink
//!   files with no group/other permission bits (`0600` or `0400`).
//!
//! Decrypted conversation JSON matches the `conversations.json` export shape
//! (a `mapping` DAG or flat `messages[]`), so normalization is shared with the
//! bulk importer and then re-tagged as a desktop watcher source.

use std::fs;
use std::path::{Path, PathBuf};

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use serde_json::Value;
use walkdir::WalkDir;

use crate::error::{ChatistoryError, Result};
use crate::importers::chatgpt::build_native_payload;
use crate::ingest::{persist_payload_assets, process_payload};
use crate::util::decode_base64;
use crate::vault::Vault;

use super::AdapterScan;

const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;
const KEY_BYTES: usize = 32;
const MAX_CONVERSATION_FILE_BYTES: u64 = 256 * 1024 * 1024;
const PROFILE_PREFIX: &str = "conversations-";

/// Environment variable holding the base64-encoded 32-byte AES key.
pub const KEY_ENV: &str = "CHATGPT_ENCRYPTION_KEY";
/// Optional explicit key file path (still subject to permission checks).
pub const KEY_FILE_ENV: &str = "CHATGPT_ENCRYPTION_KEY_FILE";

const KEY_FILE_HINT: &str =
    "set CHATGPT_ENCRYPTION_KEY to a base64-encoded 32-byte key or create a 0600 key file at ~/.config/cass/chatgpt_key.bin";

fn profile_dir_is_encrypted(name: &str) -> bool {
    name.contains("-v2-") || name.contains("-v3-")
}

fn profile_name_for_path(root: &Path, path: &Path) -> Option<String> {
    let parent = path.parent()?;
    let name = parent.file_name()?.to_str()?;
    if name.starts_with(PROFILE_PREFIX) {
        return Some(name.to_string());
    }
    if parent == root {
        // The root itself may be a profile directory (tests/diagnostics).
        let root_name = root.file_name()?.to_str()?;
        if root_name.starts_with(PROFILE_PREFIX) {
            return Some(root_name.to_string());
        }
    }
    None
}

/// Whether `path` is a native conversation file inside a `conversations-*`
/// profile directory below the watched root.
pub fn is_relevant(root: &Path, path: &Path) -> bool {
    if !path.starts_with(root) {
        return false;
    }
    let is_native_extension = matches!(
        path.extension().and_then(|extension| extension.to_str()),
        Some("json" | "data")
    );
    is_native_extension && profile_name_for_path(root, path).is_some()
}

fn profile_dirs(root: &Path) -> Vec<(PathBuf, bool)> {
    if !root.is_dir() {
        return Vec::new();
    }
    if let Some(name) = root.file_name().and_then(|name| name.to_str()) {
        if name.starts_with(PROFILE_PREFIX) {
            return vec![(root.to_path_buf(), profile_dir_is_encrypted(name))];
        }
    }
    let mut dirs = Vec::new();
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if name.starts_with(PROFILE_PREFIX) {
            dirs.push((entry.path(), profile_dir_is_encrypted(&name)));
        }
    }
    dirs.sort_by(|left, right| left.0.cmp(&right.0));
    dirs
}

fn profile_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = WalkDir::new(dir)
        .min_depth(1)
        .max_depth(1)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.path().to_path_buf())
        .filter(|path| {
            matches!(
                path.extension().and_then(|extension| extension.to_str()),
                Some("json" | "data")
            )
        })
        .collect();
    files.sort();
    files
}

// ---------------------------------------------------------------------------
// Key loading and decryption
// ---------------------------------------------------------------------------

fn parse_env_key(value: Option<&str>) -> Option<[u8; KEY_BYTES]> {
    let bytes = decode_base64(value?.trim())?;
    if bytes.len() != KEY_BYTES {
        return None;
    }
    let mut key = [0u8; KEY_BYTES];
    key.copy_from_slice(&bytes);
    Some(key)
}

/// Key files are treated like SSH private keys: reject symlinks, non-regular
/// files and any group/other permission bits.
#[cfg(unix)]
fn key_file_is_safe(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
        return false;
    }
    metadata.mode() & 0o077 == 0
}

#[cfg(not(unix))]
fn key_file_is_safe(path: &Path) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    !metadata.file_type().is_symlink() && metadata.file_type().is_file()
}

fn read_key_file(path: &Path) -> Option<[u8; KEY_BYTES]> {
    if !key_file_is_safe(path) {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    if bytes.len() != KEY_BYTES {
        return None;
    }
    let mut key = [0u8; KEY_BYTES];
    key.copy_from_slice(&bytes);
    Some(key)
}

fn key_file_candidates() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(explicit) = std::env::var_os(KEY_FILE_ENV).filter(|value| !value.is_empty()) {
        paths.push(PathBuf::from(explicit));
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty());
    if let Some(home) = &home {
        #[cfg(target_os = "macos")]
        paths.push(home.join("Library/Application Support/cass/chatgpt_key.bin"));
        if let Some(config) = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| !path.as_os_str().is_empty())
        {
            paths.push(config.join("cass/chatgpt_key.bin"));
        }
        paths.push(home.join(".config/cass/chatgpt_key.bin"));
        paths.push(home.join(".cass/chatgpt_key.bin"));
    }
    paths
}

fn load_key_from(env_value: Option<&str>, files: &[PathBuf]) -> Option<[u8; KEY_BYTES]> {
    if let Some(key) = parse_env_key(env_value) {
        return Some(key);
    }
    files.iter().find_map(|path| read_key_file(path))
}

/// Resolve the ChatGPT Desktop AES key from environment or safe key files.
/// Returns `None` when no valid key is configured.
pub fn load_encryption_key() -> Option<[u8; KEY_BYTES]> {
    let env_value = std::env::var(KEY_ENV).ok();
    load_key_from(env_value.as_deref(), &key_file_candidates())
}

fn decrypt_bytes(data: &[u8], key: &[u8; KEY_BYTES]) -> Result<Vec<u8>> {
    if data.len() < NONCE_BYTES + TAG_BYTES {
        return Err(ChatistoryError::InvalidPayload(format!(
            "encrypted ChatGPT conversation is too short ({} bytes)",
            data.len()
        )));
    }
    let unbound = UnboundKey::new(&AES_256_GCM, key).map_err(|_| {
        ChatistoryError::InvalidPayload("invalid ChatGPT AES-256-GCM key".to_string())
    })?;
    let key = LessSafeKey::new(unbound);
    let nonce = Nonce::try_assume_unique_for_key(&data[..NONCE_BYTES]).map_err(|_| {
        ChatistoryError::InvalidPayload("invalid ChatGPT conversation nonce".to_string())
    })?;
    let mut ciphertext = data[NONCE_BYTES..].to_vec();
    let plaintext = key
        .open_in_place(nonce, Aad::empty(), &mut ciphertext)
        .map_err(|_| {
            ChatistoryError::InvalidPayload(
                "failed to decrypt ChatGPT conversation: wrong key or corrupted file".to_string(),
            )
        })?;
    Ok(plaintext.to_vec())
}

// ---------------------------------------------------------------------------
// Scanning and ingestion
// ---------------------------------------------------------------------------

/// Scan every native conversation file under `root`.
pub fn scan_root(vault: &Vault, root: &Path) -> AdapterScan {
    let key = load_encryption_key();
    scan_root_with_key(vault, root, key.as_ref())
}

/// Scan while supplying the encryption key directly (used by tests and
/// callers that already resolved a key).
pub fn scan_root_with_key(
    vault: &Vault,
    root: &Path,
    key: Option<&[u8; KEY_BYTES]>,
) -> AdapterScan {
    let mut scan = AdapterScan::default();
    if !root.is_dir() {
        return scan;
    }

    let mut encrypted_without_key = 0usize;
    for (dir, encrypted) in profile_dirs(root) {
        for path in profile_files(&dir) {
            if encrypted && key.is_none() {
                encrypted_without_key += 1;
                continue;
            }
            match ingest_file_with_key(vault, root, &path, key) {
                Ok((conversations, messages)) => {
                    scan.conversations += conversations;
                    scan.messages += messages;
                }
                Err(error) => scan.record_error(format!("{}: {error}", path.display())),
            }
        }
    }

    if encrypted_without_key > 0 {
        scan.record_error(format!(
            "{encrypted_without_key} encrypted ChatGPT Desktop conversation file(s) under {} were skipped: {KEY_FILE_HINT}",
            root.display()
        ));
    }

    scan
}

/// Ingest one native ChatGPT Desktop conversation file.
pub fn ingest_file(vault: &Vault, root: &Path, path: &Path) -> Result<(u64, u64)> {
    let _ = root;
    let key = load_encryption_key();
    ingest_file_with_key(vault, root, path, key.as_ref())
}

fn ingest_file_with_key(
    vault: &Vault,
    root: &Path,
    path: &Path,
    key: Option<&[u8; KEY_BYTES]>,
) -> Result<(u64, u64)> {
    let profile = profile_name_for_path(root, path).ok_or_else(|| {
        ChatistoryError::InvalidPayload(format!(
            "{} is not inside a ChatGPT Desktop conversations-* profile",
            path.display()
        ))
    })?;
    let encrypted = profile_dir_is_encrypted(&profile);

    if encrypted && key.is_none() {
        return Err(ChatistoryError::InvalidPayload(format!(
            "{} is an encrypted ChatGPT Desktop conversation: {KEY_FILE_HINT}",
            path.display()
        )));
    }

    let metadata = fs::metadata(path).map_err(|error| ChatistoryError::io(path, error))?;
    if metadata.len() > MAX_CONVERSATION_FILE_BYTES {
        return Err(ChatistoryError::InvalidPayload(format!(
            "ChatGPT conversation {} is {} bytes, above the {} byte limit",
            path.display(),
            metadata.len(),
            MAX_CONVERSATION_FILE_BYTES
        )));
    }
    let raw = fs::read(path).map_err(|error| ChatistoryError::io(path, error))?;
    let bytes = if encrypted {
        decrypt_bytes(&raw, key.expect("key checked above"))?
    } else {
        raw
    };
    let json_bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let value: Value = serde_json::from_slice(json_bytes).map_err(|error| {
        ChatistoryError::InvalidPayload(format!(
            "{} is not valid ChatGPT Desktop JSON: {error}",
            path.display()
        ))
    })?;

    let payload = if let Value::Array(items) = value {
        // Some exports wrap a conversation list; ingest each entry if present.
        let mut total_messages = 0u64;
        let mut ingested = 0u64;
        for (index, item) in items.iter().enumerate() {
            if let Some((payload, prepared)) = build_native_payload(item, path)? {
                let outcome = process_payload(vault.db(), &payload)?;
                if !prepared.is_empty() {
                    persist_payload_assets(vault, &payload, &prepared)?;
                }
                let _ = index;
                ingested += 1;
                total_messages += (outcome.inserted_messages + outcome.updated_messages) as u64;
            }
        }
        return Ok((ingested, total_messages));
    } else {
        build_native_payload(&value, path)?
    };

    let Some((payload, prepared)) = payload else {
        return Ok((0, 0));
    };
    let outcome = process_payload(vault.db(), &payload)?;
    if !prepared.is_empty() {
        persist_payload_assets(vault, &payload, &prepared)?;
    }
    Ok((
        1,
        (outcome.inserted_messages + outcome.updated_messages) as u64,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seal(plaintext: &[u8], key: &[u8; KEY_BYTES], nonce_bytes: [u8; NONCE_BYTES]) -> Vec<u8> {
        let unbound = UnboundKey::new(&AES_256_GCM, key).unwrap();
        let key = LessSafeKey::new(unbound);
        let mut in_out = plaintext.to_vec();
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);
        key.seal_in_place_append_tag(nonce, Aad::empty(), &mut in_out)
            .unwrap();
        let mut sealed = nonce_bytes.to_vec();
        sealed.extend_from_slice(&in_out);
        sealed
    }

    #[test]
    fn decrypts_aes_256_gcm_payload_and_rejects_wrong_key() {
        let key = [7u8; KEY_BYTES];
        let plaintext = br#"{"id":"conv-1","title":"Encrypted","mapping":{}}"#;
        let sealed = seal(plaintext, &key, [9u8; NONCE_BYTES]);
        let decrypted = decrypt_bytes(&sealed, &key).unwrap();
        assert_eq!(decrypted, plaintext);

        let wrong = [8u8; KEY_BYTES];
        let error = decrypt_bytes(&sealed, &wrong).unwrap_err().to_string();
        assert!(error.contains("decrypt"), "error: {error}");
    }

    #[test]
    fn rejects_truncated_ciphertext() {
        let key = [0u8; KEY_BYTES];
        let error = decrypt_bytes(&[0u8; 10], &key).unwrap_err().to_string();
        assert!(error.contains("too short"), "error: {error}");
    }

    #[test]
    fn env_key_requires_base64_32_bytes() {
        let key = [3u8; KEY_BYTES];
        let encoded = base64_encode(&key);
        assert_eq!(parse_env_key(Some(&encoded)), Some(key));
        assert_eq!(parse_env_key(Some("not-base64!!!")), None);
        assert_eq!(parse_env_key(Some("AAAA")), None);
        assert_eq!(parse_env_key(None), None);
    }

    fn base64_encode(bytes: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let b0 = chunk[0] as u32;
            let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
            let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
            let triple = (b0 << 16) | (b1 << 8) | b2;
            out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
            if chunk.len() > 1 {
                out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
            } else {
                out.push('=');
            }
            if chunk.len() > 2 {
                out.push(TABLE[(triple & 0x3f) as usize] as char);
            } else {
                out.push('=');
            }
        }
        out
    }

    #[cfg(unix)]
    #[test]
    fn key_file_permission_rules_match_ssh() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("chatgpt_key.bin");
        fs::write(&key_path, [42u8; KEY_BYTES]).unwrap();

        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(key_file_is_safe(&key_path));
        assert!(read_key_file(&key_path).is_some());

        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o400)).unwrap();
        assert!(key_file_is_safe(&key_path));

        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!key_file_is_safe(&key_path));
        assert!(read_key_file(&key_path).is_none());

        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o660)).unwrap();
        assert!(!key_file_is_safe(&key_path));

        let link = dir.path().join("link.bin");
        std::os::unix::fs::symlink(&key_path, &link).unwrap();
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(!key_file_is_safe(&link));
        assert!(read_key_file(&link).is_none());
    }

    #[test]
    fn load_key_prefers_env_and_falls_back_to_files() {
        let dir = tempfile::tempdir().unwrap();
        let file_key = [5u8; KEY_BYTES];
        let path = dir.path().join("key.bin");
        fs::write(&path, file_key).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(
            load_key_from(None, std::slice::from_ref(&path)),
            Some(file_key)
        );
        let env_key = [6u8; KEY_BYTES];
        assert_eq!(
            load_key_from(Some(&base64_encode(&env_key)), &[path]),
            Some(env_key)
        );
    }

    #[test]
    fn profile_encryption_detection() {
        let root = Path::new("/tmp/chatgpt");
        assert!(is_relevant(root, &root.join("conversations-abc/conv.json")));
        assert!(is_relevant(
            root,
            &root.join("conversations-v3-abc/conv.data")
        ));
        assert!(!is_relevant(
            root,
            &root.join("conversations-abc/notes.txt")
        ));
        assert!(!is_relevant(root, &root.join("other/conv.json")));
        assert!(profile_dir_is_encrypted("conversations-v2-abc"));
        assert!(profile_dir_is_encrypted("conversations-v3-abc"));
        assert!(!profile_dir_is_encrypted("conversations-abc"));
    }
}
