mod common;

use std::fs;

use chatistory_lib::vault::{
    is_safe_relative_path, resolve_asset_path, Vault, ASSETS_DIR, VAULT_DB_FILE,
    VAULT_FORMAT_VERSION, VAULT_META_FILE,
};
use rusqlite::params;

#[test]
fn creates_a_portable_vault_layout() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("MyVault");

    let vault = Vault::create(&root).expect("create vault");

    assert!(vault.root().is_dir());
    assert!(vault.root().join(VAULT_DB_FILE).is_file());
    assert!(vault.root().join(VAULT_META_FILE).is_file());
    assert!(vault.root().join(ASSETS_DIR).is_dir());
    assert!(!vault.root().join(format!("{VAULT_META_FILE}.tmp")).exists());

    let meta = vault.meta();
    assert!(!meta.vault_id.is_nil());
    assert_eq!(meta.format_version, VAULT_FORMAT_VERSION);
    assert_eq!(
        meta.schema_version,
        chatistory_lib::db::LATEST_SCHEMA_VERSION
    );
    assert!(meta.created_at > 0);
    assert_eq!(meta.updated_at, meta.created_at);

    let summary = vault.summary().expect("summary");
    assert_eq!(summary.conversations, 0);
    assert_eq!(summary.messages, 0);
    assert_eq!(summary.assets, 0);
    assert_eq!(summary.vault_id, meta.vault_id);

    let on_disk: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(vault.root().join(VAULT_META_FILE)).unwrap())
            .unwrap();
    assert_eq!(on_disk["formatVersion"], VAULT_FORMAT_VERSION);
    assert_eq!(on_disk["vaultId"], meta.vault_id.to_string());
}

#[test]
fn validates_and_reopens_a_vault_with_stable_identity() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("vault");

    let vault = Vault::create(&root).expect("create vault");
    let vault_id = vault.meta().vault_id;
    let canonical_root = vault.root().to_path_buf();
    drop(vault);

    let validation = Vault::validate(&root);
    assert!(
        validation.valid,
        "unexpected errors: {:?}",
        validation.errors
    );
    assert!(validation.errors.is_empty());
    assert_eq!(
        validation.schema_version,
        Some(chatistory_lib::db::LATEST_SCHEMA_VERSION)
    );

    let reopened = Vault::open(&root).expect("reopen vault");
    assert_eq!(reopened.meta().vault_id, vault_id);
    assert_eq!(reopened.root(), canonical_root.as_path());
    assert_eq!(
        reopened.meta().schema_version,
        chatistory_lib::db::LATEST_SCHEMA_VERSION
    );
}

#[test]
fn refuses_to_overwrite_an_existing_vault() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("vault");

    let vault = Vault::create(&root).expect("create vault");
    drop(vault);

    let error = Vault::create(&root).expect_err("second create must fail");
    assert!(matches!(
        error,
        chatistory_lib::ChatistoryError::VaultExists(_)
    ));
}

#[test]
fn refuses_an_orphaned_database() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("vault");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join(VAULT_DB_FILE), b"not a vault").unwrap();

    let error = Vault::create(&root).expect_err("orphaned database must be rejected");
    assert!(matches!(
        error,
        chatistory_lib::ChatistoryError::InvalidVault { .. }
    ));
}

#[test]
fn reports_invalid_directories_without_panicking() {
    let directory = tempfile::tempdir().expect("temp dir");
    let empty = directory.path().join("empty");
    fs::create_dir_all(&empty).unwrap();

    let validation = Vault::validate(&empty);
    assert!(!validation.valid);
    assert!(validation
        .errors
        .iter()
        .any(|error| error.contains("vault.meta.json")));

    let missing = directory.path().join("does-not-exist");
    let validation = Vault::validate(&missing);
    assert!(!validation.valid);

    assert!(Vault::open(&missing).is_err());
}

#[test]
fn repairs_a_missing_assets_directory_on_open() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("vault");

    let vault = Vault::create(&root).expect("create vault");
    let canonical = vault.root().to_path_buf();
    drop(vault);

    fs::remove_dir_all(canonical.join(ASSETS_DIR)).unwrap();

    let validation = Vault::validate(&canonical);
    assert!(validation.valid);
    assert!(validation
        .warnings
        .iter()
        .any(|warning| warning.contains("assets/")));

    let reopened = Vault::open(&canonical).expect("open should recreate assets/");
    assert!(reopened.assets_dir().is_dir());
}

#[test]
fn rejects_absolute_asset_paths_found_in_the_database() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("vault");
    let vault = Vault::create(&root).expect("create vault");

    vault
        .db()
        .with_connection(|conn| {
            conn.execute(
                "INSERT INTO conversations (
                    id, platform, source_type, external_id, title, created_at, updated_at
                 ) VALUES ('c1', 'chatgpt', 'web_extension', 'ext-1', 'T', 1, 1)",
                [],
            )?;
            conn.execute(
                "INSERT INTO assets (
                    id, conversation_id, asset_type, mime_type, relative_path,
                    sha256, byte_size, download_status, created_at
                 ) VALUES ('a1', 'c1', 'image', 'image/png', '/etc/passwd', 'x', 1, 'completed', 1)",
                params![],
            )?;
            Ok(())
        })
        .expect("seed asset");

    vault.checkpoint().expect("checkpoint");
    let canonical = vault.root().to_path_buf();
    drop(vault);

    let validation = Vault::validate(&canonical);
    assert!(!validation.valid);
    assert!(validation
        .errors
        .iter()
        .any(|error| error.contains("unsafe or non-portable path")));

    assert!(Vault::open(&canonical).is_err());
}

#[test]
fn relative_path_guards_hold() {
    assert!(is_safe_relative_path("assets/chatgpt/conv/file.png").is_ok());
    assert!(is_safe_relative_path("../vault.db").is_err());
    assert!(is_safe_relative_path("/tmp/file.png").is_err());

    let root = std::path::Path::new("/tmp/vault");
    assert!(resolve_asset_path(root, "assets/chatgpt/conv/file.png").is_ok());
    assert!(resolve_asset_path(root, "assets/../vault.db").is_err());
    assert!(resolve_asset_path(root, "vault.meta.json").is_err());
}
