mod common;

use std::collections::HashMap;

use chatistory_lib::db::Database;
use chatistory_lib::ingest::{process_payload, IngestConversationPayload, Platform};
use chatistory_lib::vault::Vault;
use rusqlite::params;

fn parents_by_external_id(database: &Database) -> HashMap<String, Option<String>> {
    database
        .with_connection(|conn| {
            let mut statement = conn.prepare(
                "SELECT m.external_message_id, p.external_message_id
                 FROM messages m
                 LEFT JOIN messages p ON p.id = m.parent_message_id",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })?;

            let mut parents = HashMap::new();
            for row in rows {
                let (external_id, parent) = row?;
                parents.insert(external_id, parent);
            }
            Ok(parents)
        })
        .unwrap()
}

fn external_to_internal(database: &Database) -> HashMap<String, String> {
    database
        .with_connection(|conn| {
            let mut statement = conn.prepare("SELECT external_message_id, id FROM messages")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut mapping = HashMap::new();
            for row in rows {
                let (external, internal) = row?;
                mapping.insert(external, internal);
            }
            Ok(mapping)
        })
        .unwrap()
}

#[test]
fn re_ingesting_the_same_payload_is_idempotent() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let database = vault.db();
    let payload = common::branching_payload();

    let first = process_payload(database, &payload).expect("first ingest");
    assert!(first.created_conversation);
    assert_eq!(first.inserted_messages, 5);
    assert_eq!(first.updated_messages, 0);
    assert_eq!(first.unchanged_messages, 0);
    assert_eq!(first.pending_assets, 1);

    let ids_after_first = external_to_internal(database);
    assert_eq!(ids_after_first.len(), 5);

    let stats = database.stats().unwrap();
    assert_eq!(stats.conversations, 1);
    assert_eq!(stats.messages, 5);

    let second = process_payload(database, &payload).expect("second ingest");
    assert!(!second.created_conversation);
    assert_eq!(second.conversation_id, first.conversation_id);
    assert_eq!(second.inserted_messages, 0);
    assert_eq!(second.updated_messages, 0);
    assert_eq!(second.unchanged_messages, 5);

    let stats = database.stats().unwrap();
    assert_eq!(stats.conversations, 1);
    assert_eq!(stats.messages, 5);
    assert_eq!(external_to_internal(database), ids_after_first);
}

#[test]
fn preserves_branching_parent_links() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let database = vault.db();

    let outcome = process_payload(database, &common::branching_payload()).expect("ingest");
    assert_eq!(outcome.unresolved_parents, 0);

    let ids = external_to_internal(database);
    let parents = parents_by_external_id(database);

    assert_eq!(parents["u1"], None);
    assert_eq!(parents["a1"].as_deref(), Some("u1"));
    assert_eq!(parents["a2"].as_deref(), Some("u1"));
    assert_eq!(parents["u2"].as_deref(), Some("a1"));
    assert_eq!(parents["u3"].as_deref(), Some("a2"));

    // Siblings point at the same internal parent UUID, and the two branches do
    // not collapse into one another.
    assert_ne!(ids["a1"], ids["a2"]);
    assert_ne!(ids["u2"], ids["u3"]);

    let dangling_children: i64 = database
        .with_connection(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM messages
                 WHERE parent_message_id IS NOT NULL
                   AND parent_message_id NOT IN (SELECT id FROM messages)",
                [],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(dangling_children, 0);
}

#[test]
fn resolves_forward_parent_references_regardless_of_message_order() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let database = vault.db();

    let mut payload = common::branching_payload();
    payload.messages.reverse();

    let outcome = process_payload(database, &payload).expect("ingest reversed payload");
    assert_eq!(outcome.unresolved_parents, 0);

    let ids = external_to_internal(database);
    let parents = parents_by_external_id(database);
    assert_eq!(parents["a1"].as_deref(), Some("u1"));
    assert_eq!(parents["u3"].as_deref(), Some("a2"));
    assert_ne!(ids["a1"], ids["u1"]);
}

