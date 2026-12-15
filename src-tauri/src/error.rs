use std::path::PathBuf;

use thiserror::Error;

pub type Result<T> = std::result::Result<T, ChatistoryError>;

/// Unified error type for the vault, database and ingestion layers.
#[derive(Debug, Error)]
pub enum ChatistoryError {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("invalid vault at {path}: {reason}")]
    InvalidVault { path: PathBuf, reason: String },

    #[error("a vault already exists at {0}")]
    VaultExists(PathBuf),

    #[error("no vault is currently open")]
    NoVaultOpen,

    #[error("{0} was not found")]
    NotFound(String),

    #[error("invalid ingest payload: {0}")]
    InvalidPayload(String),

    #[error("unsupported schema version {found}; this build supports up to {supported}")]
    UnsupportedSchema { found: i64, supported: i64 },

    #[error("unsafe vault-relative path: {0}")]
    UnsafePath(String),

    #[error("{0}")]
    Other(String),
}

impl ChatistoryError {
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }

    pub fn invalid_vault(path: impl Into<PathBuf>, reason: impl Into<String>) -> Self {
        Self::InvalidVault {
            path: path.into(),
            reason: reason.into(),
        }
    }
}
