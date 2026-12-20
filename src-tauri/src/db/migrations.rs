use rusqlite::{params, Connection};
use serde::Serialize;

use crate::error::{ChatistoryError, Result};
use crate::util::now_millis;

/// Canonical schema. `docs/schema.sql` is the single source of truth and is
/// embedded at compile time so a packaged desktop app always migrates with the
/// exact schema it shipped with.
const BASE_SCHEMA: &str = include_str!("../../../docs/schema.sql");

pub const LATEST_SCHEMA_VERSION: i64 = 2;

const MIGRATION_V2_SQL: &str = "
DROP TRIGGER IF EXISTS trg_messages_ai;
DROP TRIGGER IF EXISTS trg_messages_au;
DROP TRIGGER IF EXISTS trg_messages_ad;
DROP TRIGGER IF EXISTS trg_conversations_au_title;

DELETE FROM messages_fts;
INSERT INTO messages_fts(rowid, message_id, conversation_id, title, content_markdown)
SELECT m.rowid, m.id, m.conversation_id, COALESCE(c.title, ''), m.content_markdown
FROM messages m
JOIN conversations c ON c.id = m.conversation_id;

CREATE TRIGGER trg_messages_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts(rowid, message_id, conversation_id, title, content_markdown)
    SELECT NEW.rowid, NEW.id, NEW.conversation_id, COALESCE(c.title, ''), NEW.content_markdown
    FROM conversations c WHERE c.id = NEW.conversation_id;
END;

CREATE TRIGGER trg_messages_au AFTER UPDATE OF content_markdown ON messages BEGIN
    UPDATE messages_fts
    SET content_markdown = NEW.content_markdown
    WHERE rowid = NEW.rowid;
END;

CREATE TRIGGER trg_messages_ad AFTER DELETE ON messages BEGIN
    DELETE FROM messages_fts WHERE rowid = OLD.rowid;
END;

CREATE TRIGGER trg_conversations_au_title AFTER UPDATE OF title ON conversations BEGIN
    UPDATE messages_fts
    SET title = NEW.title
    WHERE rowid IN (SELECT rowid FROM messages WHERE conversation_id = NEW.id);
END;

CREATE INDEX IF NOT EXISTS idx_assets_conv_sha256 ON assets(conversation_id, sha256);
CREATE INDEX IF NOT EXISTS idx_assets_message ON assets(message_id);
";

struct Migration {
    version: i64,
    sql: &'static str,
}

const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        sql: BASE_SCHEMA,
    },
    Migration {
        version: 2,
        sql: MIGRATION_V2_SQL,
    },
];

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MigrationReport {
    pub from_version: i64,
    pub to_version: i64,
    pub applied: Vec<i64>,
}

/// Remove `PRAGMA` statements from an embedded schema. Journaling and foreign
/// keys are configured on every connection in `Database::configure`, and some
/// pragmas (notably `journal_mode`) cannot change inside a transaction.
fn strip_pragmas(sql: &str) -> String {
    sql.lines()
        .filter(|line| {
            let trimmed = line.trim_start();
            !trimmed
                .get(..6)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("PRAGMA"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn current_version(conn: &Connection) -> Result<i64> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM sqlite_master
            WHERE type = 'table' AND name = 'schema_migrations'
        )",
        [],
        |row| row.get(0),
    )?;

    if !exists {
        return Ok(0);
    }

    let version: i64 = conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
        [],
        |row| row.get(0),
    )?;

    Ok(version)
}

pub(super) fn run(database: &super::Database) -> Result<MigrationReport> {
    database.with_transaction(|transaction| {
        transaction.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at INTEGER NOT NULL
            );",
        )?;

        let from_version = current_version(transaction)?;

        if from_version > LATEST_SCHEMA_VERSION {
            return Err(ChatistoryError::UnsupportedSchema {
                found: from_version,
                supported: LATEST_SCHEMA_VERSION,
            });
        }

        let mut applied = Vec::new();
        let mut version = from_version;

        for migration in MIGRATIONS.iter().filter(|item| item.version > from_version) {
            transaction.execute_batch(&strip_pragmas(migration.sql))?;
            transaction.execute(
                "INSERT INTO schema_migrations(version, applied_at) VALUES (?1, ?2)",
                params![migration.version, now_millis()],
            )?;
            version = migration.version;
            applied.push(migration.version);
        }

        Ok(MigrationReport {
            from_version,
            to_version: version,
            applied,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;

    #[test]
    fn strips_pragma_lines_only() {
        let sql =
            "PRAGMA journal_mode = WAL;\n  pragma foreign_keys = ON;\nCREATE TABLE t (id TEXT);";
        let stripped = strip_pragmas(sql);
        assert!(!stripped.to_ascii_lowercase().contains("pragma"));
        assert!(stripped.contains("CREATE TABLE t"));
    }

    #[test]
    fn migrating_is_idempotent() {
        let database = Database::open_in_memory().expect("in-memory database");

        let first = database.migrate().expect("first migration");
        assert_eq!(first.from_version, 0);
        assert_eq!(first.to_version, LATEST_SCHEMA_VERSION);
        assert_eq!(first.applied, vec![1, 2]);

        let second = database.migrate().expect("second migration");
        assert!(second.applied.is_empty());
        assert_eq!(second.from_version, LATEST_SCHEMA_VERSION);
        assert_eq!(second.to_version, LATEST_SCHEMA_VERSION);
        assert_eq!(database.schema_version().unwrap(), LATEST_SCHEMA_VERSION);
    }

    #[test]
    fn upgrades_v1_database_preserving_rows_and_fts() {
        let database = Database::open_in_memory().expect("in-memory database");
        database
            .with_transaction(|tx| {
                tx.execute_batch(&strip_pragmas(BASE_SCHEMA))?;
                tx.execute(
                    "INSERT INTO schema_migrations(version, applied_at) VALUES (1, 100)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO conversations(id, platform, source_type, external_id, title, created_at, updated_at)
                     VALUES ('c1', 'chatgpt', 'web_extension', 'ext-1', 'Legacy Title', 100, 100)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO messages(id, conversation_id, external_message_id, role, content_markdown, created_at)
                     VALUES ('m1', 'c1', 'msg-1', 'user', 'legacy searchable phrase', 100)",
                    [],
                )?;
                Ok(())
            })
            .expect("seed v1");

        let report = database.migrate().expect("upgrade to v2");
        assert_eq!(report.from_version, 1);
        assert_eq!(report.to_version, 2);
        assert_eq!(report.applied, vec![2]);

        let hits = database
            .search_messages("searchable", &crate::db::SearchOptions::default())
            .expect("search after v2");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].message_id, "m1");
        assert_eq!(hits[0].conversation_title, "Legacy Title");

        // Update title and verify rowid-keyed trigger updates FTS.
        database
            .with_connection(|conn| {
                conn.execute(
                    "UPDATE conversations SET title = 'Renamed Title' WHERE id = 'c1'",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        let renamed_hits = database
            .search_messages("renamed", &crate::db::SearchOptions::default())
            .expect("search renamed");
        assert_eq!(renamed_hits.len(), 1);
    }
}
