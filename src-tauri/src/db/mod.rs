mod conversations;
mod migrations;
mod reader;
mod search;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{
    params, Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior,
};
use serde::Serialize;

use crate::error::{ChatistoryError, Result};

pub use conversations::ConversationSummary;
pub use migrations::{MigrationReport, LATEST_SCHEMA_VERSION};
pub use reader::{AssetView, ConversationDetail, MessageView};
pub use search::{
    build_match_query, SearchHit, SearchOptions, SNIPPET_MARK_END, SNIPPET_MARK_START,
};

/// A single SQLite connection guarded by a mutex. Ingestion is single-writer by
/// design (one desktop app owns the vault), which keeps FTS triggers and tree
/// updates deterministic.
pub struct Database {
    conn: Mutex<Connection>,
    path: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseStats {
    pub conversations: i64,
    pub messages: i64,
    pub assets: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DbInspection {
    pub schema_version: i64,
    pub integrity_ok: bool,
    pub integrity_message: String,
    pub unsafe_asset_paths: Vec<String>,
}

impl Database {
    /// Open (or create) the SQLite database that lives inside a vault.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| ChatistoryError::io(parent, error))?;
        }

        let conn = Connection::open(&path)?;
        Self::configure(&conn)?;

        Ok(Self {
            conn: Mutex::new(conn),
            path: Some(path),
        })
    }

    /// In-memory database for unit tests and transient work.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::configure(&conn)?;

