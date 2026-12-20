mod common;

use chatistory_lib::db::{
    Database, SearchHit, SearchOptions, SNIPPET_MARK_END, SNIPPET_MARK_START,
};
use chatistory_lib::ingest::{process_payload, Platform};
use chatistory_lib::vault::Vault;
use rusqlite::params;

fn search(database: &Database, query: &str, platform: Option<&str>) -> Vec<SearchHit> {
    database
        .search_messages(
            query,
            &SearchOptions {
                limit: 50,
                offset: 0,
                platform: platform.map(str::to_string),
                conversation_id: None,
            },
        )
        .unwrap_or_else(|error| panic!("search for {query:?} failed: {error}"))
}

fn fts_row_count(database: &Database) -> i64 {
    database
        .with_connection(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM messages_fts", [], |row| row.get(0))?)
        })
        .unwrap()
}

#[test]
fn fts5_stays_in_sync_with_inserts_updates_and_deletes() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let database = vault.db();

    let payload = common::simple_payload(
        "conv-fts",
        Platform::Chatgpt,
        "Alpha Project",
        "quantum entanglement notes",
        "physics discussion",
    );
    process_payload(database, &payload).expect("ingest");

    let hits = search(database, "quantum", None);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].conversation_title, "Alpha Project");
    assert_eq!(hits[0].platform, "chatgpt");
    assert_eq!(hits[0].role, "user");
    assert!(hits[0].snippet.to_lowercase().contains("quantum"));
    assert!(
        hits[0].snippet.contains(SNIPPET_MARK_START) && hits[0].snippet.contains(SNIPPET_MARK_END),
        "snippet should mark matches with private-use delimiters"
    );

    // Conversation titles are indexed on every message FTS row.
    let title_hits = search(database, "alpha", None);
    assert!(!title_hits.is_empty());
    assert!(title_hits
        .iter()
        .all(|hit| hit.conversation_title == "Alpha Project"));

    assert_eq!(search(database, "physics", None).len(), 1);
    assert_eq!(search(database, "nonexistentterm", None).len(), 0);

    // Re-ingest with changed content and title. FTS must drop stale terms.
    let mut updated = payload.clone();
    updated.title = "Beta Project".to_string();
    updated.updated_at = common::T2 + 1000;
    updated.messages[0].content_markdown = "relativity notes".to_string();
    process_payload(database, &updated).expect("update ingest");

    assert!(search(database, "quantum", None).is_empty());
    assert_eq!(search(database, "relativity", None).len(), 1);
    assert!(search(database, "alpha", None).is_empty());
    assert!(!search(database, "beta", None).is_empty());

    // Direct DELETE exercises trg_messages_ad.
    database
        .with_connection(|conn| {
            conn.execute("DELETE FROM messages WHERE external_message_id = 'u1'", [])?;
            Ok(())
        })
        .unwrap();
    assert!(search(database, "relativity", None).is_empty());
    assert_eq!(search(database, "physics", None).len(), 1);

    // Deleting the conversation must cascade through messages and FTS.
    database
        .with_connection(|conn| {
            conn.execute(
                "DELETE FROM conversations WHERE external_id = ?1",
                params![updated.external_id],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(fts_row_count(database), 0);
}

#[test]
fn filters_search_results_by_platform() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let database = vault.db();

    process_payload(
        database,
        &common::simple_payload(
            "conv-chatgpt",
            Platform::Chatgpt,
            "ChatGPT thread",
            "sharedtoken alpha",
            "reply",
        ),
    )
    .expect("chatgpt");

    process_payload(
        database,
        &common::simple_payload(
            "conv-claude",
            Platform::Claude,
            "Claude thread",
            "sharedtoken beta",
            "reply",
        ),
    )
    .expect("claude");

    assert_eq!(search(database, "sharedtoken", None).len(), 2);
    assert_eq!(search(database, "sharedtoken", Some("chatgpt")).len(), 1);
    assert_eq!(search(database, "sharedtoken", Some("claude")).len(), 1);
    assert_eq!(search(database, "sharedtoken", Some("gemini")).len(), 0);

    let chatgpt_hits = search(database, "sharedtoken", Some("chatgpt"));
    assert_eq!(chatgpt_hits[0].conversation_title, "ChatGPT thread");
}

#[test]
fn hostile_or_empty_queries_never_produce_fts_syntax_errors() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let database = vault.db();

    process_payload(
        database,
        &common::simple_payload(
            "conv-injection",
            Platform::Chatgpt,
            "Titles",
            "ordinary content",
            "reply",
        ),
    )
    .expect("ingest");

    for query in [
        "\"",
        "*",
        "NEAR(foo bar",
        "-term",
        "content:title",
        "AND OR NOT",
        "   ",
        "",
        "🚀 emoji",
    ] {
        assert!(
            database
                .search_messages(query, &SearchOptions::default())
                .is_ok(),
            "query {query:?} should not error"
        );
    }
}

#[test]
fn paginates_search_results() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let database = vault.db();

    let mut payload = common::simple_payload(
        "conv-page",
        Platform::Chatgpt,
        "Pagination",
        "needle one",
        "needle two",
    );
    payload.messages = (0..5)
        .map(|index| {
            common::message(
                &format!("m{index}"),
                None,
                chatistory_lib::ingest::MessageRole::User,
                "needle in a haystack",
            )
        })
        .collect();
    process_payload(database, &payload).expect("ingest");

    let page = |offset: usize| {
        database
            .search_messages(
                "needle",
                &SearchOptions {
                    limit: 2,
                    offset,
                    ..SearchOptions::default()
                },
            )
            .unwrap()
    };

    assert_eq!(page(0).len(), 2);
    assert_eq!(page(2).len(), 2);
    assert_eq!(page(4).len(), 1);
    assert_eq!(page(6).len(), 0);
}
