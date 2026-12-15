mod archive;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub use archive::{
    export_vault, merge_vault, ArchiveManifest, ArchiveReport, MergeReport, AIVAULT_EXTENSION,
    ARCHIVE_FORMAT, ARCHIVE_VERSION,
};

use crate::db::{Database, LATEST_SCHEMA_VERSION};
use crate::error::{ChatistoryError, Result};
use crate::util::{extension_for_mime, now_millis};

pub const VAULT_META_FILE: &str = "vault.meta.json";
pub const VAULT_DB_FILE: &str = "vault.db";
pub const ASSETS_DIR: &str = "assets";

/// On-disk vault format version. Bumped only for breaking layout changes.
pub const VAULT_FORMAT_VERSION: u32 = 1;

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VaultMeta {
    pub vault_id: Uuid,
    pub format_version: u32,
    pub schema_version: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub app_version: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VaultValidation {
    pub valid: bool,
    pub root: String,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub meta: Option<VaultMeta>,
    pub schema_version: Option<i64>,
}

impl VaultValidation {
    fn empty(root: &Path) -> Self {
        Self {
            valid: false,
            root: root.display().to_string(),
            errors: Vec::new(),
            warnings: Vec::new(),
            meta: None,
            schema_version: None,
        }
    }

    fn finish(mut self) -> Self {
        self.valid = self.errors.is_empty();
        self
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VaultSummary {
    pub root: String,
    pub vault_id: Uuid,
    pub format_version: u32,
    pub schema_version: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub conversations: i64,
    pub messages: i64,
    pub assets: i64,
}

/// An open, migrated vault. All persistent data lives under `root`; asset
/// references are always vault-relative so the folder can be copied verbatim.
pub struct Vault {
    root: PathBuf,
    meta: VaultMeta,
    db: Database,
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Vault")
            .field("root", &self.root)
            .field("vault_id", &self.meta.vault_id)
            .field("schema_version", &self.meta.schema_version)
            .finish_non_exhaustive()
    }
}

impl Vault {
    /// Initialize a new portable vault directory. Refuses to clobber an existing
    /// vault or an orphaned `vault.db`.
    pub fn create(root: impl AsRef<Path>) -> Result<Self> {
        let requested = root.as_ref();
        if requested.exists() && !requested.is_dir() {
            return Err(ChatistoryError::invalid_vault(
                requested,
                "path exists but is not a directory",
            ));
        }

        fs::create_dir_all(requested).map_err(|error| ChatistoryError::io(requested, error))?;
        let root =
            fs::canonicalize(requested).map_err(|error| ChatistoryError::io(requested, error))?;

        if root.join(VAULT_META_FILE).exists() {
            return Err(ChatistoryError::VaultExists(root));
        }
        if root.join(VAULT_DB_FILE).exists() {
            return Err(ChatistoryError::invalid_vault(
                &root,
                "vault.db exists without vault.meta.json; refusing to overwrite it",
            ));
        }

        let assets_dir = root.join(ASSETS_DIR);
        fs::create_dir_all(&assets_dir).map_err(|error| ChatistoryError::io(&assets_dir, error))?;

        let db_path = root.join(VAULT_DB_FILE);
        let db = Database::open(&db_path)?;
        let report = db.migrate()?;

        let now = now_millis();
        let meta = VaultMeta {
            vault_id: Uuid::now_v7(),
            format_version: VAULT_FORMAT_VERSION,
            schema_version: report.to_version,
            created_at: now,
            updated_at: now,
            app_version: APP_VERSION.to_string(),
        };

        if let Err(error) = write_meta(&root, &meta) {
            drop(db);
            remove_created_database(&root);
            let _ = fs::remove_dir(&assets_dir);
            return Err(error);
        }

        Ok(Self { root, meta, db })
    }

    /// Open an existing vault, validating its layout, meta file and database,
    /// then apply any pending schema migrations.
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let requested = root.as_ref();
        if !requested.is_dir() {
            return Err(ChatistoryError::invalid_vault(
                requested,
                "vault directory does not exist",
            ));
        }
        let root =
            fs::canonicalize(requested).map_err(|error| ChatistoryError::io(requested, error))?;

        let validation = validate_at(&root);
        if !validation.valid {
            return Err(ChatistoryError::invalid_vault(
                &root,
                validation.errors.join("; "),
            ));
        }

        let mut meta = validation.meta.ok_or_else(|| {
            ChatistoryError::invalid_vault(&root, "vault.meta.json could not be read")
        })?;

        let db = Database::open(root.join(VAULT_DB_FILE))?;
        let report = db.migrate()?;

        meta.schema_version = report.to_version;
        meta.updated_at = now_millis();
        write_meta(&root, &meta)?;

        let assets_dir = root.join(ASSETS_DIR);
        fs::create_dir_all(&assets_dir).map_err(|error| ChatistoryError::io(&assets_dir, error))?;

        Ok(Self { root, meta, db })
    }

    /// Non-destructive structural validation used by the UI and `Vault::open`.
    pub fn validate(root: impl AsRef<Path>) -> VaultValidation {
        let root = root.as_ref();
        match fs::canonicalize(root) {
            Ok(canonical) => validate_at(&canonical),
            Err(_) => {
                let mut validation = VaultValidation::empty(root);
                validation
                    .errors
                    .push("vault directory does not exist or cannot be read".to_string());
                validation.finish()
            }
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn meta(&self) -> &VaultMeta {
        &self.meta
    }

    pub fn db(&self) -> &Database {
        &self.db
    }

    pub fn assets_dir(&self) -> PathBuf {
        self.root.join(ASSETS_DIR)
    }

    pub fn summary(&self) -> Result<VaultSummary> {
        let stats = self.db.stats()?;
        Ok(VaultSummary {
            root: self.root.display().to_string(),
            vault_id: self.meta.vault_id,
            format_version: self.meta.format_version,
            schema_version: self.meta.schema_version,
            created_at: self.meta.created_at,
            updated_at: self.meta.updated_at,
            conversations: stats.conversations,
            messages: stats.messages,
            assets: stats.assets,
        })
    }

    /// Checkpoint the WAL so the vault folder is safe to copy or export.
    pub fn checkpoint(&self) -> Result<()> {
        self.db.checkpoint()
    }

    pub fn close(self) -> Result<()> {
        self.db.checkpoint()
    }
}

/// Thread-safe handle to the single open vault.
///
/// The Tauri IPC commands and the localhost ingest server share one handle so
/// there is exactly one SQLite writer. Handlers acquire the lock only for the
/// duration of a database operation and never across `.await` points.
#[derive(Clone, Default)]
pub struct VaultHandle {
    inner: Arc<Mutex<Option<Vault>>>,
}

impl VaultHandle {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> Result<MutexGuard<'_, Option<Vault>>> {
        self.inner
            .lock()
            .map_err(|_| ChatistoryError::Other("vault state mutex was poisoned".to_string()))
    }

    pub fn is_open(&self) -> bool {
        self.lock().map(|guard| guard.is_some()).unwrap_or(false)
    }

    pub fn with_vault<T>(&self, operation: impl FnOnce(&Vault) -> Result<T>) -> Result<T> {
        let guard = self.lock()?;
        match guard.as_ref() {
            Some(vault) => operation(vault),
            None => Err(ChatistoryError::NoVaultOpen),
        }
    }

    pub fn summary(&self) -> Result<Option<VaultSummary>> {
        let guard = self.lock()?;
        match guard.as_ref() {
            Some(vault) => vault.summary().map(Some),
            None => Ok(None),
        }
    }

    /// Swap in a newly opened vault, returning the previous one for checkpointing.
    pub fn replace(&self, vault: Vault) -> Result<Option<Vault>> {
        let mut guard = self.lock()?;
        Ok(guard.replace(vault))
    }

    pub fn take(&self) -> Result<Option<Vault>> {
        let mut guard = self.lock()?;
        Ok(guard.take())
    }
}

fn validate_at(root: &Path) -> VaultValidation {
    let mut validation = VaultValidation::empty(root);

    let meta_path = root.join(VAULT_META_FILE);
    let db_path = root.join(VAULT_DB_FILE);

    let meta = match fs::read_to_string(&meta_path) {
        Ok(contents) => match serde_json::from_str::<VaultMeta>(&contents) {
            Ok(meta) => {
                validation.meta = Some(meta.clone());
                Some(meta)
            }
            Err(error) => {
                validation
                    .errors
                    .push(format!("vault.meta.json is not valid JSON: {error}"));
                None
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            validation
                .errors
                .push("vault.meta.json is missing".to_string());
            None
        }
        Err(error) => {
            validation
                .errors
                .push(format!("vault.meta.json cannot be read: {error}"));
            None
        }
    };

    if let Some(meta) = &meta {
        if meta.vault_id.is_nil() {
            validation
                .errors
                .push("vault.meta.json has a nil vaultId".to_string());
        }
        if meta.format_version != VAULT_FORMAT_VERSION {
            validation.errors.push(format!(
                "unsupported vault format {}; expected {}",
                meta.format_version, VAULT_FORMAT_VERSION
            ));
        }
        if meta.schema_version > LATEST_SCHEMA_VERSION {
            validation.errors.push(format!(
                "vault schema version {} is newer than supported version {}",
                meta.schema_version, LATEST_SCHEMA_VERSION
            ));
        }
    }

    if !db_path.is_file() {
        validation.errors.push("vault.db is missing".to_string());
    } else {
        match Database::inspect(&db_path) {
            Ok(inspection) => {
                validation.schema_version = Some(inspection.schema_version);

                if !inspection.integrity_ok {
                    validation.errors.push(format!(
                        "vault.db failed integrity check: {}",
                        inspection.integrity_message
                    ));
                }
                if inspection.schema_version > LATEST_SCHEMA_VERSION {
                    validation.errors.push(format!(
                        "database schema version {} is newer than supported version {}",
                        inspection.schema_version, LATEST_SCHEMA_VERSION
                    ));
                }
                if inspection.schema_version == 0 {
                    validation
                        .warnings
                        .push("database has no applied migrations yet".to_string());
                }
                for path in inspection.unsafe_asset_paths {
                    validation.errors.push(format!(
                        "asset row uses an unsafe or non-portable path: {path}"
                    ));
                }
                if let Some(meta) = &meta {
                    if meta.schema_version != inspection.schema_version {
                        validation.warnings.push(format!(
                            "vault.meta.json schema version {} differs from database version {} (will be reconciled on open)",
                            meta.schema_version, inspection.schema_version
                        ));
                    }
                }
            }
            Err(error) => validation
                .errors
                .push(format!("vault.db cannot be opened: {error}")),
        }
    }

    let assets_dir = root.join(ASSETS_DIR);
    if !assets_dir.is_dir() {
        validation
            .warnings
            .push("assets/ directory is missing and will be created on open".to_string());
    }

    validation.finish()
}

pub fn read_meta(root: impl AsRef<Path>) -> Result<VaultMeta> {
    let path = root.as_ref().join(VAULT_META_FILE);
    let contents = fs::read_to_string(&path).map_err(|error| ChatistoryError::io(&path, error))?;
    serde_json::from_str(&contents).map_err(ChatistoryError::from)
}

pub fn write_meta(root: &Path, meta: &VaultMeta) -> Result<()> {
    let target = root.join(VAULT_META_FILE);
    let temporary = root.join(format!("{VAULT_META_FILE}.tmp"));
    let serialized = serde_json::to_vec_pretty(meta)?;

    {
        use std::io::Write;
        let mut file =
            fs::File::create(&temporary).map_err(|error| ChatistoryError::io(&temporary, error))?;
        file.write_all(&serialized)
            .map_err(|error| ChatistoryError::io(&temporary, error))?;
        file.write_all(b"\n")
            .map_err(|error| ChatistoryError::io(&temporary, error))?;
        file.sync_all()
            .map_err(|error| ChatistoryError::io(&temporary, error))?;
    }

    match fs::rename(&temporary, &target) {
        Ok(()) => Ok(()),
        Err(_) => {
            // Windows cannot atomically replace an existing file with rename(2).
            if target.exists() {
                fs::remove_file(&target).map_err(|error| ChatistoryError::io(&target, error))?;
            }
            fs::rename(&temporary, &target).map_err(|error| ChatistoryError::io(&target, error))
        }
    }
}

fn remove_created_database(root: &Path) {
    for name in [VAULT_DB_FILE, "vault.db-wal", "vault.db-shm"] {
        let _ = fs::remove_file(root.join(name));
    }
}

/// Reject absolute paths, parent traversal, Windows separators and control
/// characters. Asset paths are persisted with forward slashes only.
pub fn is_safe_relative_path(path: &str) -> Result<()> {
    if path.is_empty() || path.len() > 1024 {
        return Err(ChatistoryError::UnsafePath(path.to_string()));
    }
    if path.starts_with('/') || path.contains('\\') || path.contains('\0') {
        return Err(ChatistoryError::UnsafePath(path.to_string()));
    }
    if path.chars().any(|character| character.is_control()) {
        return Err(ChatistoryError::UnsafePath(path.to_string()));
    }

    for (index, component) in path.split('/').enumerate() {
        if component.is_empty() || component == "." || component == ".." {
            return Err(ChatistoryError::UnsafePath(path.to_string()));
        }
        if index == 0 && component.len() == 2 && component.ends_with(':') {
            return Err(ChatistoryError::UnsafePath(path.to_string()));
        }
    }

    Ok(())
}

/// Build the deterministic, content-addressed relative path for an asset.
/// Example: `assets/chatgpt/<conversation>/<sha256>.png`.
pub fn asset_relative_path(
    platform: &str,
    conversation_id: &str,
    sha256: &str,
    mime_type: &str,
) -> Result<String> {
    let sha256 = sha256.to_ascii_lowercase();
    if sha256.len() != 64
        || !sha256
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        return Err(ChatistoryError::InvalidPayload(
            "asset sha256 must be 64 hexadecimal characters".to_string(),
        ));
    }

    let platform = platform.trim();
    if platform.is_empty()
        || conversation_id.trim().is_empty()
        || !platform
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
        || !conversation_id.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '-' || character == '_'
        })
    {
        return Err(ChatistoryError::UnsafePath(format!(
            "assets/{platform}/{conversation_id}"
        )));
    }

    let relative = format!(
        "{ASSETS_DIR}/{platform}/{conversation_id}/{sha256}.{}",
        extension_for_mime(mime_type)
    );
    is_safe_relative_path(&relative)?;
    Ok(relative)
}