#[test]
fn updating_content_does_not_duplicate_messages() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let database = vault.db();

    let mut payload = common::branching_payload();
    process_payload(database, &payload).expect("first ingest");
    let ids_before = external_to_internal(database);

    payload.title = "Branching tree (edited)".to_string();
    payload.updated_at = common::T2 + 5000;
    payload.messages[1].content_markdown = "Entanglement now explained differently.".to_string();
    payload.messages[1].thinking_markdown = Some("new reasoning".to_string());

    let outcome = process_payload(database, &payload).expect("second ingest");
    assert!(!outcome.created_conversation);
    assert_eq!(outcome.inserted_messages, 0);
    assert_eq!(outcome.updated_messages, 1);
    assert_eq!(outcome.unchanged_messages, 4);

    let stats = database.stats().unwrap();
    assert_eq!(stats.conversations, 1);
    assert_eq!(stats.messages, 5);
    assert_eq!(external_to_internal(database), ids_before);

    let title: String = database
        .with_connection(|conn| {
            Ok(conn.query_row(
                "SELECT title FROM conversations WHERE id = ?1",
                params![outcome.conversation_id],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(title, "Branching tree (edited)");
}

#[test]
fn partial_payloads_do_not_erase_known_parents() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let database = vault.db();

    let mut payload = common::branching_payload();
    process_payload(database, &payload).expect("full ingest");

    // An adapter re-sends only a subset, without parent information.
    payload.messages = vec![
        common::message(
            "a1",
            None,
            chatistory_lib::ingest::MessageRole::Assistant,
            "subset",
        ),
        common::message(
            "a2",
            None,
            chatistory_lib::ingest::MessageRole::Assistant,
            "subset",
        ),
    ];

    let outcome = process_payload(database, &payload).expect("partial ingest");
    assert_eq!(outcome.unresolved_parents, 0);
    assert_eq!(outcome.inserted_messages, 0);

    let ids = external_to_internal(database);
    let parents = parents_by_external_id(database);
    assert_eq!(parents["a1"].as_deref(), Some("u1"));
    assert_eq!(parents["a2"].as_deref(), Some("u1"));
    assert_ne!(ids["a1"], ids["a2"]);
    assert_eq!(database.stats().unwrap().messages, 5);
}

#[test]
fn unresolved_parents_resolve_when_the_tree_arrives_later() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let database = vault.db();

    let mut payload = common::branching_payload();
    payload.messages = vec![common::message(
        "a1",
        Some("u1"),
        chatistory_lib::ingest::MessageRole::Assistant,
        "answer",
    )];

    let first = process_payload(database, &payload).expect("partial ingest");
    assert_eq!(first.unresolved_parents, 1);
    assert_eq!(parents_by_external_id(database)["a1"], None);

    payload.messages = vec![
        common::message(
            "u1",
            None,
            chatistory_lib::ingest::MessageRole::User,
            "question",
        ),
        common::message(
            "a1",
            Some("u1"),
            chatistory_lib::ingest::MessageRole::Assistant,
            "answer",
        ),
    ];

    let second = process_payload(database, &payload).expect("complete ingest");
    assert_eq!(second.unresolved_parents, 0);
    assert_eq!(second.inserted_messages, 1);

    let ids = external_to_internal(database);
    assert_eq!(
        parents_by_external_id(database)["a1"].as_deref(),
        Some("u1")
    );
    assert_ne!(ids["a1"], ids["u1"]);
}

#[test]
fn separates_conversations_by_platform() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let database = vault.db();

    let chatgpt = common::simple_payload(
        "shared-external-id",
        Platform::Chatgpt,
        "ChatGPT thread",
        "hello from chatgpt",
        "reply",
    );
    let claude = common::simple_payload(
        "shared-external-id",
        Platform::Claude,
        "Claude thread",
        "hello from claude",
        "reply",
    );

    let first = process_payload(database, &chatgpt).expect("chatgpt");
    let second = process_payload(database, &claude).expect("claude");

    assert_ne!(first.conversation_id, second.conversation_id);
    assert_eq!(database.stats().unwrap().conversations, 2);
}

