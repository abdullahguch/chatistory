mod common;

use chatistory_lib::db::{Database, LATEST_SCHEMA_VERSION};
use chatistory_lib::vault::Vault;
use rusqlite::params;

fn table_exists(database: &Database, name: &str) -> bool {
    database
        .with_connection(|conn| {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = ?1)",
                params![name],
                |row| row.get(0),
            )?;
            Ok(exists)
        })
        .unwrap()
}

#[test]
fn applies_the_canonical_schema_once() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let database = vault.db();

    assert_eq!(database.schema_version().unwrap(), LATEST_SCHEMA_VERSION);

    let applied: Vec<(i64, i64)> = database
        .with_connection(|conn| {
            let mut statement =
                conn.prepare("SELECT version, applied_at FROM schema_migrations ORDER BY version")?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            let mut values = Vec::new();
            for row in rows {
                values.push(row?);
            }
            Ok(values)
        })
        .unwrap();

    assert_eq!(applied.len(), 2);
    assert_eq!(applied[0].0, 1);
    assert_eq!(applied[1].0, LATEST_SCHEMA_VERSION);
    assert!(applied[0].1 > 0);
    assert!(applied[1].1 > 0);

    for index in ["idx_assets_conv_sha256", "idx_assets_message"] {
        assert!(table_exists(database, index), "missing index {index}");
    }

    for table in [
        "conversations",
        "messages",
        "assets",
        "messages_fts",
        "schema_migrations",
    ] {
        assert!(table_exists(database, table), "missing table {table}");
    }

    let trigger_count: i64 = database
        .with_connection(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'trg_%'",
                [],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(trigger_count, 4);

    // FTS5 was compiled into bundled SQLite; the virtual table proves it.
    assert!(table_exists(database, "messages_fts"));

    let (journal_mode, foreign_keys, recursive_triggers): (String, i64, i64) = database
        .with_connection(|conn| {
            Ok((
                conn.query_row("PRAGMA journal_mode", [], |row| row.get(0))?,
                conn.query_row("PRAGMA foreign_keys", [], |row| row.get(0))?,
                conn.query_row("PRAGMA recursive_triggers", [], |row| row.get(0))?,
            ))
        })
        .unwrap();

    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
    assert_eq!(foreign_keys, 1);
    assert_eq!(recursive_triggers, 1);

    // Re-running migrations is a no-op.
    let report = database.migrate().unwrap();
    assert!(report.applied.is_empty());
    assert_eq!(report.from_version, LATEST_SCHEMA_VERSION);
    assert_eq!(report.to_version, LATEST_SCHEMA_VERSION);
}

#[test]
fn enforces_foreign_keys_and_cascades() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let database = vault.db();

    database
        .with_connection(|conn| {
            conn.execute(
                "INSERT INTO conversations (
                    id, platform, source_type, external_id, title, created_at, updated_at
                 ) VALUES ('c1', 'chatgpt', 'web_extension', 'ext-1', 'Title', 1, 1)",
                [],
            )?;
            conn.execute(
                "INSERT INTO messages (
                    id, conversation_id, external_message_id, role, content_markdown, created_at
                 ) VALUES ('m1', 'c1', 'msg-1', 'user', 'hello', 1)",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    // Invalid conversation reference must be rejected.
    let invalid = database.with_connection(|conn| {
        conn.execute(
            "INSERT INTO messages (
                id, conversation_id, external_message_id, role, content_markdown, created_at
             ) VALUES ('m2', 'missing', 'msg-2', 'user', 'hello', 1)",
            [],
        )?;
        Ok(())
    });
    assert!(invalid.is_err());

    database
        .with_connection(|conn| {
            conn.execute("DELETE FROM conversations WHERE id = 'c1'", [])?;
            Ok(())
        })
        .unwrap();

    let (messages, fts_rows): (i64, i64) = database
        .with_connection(|conn| {
            Ok((
                conn.query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))?,
                conn.query_row("SELECT COUNT(*) FROM messages_fts", [], |row| row.get(0))?,
            ))
        })
        .unwrap();

    assert_eq!(messages, 0);
    assert_eq!(fts_rows, 0, "cascade deletes must clean up FTS rows");
}
