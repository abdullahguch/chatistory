use rusqlite::{params, Connection};
use serde::Serialize;

use crate::error::{ChatistoryError, Result};
use crate::util::now_millis;

/// Canonical schema. `docs/schema.sql` is the single source of truth and is
/// embedded at compile time so a packaged desktop app always migrates with the
/// exact schema it shipped with.
const BASE_SCHEMA: &str = include_str!("../../../docs/schema.sql");

pub const LATEST_SCHEMA_VERSION: i64 = 1;

struct Migration {
    version: i64,
    sql: &'static str,
}

const MIGRATIONS: &[Migration] = &[Migration {
    version: 1,
    sql: BASE_SCHEMA,
}];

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
        assert_eq!(first.applied, vec![LATEST_SCHEMA_VERSION]);

        let second = database.migrate().expect("second migration");
        assert!(second.applied.is_empty());
        assert_eq!(second.from_version, LATEST_SCHEMA_VERSION);
        assert_eq!(second.to_version, LATEST_SCHEMA_VERSION);
        assert_eq!(database.schema_version().unwrap(), LATEST_SCHEMA_VERSION);
    }
}