#[test]
fn invalid_payloads_are_rejected_without_partial_writes() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let database = vault.db();

    let mut invalid: IngestConversationPayload = common::branching_payload();
    invalid.messages.push(invalid.messages[0].clone());

    let error = process_payload(database, &invalid).expect_err("duplicate ids must fail");
    assert!(error.to_string().contains("duplicate message"));

    assert_eq!(database.stats().unwrap().conversations, 0);
    assert_eq!(database.stats().unwrap().messages, 0);
}

#[test]
fn replace_messages_prunes_stale_messages_and_keeps_search_index_in_sync() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let database = vault.db();

    let mut payload = common::branching_payload();
    process_payload(database, &payload).expect("first ingest");
    assert_eq!(database.stats().unwrap().messages, 5);

    // A complete authoritative re-capture removes stale fragmented messages
    // that are not part of the new snapshot.
    payload.replace_messages = true;
    payload.messages = vec![
        common::message(
            "u1",
            None,
            chatistory_lib::ingest::MessageRole::User,
            "question",
        ),
        common::message(
            "a2",
            Some("u1"),
            chatistory_lib::ingest::MessageRole::Assistant,
            "refreshed answer",
        ),
    ];

    let outcome = process_payload(database, &payload).expect("replace ingest");
    assert!(!outcome.created_conversation);
    assert_eq!(database.stats().unwrap().messages, 2);

    let ids = external_to_internal(database);
    assert_eq!(ids.len(), 2);
    assert!(ids.contains_key("u1"));
    assert!(ids.contains_key("a2"));
    assert_eq!(
        parents_by_external_id(database)["a2"].as_deref(),
        Some("u1")
    );

    let fts_rows: i64 = database
        .with_connection(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM messages_fts", [], |row| row.get(0))?)
        })
        .unwrap();
    assert_eq!(fts_rows, 2);

    let dangling_parents: i64 = database
        .with_connection(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM messages
                 WHERE parent_message_id IS NOT NULL
                   AND parent_message_id NOT IN (SELECT id FROM messages)",
                [],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(dangling_parents, 0);
}