        Ok(Self {
            conn: Mutex::new(conn),
            path: None,
        })
    }

    fn configure(conn: &Connection) -> Result<()> {
        conn.busy_timeout(Duration::from_secs(10))?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // Foreign-key cascades only fire DELETE triggers when recursive triggers
        // are enabled; FTS cleanup depends on it.
        conn.pragma_update(None, "recursive_triggers", "ON")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;

        // WAL is required by AGENTS.md. In-memory databases report "memory".
        let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;

        Ok(())
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| ChatistoryError::Other("database mutex was poisoned".to_string()))
    }

    /// Run a read-only closure with the shared connection.
    pub fn with_connection<T>(
        &self,
        operation: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        let guard = self.lock()?;
        operation(&guard)
    }

    /// Run a closure inside an immediate transaction, committing on success.
    pub fn with_transaction<T>(
        &self,
        operation: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let mut guard = self.lock()?;
        let transaction = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;

        match operation(&transaction) {
            Ok(value) => {
                transaction.commit()?;
                Ok(value)
            }
            Err(error) => {
                let _ = transaction.rollback();
                Err(error)
            }
        }
    }

    /// Apply every pending migration from `docs/schema.sql`.
    pub fn migrate(&self) -> Result<MigrationReport> {
        migrations::run(self)
    }

    pub fn schema_version(&self) -> Result<i64> {
        let guard = self.lock()?;
        migrations::current_version(&guard)
    }

    pub fn stats(&self) -> Result<DatabaseStats> {
        self.with_connection(|conn| {
            let stats = conn.query_row(
                "SELECT
                    (SELECT COUNT(*) FROM conversations),
                    (SELECT COUNT(*) FROM messages),
                    (SELECT COUNT(*) FROM assets)",
                [],
                |row| {
                    Ok(DatabaseStats {
                        conversations: row.get(0)?,
                        messages: row.get(1)?,
                        assets: row.get(2)?,
                    })
                },
            )?;
            Ok(stats)
        })
    }

    pub fn list_conversations(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<ConversationSummary>> {
        conversations::list(self, limit, offset, None)
    }

    pub fn list_conversations_for_platform(
        &self,
        limit: usize,
        offset: usize,
        platform: Option<&str>,
    ) -> Result<Vec<ConversationSummary>> {
        conversations::list(self, limit, offset, platform)
    }

    pub fn get_conversation(&self, conversation_id: &str) -> Result<ConversationDetail> {
        reader::get(self, conversation_id)
    }

    pub fn search_messages(&self, query: &str, options: &SearchOptions) -> Result<Vec<SearchHit>> {
        search::search(self, query, options)
    }

    /// Flush the WAL into the main database file. Called before closing or
    /// exporting a vault so the folder can be copied atomically.
    pub fn checkpoint(&self) -> Result<()> {
        if self.path.is_none() {
            return Ok(());
        }

        let guard = self.lock()?;
        for attempt in 0..=3 {
            let (busy, _log, _checkpointed): (i64, i64, i64) =
                guard.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?;
            if busy == 0 {
                return Ok(());
            }
            if attempt < 3 {
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        Err(ChatistoryError::Other(
            "database WAL checkpoint is busy; close other readers and retry".to_string(),
        ))
    }

    /// Inspect a vault database without modifying it (used by validation).
    pub fn inspect(path: impl AsRef<Path>) -> Result<DbInspection> {
        let path = path.as_ref();
        let direct = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()
        .filter(|conn| {
            let _ = conn.busy_timeout(Duration::from_secs(5));
            conn.query_row("SELECT count(*) FROM sqlite_master", [], |row| {
                row.get::<_, i64>(0)
            })
            .is_ok()
        });

        let _copy_guard;
        let conn_ref: &Connection = match direct {
            Some(ref conn) => {
                _copy_guard = None;
                conn
            }
            None => {
                let copy = crate::watchers::common::ReadOnlyDb::open_copy(path)?;
                _copy_guard = Some(copy);
                &_copy_guard.as_ref().unwrap().conn
            }
        };

        let integrity_message: String = conn_ref
            .query_row("PRAGMA quick_check", [], |row| row.get(0))
            .unwrap_or_else(|error| format!("quick_check failed: {error}"));
        let integrity_ok = integrity_message.eq_ignore_ascii_case("ok");

        let has_migrations: bool = conn_ref.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM sqlite_master
                WHERE type = 'table' AND name = 'schema_migrations'
            )",
            [],
            |row| row.get(0),
        )?;

        let schema_version = if has_migrations {
            conn_ref.query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
                [],
                |row| row.get(0),
            )?
        } else {
            0
        };

        let has_assets: bool = conn_ref.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM sqlite_master
                WHERE type = 'table' AND name = 'assets'
            )",
            [],
            |row| row.get(0),
        )?;

        let mut unsafe_asset_paths = Vec::new();
        if has_assets {
            let mut statement = conn_ref.prepare("SELECT relative_path FROM assets")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            for row in rows {
                let path = row?;
                if crate::vault::is_safe_relative_path(&path).is_err()
                    || !path.starts_with("assets/")
                {
                    unsafe_asset_paths.push(path);
                }
            }
        }

        Ok(DbInspection {
            schema_version,
            integrity_ok,
            integrity_message,
            unsafe_asset_paths,
        })
    }

    /// Verify every asset row uses a portable relative path.
    pub fn unsafe_asset_paths(&self) -> Result<Vec<String>> {
        self.with_connection(|conn| {
            let mut statement = conn.prepare("SELECT relative_path FROM assets")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;

            let mut unsafe_paths = Vec::new();
            for row in rows {
                let path = row?;
                if crate::vault::is_safe_relative_path(&path).is_err()
                    || !path.starts_with("assets/")
                {
                    unsafe_paths.push(path);
                }
            }

            Ok(unsafe_paths)
        })
    }

    /// Fetch a conversation id by `(platform, external_id)`.
    pub fn find_conversation_id(
        &self,
        platform: &str,
        external_id: &str,
    ) -> Result<Option<String>> {
        self.with_connection(|conn| {
            let id = conn
                .query_row(
                    "SELECT id FROM conversations WHERE platform = ?1 AND external_id = ?2",
                    params![platform, external_id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(id)
        })
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        if self.path.is_none() {
            return;
        }

        if let Ok(conn) = self.conn.get_mut() {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        }
    }
}
