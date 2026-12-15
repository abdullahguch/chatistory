mod common;

use std::fs;
use std::path::Path;

use chatistory_lib::ingest::{
    persist_payload_assets, process_payload, PreparedAsset, PreparedAssetContent,
};
use chatistory_lib::vault::{export_vault, merge_vault, Vault, VAULT_DB_FILE, VAULT_META_FILE};

fn seed_branching_vault(vault: &Vault) -> String {
    let payload = common::branching_payload();
    let outcome = process_payload(vault.db(), &payload).expect("ingest payload");
    let prepared = vec![PreparedAsset {
        message_index: 1,
        asset_index: 0,
        content: PreparedAssetContent::Bytes {
            bytes: b"fake png bytes for merge test".to_vec(),
            mime_type: Some("image/png".to_string()),
        },
    }];
    let assets = persist_payload_assets(vault, &payload, &prepared).expect("persist assets");
    assert_eq!(assets.stored, 1);

    let detail = vault
        .db()
        .get_conversation(&outcome.conversation_id)
        .expect("read conversation");
    assert_eq!(detail.messages.len(), 5);
    assert_eq!(detail.messages[0].external_message_id, "u1");
    let a1 = detail
        .messages
        .iter()
        .find(|message| message.external_message_id == "a1")
        .expect("a1");
    let u1_id = detail
        .messages
        .iter()
        .find(|message| message.external_message_id == "u1")
        .expect("u1")
        .id
        .clone();
    assert_eq!(a1.parent_message_id.as_deref(), Some(u1_id.as_str()));
    assert_eq!(a1.assets.len(), 1);
    assert!(a1.assets[0].relative_path.starts_with("assets/chatgpt/"));

    outcome.conversation_id
}

#[test]
fn reader_returns_branching_messages_and_assets() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("vault");
    let conversation_id = seed_branching_vault(&vault);

    let detail = vault
        .db()
        .get_conversation(&conversation_id)
        .expect("detail");
    assert_eq!(detail.platform, "chatgpt");
    assert_eq!(detail.title, "Branching tree");
    assert_eq!(detail.model_slug.as_deref(), Some("gpt-4o"));

    let a1 = detail
        .messages
        .iter()
        .find(|message| message.external_message_id == "a1")
        .expect("a1");
    let a2 = detail
        .messages
        .iter()
        .find(|message| message.external_message_id == "a2")
        .expect("a2");
    assert_eq!(
        a1.parent_message_id, a2.parent_message_id,
        "regenerations share the same parent branch point"
    );
    assert_eq!(a1.thinking_markdown.as_deref(), Some("step by step"));
    assert_eq!(a1.assets[0].mime_type, "image/png");
    assert_eq!(a1.assets[0].download_status, "completed");

    // Files backing the returned relative path are readable.
    let absolute = vault.root().join(&a1.assets[0].relative_path);
    assert_eq!(
        fs::read(&absolute).expect("asset bytes"),
        b"fake png bytes for merge test"
    );
}

#[test]
fn search_can_be_scoped_to_a_conversation() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("vault");
    let conversation_id = seed_branching_vault(&vault);

    let options = chatistory_lib::db::SearchOptions {
        conversation_id: Some(conversation_id.clone()),
        ..chatistory_lib::db::SearchOptions::default()
    };
    let hits = vault
        .db()
        .search_messages("entanglement", &options)
        .expect("search");
    assert!(!hits.is_empty());
    assert!(hits
        .iter()
        .all(|hit| hit.conversation_id == conversation_id));

    let other = chatistory_lib::db::SearchOptions {
        conversation_id: Some("does-not-exist".to_string()),
        ..chatistory_lib::db::SearchOptions::default()
    };
    assert!(vault
        .db()
        .search_messages("entanglement", &other)
        .unwrap()
        .is_empty());
}