/// Resolve a vault-relative asset path to an absolute path, refusing traversal.
pub fn resolve_asset_path(vault_root: &Path, relative_path: &str) -> Result<PathBuf> {
    is_safe_relative_path(relative_path)?;
    if !relative_path.starts_with(&format!("{ASSETS_DIR}/")) {
        return Err(ChatistoryError::UnsafePath(relative_path.to_string()));
    }
    Ok(vault_root.join(relative_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_portable_relative_paths() {
        for path in [
            "assets/chatgpt/0192abc/file.png",
            "assets/gemini/conv_1/hash_img.png",
            "assets/local_llm/0192/file.bin",
        ] {
            assert!(is_safe_relative_path(path).is_ok(), "{path} should be safe");
        }
    }

    #[test]
    fn rejects_traversal_and_absolute_paths() {
        for path in [
            "/etc/passwd",
            "../vault.db",
            "assets/../../vault.db",
            "assets//file.png",
            "assets/./file.png",
            "C:/Windows/system32",
            "assets\\file.png",
            "",
            "assets/\0file.png",
        ] {
            assert!(
                is_safe_relative_path(path).is_err(),
                "{path} should be rejected"
            );
        }
    }

    #[test]
    fn builds_content_addressed_asset_paths() {
        let sha = "a".repeat(64);
        let path = asset_relative_path("chatgpt", "0192-conv", &sha, "image/png").unwrap();
        assert_eq!(path, format!("assets/chatgpt/0192-conv/{sha}.png"));
        assert!(is_safe_relative_path(&path).is_ok());

        assert!(asset_relative_path("chatgpt", "../escape", &sha, "image/png").is_err());
        assert!(asset_relative_path("chatgpt", "conv", "short", "image/png").is_err());
    }

    #[test]
    fn resolves_only_assets_prefix() {
        let root = Path::new("/tmp/vault");
        assert_eq!(
            resolve_asset_path(root, "assets/chatgpt/c/a.png").unwrap(),
            root.join("assets/chatgpt/c/a.png")
        );
        assert!(resolve_asset_path(root, "vault.db").is_err());
        assert!(resolve_asset_path(root, "assets/../vault.db").is_err());
    }

    #[test]
    fn meta_round_trips() {
        let directory = tempfile::tempdir().expect("temp dir");
        let meta = VaultMeta {
            vault_id: Uuid::now_v7(),
            format_version: VAULT_FORMAT_VERSION,
            schema_version: LATEST_SCHEMA_VERSION,
            created_at: 1,
            updated_at: 2,
            app_version: "0.1.0".to_string(),
        };

        write_meta(directory.path(), &meta).unwrap();
        assert_eq!(read_meta(directory.path()).unwrap(), meta);
        assert!(!directory.path().join("vault.meta.json.tmp").exists());
    }
}