#[test]
fn partial_updates_preserve_richer_existing_fields_and_prevent_cycles() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let database = vault.db();

    let mut initial = common::simple_payload(
        "conv-preserve",
        Platform::Chatgpt,
        "Rich Title",
        "Prompt text",
        "Detailed answer",
    );
    initial.model_slug = Some("gpt-4o".to_string());
    initial.messages[1].thinking_markdown = Some("deep chain of thought".to_string());
    initial.messages[1].model_slug = Some("o3".to_string());
    initial.messages[1].raw_payload_json = Some(r#"{"raw":true}"#.to_string());
    process_payload(database, &initial).expect("initial ingest");

    // Stale/DOM fallback omits thinking, model, raw JSON, and sends empty title.
    let mut partial = common::simple_payload(
        "conv-preserve",
        Platform::Chatgpt,
        "Untitled",
        "Prompt text",
        "Detailed answer",
    );
    partial.updated_at = initial.updated_at - 1000;
    partial.model_slug = None;
    partial.messages[1].thinking_markdown = None;
    partial.messages[1].model_slug = None;
    partial.messages[1].raw_payload_json = None;
    partial.messages[1].content_markdown = "".to_string();
    partial.messages[1].created_at = 0;
    process_payload(database, &partial).expect("partial ingest");

    // Cross-payload cycle attempt: send ONLY u1 -> a1 while DB has a1 -> u1.
    let mut cycle_attempt = common::simple_payload(
        "conv-preserve",
        Platform::Chatgpt,
        "Rich Title",
        "Prompt text",
        "Detailed answer",
    );
    cycle_attempt.messages.truncate(1);
    cycle_attempt.messages[0].external_parent_id = Some("a1".to_string());
    process_payload(database, &cycle_attempt).expect("cross-payload cycle rejected safely");

    let detail = database
        .get_conversation(
            &database
                .find_conversation_id("chatgpt", "conv-preserve")
                .unwrap()
                .unwrap(),
        )
        .expect("get detail");
    assert_eq!(detail.title, "Rich Title");
    assert_eq!(detail.model_slug.as_deref(), Some("gpt-4o"));

    let u1 = detail
        .messages
        .iter()
        .find(|m| m.external_message_id == "u1")
        .unwrap();
    let a1 = detail
        .messages
        .iter()
        .find(|m| m.external_message_id == "a1")
        .unwrap();
    assert_eq!(
        u1.parent_message_id, None,
        "cross-payload cycle must be rejected"
    );
    assert_eq!(a1.parent_message_id.as_deref(), Some(u1.id.as_str()));
    assert_eq!(a1.content_markdown, "Detailed answer");
    assert_eq!(
        a1.thinking_markdown.as_deref(),
        Some("deep chain of thought")
    );
    assert_eq!(a1.model_slug.as_deref(), Some("o3"));
    assert_eq!(a1.raw_payload_json.as_deref(), Some(r#"{"raw":true}"#));
}

#[test]
fn same_sha256_assets_attach_to_multiple_messages() {
    use chatistory_lib::ingest::{store_asset_bytes, AssetType, NewAsset};

    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let payload = common::branching_payload();
    let outcome = process_payload(vault.db(), &payload).expect("ingest");
    let detail = vault
        .db()
        .get_conversation(&outcome.conversation_id)
        .expect("detail");
    let m1 = detail
        .messages
        .iter()
        .find(|m| m.external_message_id == "a1")
        .unwrap();
    let m2 = detail
        .messages
        .iter()
        .find(|m| m.external_message_id == "a2")
        .unwrap();

    let bytes = b"shared-image-bytes-across-branches";
    let first = store_asset_bytes(
        vault.db(),
        vault.root(),
        NewAsset {
            conversation_id: &outcome.conversation_id,
            message_id: Some(&m1.id),
            asset_type: AssetType::Image,
            mime_type: "image/png",
            original_filename: Some("branch1.png"),
            source_url: None,
        },
        bytes,
    )
    .expect("first store");
    let second = store_asset_bytes(
        vault.db(),
        vault.root(),
        NewAsset {
            conversation_id: &outcome.conversation_id,
            message_id: Some(&m2.id),
            asset_type: AssetType::Image,
            mime_type: "image/png",
            original_filename: Some("branch2.png"),
            source_url: None,
        },
        bytes,
    )
    .expect("second store");

    assert_eq!(first.sha256, second.sha256);
    assert_eq!(first.relative_path, second.relative_path);
    assert_ne!(first.asset_id, second.asset_id);
    assert!(second.deduplicated);

    let after = vault
        .db()
        .get_conversation(&outcome.conversation_id)
        .expect("detail after");
    assert_eq!(
        after
            .messages
            .iter()
            .find(|m| m.id == m1.id)
            .unwrap()
            .assets
            .len(),
        1
    );
    assert_eq!(
        after
            .messages
            .iter()
            .find(|m| m.id == m2.id)
            .unwrap()
            .assets
            .len(),
        1
    );
}

#[test]
fn decodes_data_urls_for_local_assets() {
    use chatistory_lib::ingest::decode_data_url;

    let (bytes, mime) = decode_data_url("data:image/png;base64,aGVsbG8=").expect("decode b64");
    assert_eq!(bytes, b"hello");
    assert_eq!(mime.as_deref(), Some("image/png"));

    let (plain, mime) = decode_data_url("data:text/plain,hello%20world").expect("decode plain");
    assert_eq!(plain, b"hello world");
    assert_eq!(mime.as_deref(), Some("text/plain"));
    assert!(decode_data_url("https://example.com/a.png").is_none());
}