#[test]
fn export_and_merge_restore_archive_deterministically() {
    let directory = tempfile::tempdir().expect("temp dir");
    let source = Vault::create(directory.path().join("source")).expect("source vault");
    let source_conversation = seed_branching_vault(&source);

    let archive_path = directory.path().join("backup");
    let report = export_vault(&source, &archive_path).expect("export");
    let archive = directory.path().join("backup.aivault");
    assert_eq!(report.path, archive.display().to_string());
    assert!(archive.is_file());
    assert_eq!(report.conversations, 1);
    assert_eq!(report.messages, 5);
    assert_eq!(report.assets, 1);
    assert!(report.bytes > 0);

    // Archive is a real zip containing the expected entries.
    let file = fs::File::open(&archive).expect("archive file");
    let mut zip = zip::ZipArchive::new(file).expect("zip archive");
    let names: Vec<String> = (0..zip.len())
        .map(|index| zip.by_index(index).unwrap().name().to_string())
        .collect();
    assert!(names.iter().any(|name| name == "manifest.json"));
    assert!(names.iter().any(|name| name == VAULT_META_FILE));
    assert!(names.iter().any(|name| name == VAULT_DB_FILE));
    assert!(names.iter().any(|name| name.starts_with("assets/chatgpt/")));

    let target = Vault::create(directory.path().join("target")).expect("target vault");
    let first = merge_vault(&archive, &target).expect("first merge");
    assert_eq!(first.source_kind, "archive");
    assert_eq!(first.conversations_seen, 1);
    assert_eq!(first.conversations_added, 1);
    assert_eq!(first.messages_added, 5);
    assert_eq!(first.assets_added, 1);
    assert_eq!(first.assets_deduplicated, 0);
    assert_eq!(first.skipped, 0);

    let target_conversation = target
        .db()
        .list_conversations(10, 0)
        .unwrap()
        .into_iter()
        .next()
        .expect("merged conversation");
    assert_eq!(target_conversation.external_id, "conv-branch-1");
    let detail = target
        .db()
        .get_conversation(&target_conversation.id)
        .expect("merged detail");
    assert_eq!(detail.messages.len(), 5);
    assert_eq!(
        detail
            .messages
            .iter()
            .filter(|m| m.assets.len() == 1)
            .count(),
        1
    );
    let asset = detail
        .messages
        .iter()
        .flat_map(|message| message.assets.iter())
        .next()
        .expect("merged asset");
    assert!(asset.relative_path.starts_with("assets/chatgpt/"));
    assert_eq!(
        fs::read(target.root().join(&asset.relative_path)).expect("merged asset bytes"),
        b"fake png bytes for merge test"
    );
    assert!(target.db().unsafe_asset_paths().unwrap().is_empty());

    // Parent links are preserved and refer to target-internal ids.
    let a1 = detail
        .messages
        .iter()
        .find(|message| message.external_message_id == "a1")
        .unwrap();
    let u1 = detail
        .messages
        .iter()
        .find(|message| message.external_message_id == "u1")
        .unwrap();
    assert_eq!(a1.parent_message_id.as_deref(), Some(u1.id.as_str()));

    // Merging the same archive again is idempotent.
    let second = merge_vault(&archive, &target).expect("second merge");
    assert_eq!(second.conversations_seen, 1);
    assert_eq!(second.conversations_added, 0);
    assert_eq!(second.conversations_updated, 0);
    assert_eq!(second.messages_added, 0);
    assert_eq!(second.messages_updated, 0);
    assert_eq!(second.assets_added, 0);
    assert_eq!(second.assets_deduplicated, 1);
    assert_eq!(second.skipped, 0);

    // Counts did not drift.
    let summary = target.summary().unwrap();
    assert_eq!(summary.conversations, 1);
    assert_eq!(summary.messages, 5);
    assert_eq!(summary.assets, 1);

    // The original source conversation id was preserved because there was no conflict.
    assert_eq!(detail.id, source_conversation);
}

#[test]
fn merge_accepts_a_raw_vault_directory() {
    let directory = tempfile::tempdir().expect("temp dir");
    let source_root = directory.path().join("source");
    let source = Vault::create(&source_root).expect("source vault");
    seed_branching_vault(&source);
    source.checkpoint().expect("checkpoint");
    drop(source);

    let target = Vault::create(directory.path().join("target")).expect("target vault");
    let report = merge_vault(&source_root, &target).expect("merge directory");
    assert_eq!(report.source_kind, "directory");
    assert_eq!(report.conversations_added, 1);
    assert_eq!(report.assets_added, 1);
    assert_eq!(target.summary().unwrap().messages, 5);
}

#[test]
fn export_uses_aivault_suffix_when_missing() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("vault");
    let report = export_vault(&vault, &directory.path().join("archive")).expect("export");
    assert!(report.path.ends_with(".aivault"));
    assert!(Path::new(&report.path).is_file());
}
