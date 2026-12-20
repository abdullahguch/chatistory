//! Local HTTP ingest bridge.
//!
//! The bridge listens strictly on loopback, requires a locally generated bearer
//! token and normalizes every payload through the canonical ingestion pipeline.
//! It is the only network listener in Chatistory; no data leaves the machine.

mod auth;
mod cors;
mod download;
mod error;
mod handlers;
pub mod token;

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener as StdTcpListener};
use std::sync::Arc;
use std::time::Instant;

use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{get, post};
use axum::Router;
use tokio::sync::{oneshot, Semaphore};

use crate::error::{ChatistoryError, Result};
use crate::vault::VaultHandle;

pub use download::AssetDownloader;
pub use error::{ApiError, ErrorBody};
pub use token::{generate_token, is_valid_token, load_or_create_token};

/// Callback invoked after the ingest server mutates the vault.
pub type VaultChangedCallback = Arc<dyn Fn() + Send + Sync>;

/// Preferred loopback port for the browser-extension bridge.
pub const DEFAULT_INGEST_PORT: u16 = 47821;
pub const DEFAULT_MAX_JSON_BYTES: usize = 32 * 1024 * 1024;
pub const DEFAULT_MAX_ASSET_BYTES: usize = 128 * 1024 * 1024;
const MAX_CONCURRENT_INGESTS: usize = 8;

#[derive(Debug, Clone, Copy)]
pub struct ServerConfig {
    pub bind: SocketAddr,
    pub max_json_bytes: usize,
    pub max_asset_bytes: usize,
    pub allow_loopback_downloads: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), DEFAULT_INGEST_PORT),
            max_json_bytes: DEFAULT_MAX_JSON_BYTES,
            max_asset_bytes: DEFAULT_MAX_ASSET_BYTES,
            allow_loopback_downloads: false,
        }
    }
}

impl ServerConfig {
    pub fn loopback(port: u16) -> Self {
        Self {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            ..Self::default()
        }
    }

    pub fn for_testing() -> Self {
        Self {
            allow_loopback_downloads: true,
            ..Self::loopback(0)
        }
    }

    /// Refuse anything that is not a loopback address.
    pub fn validate(&self) -> Result<()> {
        if !self.bind.ip().is_loopback() {
            return Err(ChatistoryError::Other(format!(
                "refusing to bind the ingest bridge to non-loopback address {}",
                self.bind
            )));
        }
        if self.max_json_bytes == 0 || self.max_asset_bytes == 0 {
            return Err(ChatistoryError::Other(
                "ingest body limits must be greater than zero".to_string(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct ServerState {
    pub(crate) vault: VaultHandle,
    pub(crate) token: Arc<str>,
    pub(crate) started_at: Instant,
    pub(crate) downloader: Arc<AssetDownloader>,
    pub(crate) max_asset_bytes: usize,
    pub(crate) ingest_permits: Arc<Semaphore>,
    pub(crate) on_vault_changed: Option<VaultChangedCallback>,
}

impl ServerState {
    pub(crate) fn notify_vault_changed(&self) {
        if let Some(callback) = &self.on_vault_changed {
            callback();
        }
    }
}

/// A running loopback ingest server.
pub struct IngestServer {
    addr: SocketAddr,
    token: String,
    shutdown: Option<oneshot::Sender<()>>,
}

impl std::fmt::Debug for IngestServer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("IngestServer")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

impl IngestServer {
    /// Bind synchronously so startup errors surface to the desktop app, then
    /// serve on the shared Tauri async runtime.
    pub fn start(config: ServerConfig, vault: VaultHandle, token: String) -> Result<Self> {
        Self::start_with_notifier(config, vault, token, None)
    }

    /// Start the bridge with a callback triggered after each ingest/asset write.
    pub fn start_with_notifier(
        config: ServerConfig,
        vault: VaultHandle,
        token: String,
        on_vault_changed: Option<VaultChangedCallback>,
    ) -> Result<Self> {
        config.validate()?;
        if !is_valid_token(&token) {
            return Err(ChatistoryError::Other(
                "ingest bearer token must be 64 hexadecimal characters".to_string(),
            ));
        }

        let listener = StdTcpListener::bind(config.bind)
            .map_err(|error| ChatistoryError::io(config.bind.to_string(), error))?;
        listener
            .set_nonblocking(true)
            .map_err(|error| ChatistoryError::io(config.bind.to_string(), error))?;
        let addr = listener
            .local_addr()
            .map_err(|error| ChatistoryError::io(config.bind.to_string(), error))?;

        let downloader = Arc::new(if config.allow_loopback_downloads {
            AssetDownloader::new_for_testing(config.max_asset_bytes)?
        } else {
            AssetDownloader::new(config.max_asset_bytes)?
        });
        let state = ServerState {
            vault,
            token: Arc::from(token.as_str()),
            started_at: Instant::now(),
            downloader,
            max_asset_bytes: config.max_asset_bytes,
            ingest_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_INGESTS)),
            on_vault_changed,
        };
        let router = build_router(state, config);

        let (shutdown_tx, shutdown_rx) = oneshot::channel();

        tauri::async_runtime::spawn(async move {
            let listener = match tokio::net::TcpListener::from_std(listener) {
                Ok(listener) => listener,
                Err(error) => {
                    eprintln!("chatistory ingest bridge: could not adopt listener: {error}");
                    return;
                }
            };

            let server = axum::serve(listener, router).with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            });

            if let Err(error) = server.await {
                eprintln!("chatistory ingest bridge stopped: {error}");
            }
        });

        Ok(Self {
            addr,
            token,
            shutdown: Some(shutdown_tx),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if let Some(sender) = self.shutdown.take() {
            let _ = sender.send(());
        }
    }
}

impl Drop for IngestServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn build_router(state: ServerState, config: ServerConfig) -> Router {
    Router::new()
        .route("/v1/health", get(handlers::health))
        .route(
            "/v1/ingest",
            post(handlers::ingest).layer(DefaultBodyLimit::max(config.max_json_bytes)),
        )
        .route(
            "/v1/ingest/asset",
            post(handlers::upload_asset).layer(DefaultBodyLimit::max(config.max_asset_bytes)),
        )
        .fallback(handlers::not_found)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_bearer,
        ))
        .layer(middleware::from_fn(cors::allow_local_origins))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_to_bind_non_loopback_addresses() {
        let config = ServerConfig {
            bind: "0.0.0.0:47821".parse().unwrap(),
            ..ServerConfig::default()
        };
        assert!(config.validate().is_err());

        let config = ServerConfig {
            bind: "[::]:47821".parse().unwrap(),
            ..ServerConfig::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn default_config_is_loopback_only() {
        let config = ServerConfig::default();
        assert!(config.bind.ip().is_loopback());
        assert_eq!(config.bind.port(), DEFAULT_INGEST_PORT);
        assert!(config.validate().is_ok());
    }
}
