use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::State;

use crate::db::{ConversationDetail, SearchOptions};
use crate::error::{ChatistoryError, Result};
use crate::importers::{import_export, ImportReport};
use crate::ingest::{
    persist_payload_assets, prepare_local_assets, process_payload, IngestConversationPayload,
    IngestOutcome, Platform,
};
use crate::server::IngestServer;
use crate::vault::{
    export_vault, merge_vault, resolve_asset_path, ArchiveReport, MergeReport, Vault, VaultHandle,
    VaultSummary, VaultValidation,
};
use crate::watchers::{VaultChangedCallback, WatcherManager, WatcherRoots, WatcherStatusReport};

/// Desktop-wide state. A single vault is open at a time, mirroring the
/// single-writer SQLite design. The same handle is shared with the loopback
/// ingest bridge, the file watchers and bulk importers.
#[derive(Clone, Default)]
pub struct AppState {
    vault: VaultHandle,
    server: Arc<Mutex<Option<IngestServer>>>,
    server_error: Arc<Mutex<Option<String>>>,
    watchers: Arc<Mutex<Option<WatcherManager>>>,
    watchers_error: Arc<Mutex<Option<String>>>,
    on_vault_changed: Arc<Mutex<Option<VaultChangedCallback>>>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IngestServerStatus {
    pub running: bool,
    pub address: Option<String>,
    pub base_url: Option<String>,
    pub token: Option<String>,
    pub error: Option<String>,
}

impl AppState {
    fn with_vault<T>(&self, operation: impl FnOnce(&Vault) -> Result<T>) -> Result<T> {
        self.vault.with_vault(operation)
    }

    fn summary(&self) -> Result<Option<VaultSummary>> {
        self.vault.summary()
    }

    fn replace_vault(&self, vault: Vault) -> Result<Option<Vault>> {
        self.vault.replace(vault)
    }

    fn take_vault(&self) -> Result<Option<Vault>> {
        self.vault.take()
    }

    pub fn vault_handle(&self) -> VaultHandle {
        self.vault.clone()
    }

    pub fn install_server(&self, server: IngestServer) {
        if let Ok(mut guard) = self.server.lock() {
            if let Some(previous) = guard.replace(server) {
                previous.stop();
            }
        }
        if let Ok(mut error) = self.server_error.lock() {
            *error = None;
        }
    }

    pub fn record_server_error(&self, message: impl Into<String>) {
        if let Ok(mut error) = self.server_error.lock() {
            *error = Some(message.into());
        }
    }

    pub fn stop_server(&self) {
        if let Ok(mut guard) = self.server.lock() {
            if let Some(server) = guard.take() {
                server.stop();
            }
        }
    }

    pub fn set_vault_changed_notifier(&self, notifier: VaultChangedCallback) {
        if let Ok(mut guard) = self.on_vault_changed.lock() {
            *guard = Some(notifier);
        }
    }

    fn notifier(&self) -> Option<VaultChangedCallback> {
        self.on_vault_changed
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
    }

    /// Start the local file watchers once a vault is open.
    pub fn ensure_watchers(&self) {
        if let Ok(guard) = self.watchers.lock() {
            if guard.is_some() {
                return;
            }
        }
        self.restart_watchers();
    }

    /// Restart watchers so switching to a different vault always performs a
    /// fresh initial scan of local session stores into the new vault.
    pub fn restart_watchers(&self) {
        let manager = WatcherManager::start_with_notifier(
            self.vault_handle(),
            WatcherRoots::defaults(),
            self.notifier(),
        );
        match self.watchers.lock() {
            Ok(mut guard) => {
                if let Some(previous) = guard.replace(manager) {
                    previous.stop();
                }
                if let Ok(mut error) = self.watchers_error.lock() {
                    *error = None;
                }
            }
            Err(_) => {
                if let Ok(mut error) = self.watchers_error.lock() {
                    *error = Some("watcher state mutex was poisoned".to_string());
                }
            }
        }
    }

    /// Stop and join the watcher threads (called when the vault closes or the
    /// app exits).
    pub fn stop_watchers(&self) {
        if let Ok(mut guard) = self.watchers.lock() {
            if let Some(manager) = guard.take() {
                manager.stop();
            }
        }
    }

    /// Close and checkpoint the active vault if one is open.
    pub fn close_vault(&self) {
        if let Ok(Some(vault)) = self.take_vault() {
            let _ = vault.close();
        }
    }

    pub fn watcher_status(&self) -> WatcherStatusReport {
        match self.watchers.lock() {
            Ok(guard) => match guard.as_ref() {
                Some(manager) => WatcherStatusReport {
                    watchers: manager.status(),
                    error: None,
                },
                None => WatcherStatusReport {
                    watchers: Vec::new(),
                    error: self
                        .watchers_error
                        .lock()
                        .ok()
                        .and_then(|error| error.clone()),
                },
            },
            Err(_) => WatcherStatusReport {
                watchers: Vec::new(),
                error: Some("watcher state mutex was poisoned".to_string()),
            },
        }
    }

    pub fn ingest_server_status(&self) -> IngestServerStatus {
        let error = self
            .server_error
            .lock()
            .ok()
            .and_then(|guard| guard.clone());

        match self.server.lock() {
            Ok(guard) => match guard.as_ref() {
                Some(server) => IngestServerStatus {
                    running: true,
                    address: Some(server.local_addr().to_string()),
                    base_url: Some(server.base_url()),
                    token: Some(server.token().to_string()),
                    error: None,
                },
                None => IngestServerStatus {
                    running: false,
                    address: None,
                    base_url: None,
                    token: None,
                    error,
                },
            },
            Err(_) => IngestServerStatus {
                running: false,
                address: None,
                base_url: None,
                token: None,
                error: Some("ingest server state mutex was poisoned".to_string()),
            },
        }
    }
}

async fn run_blocking<T, F>(operation: F) -> std::result::Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(operation)
        .await
        .map_err(|error| format!("background task failed: {error}"))?
        .map_err(|error| error.to_string())
}

/// Expand a leading `~` so the UI can accept `~/Documents/Chatistory`.
fn expand_home(path: &str) -> PathBuf {
    let trimmed = path.trim();
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);

    if trimmed == "~" {
        if let Some(home) = home {
            return home;
        }
    }

    if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Some(home) = home {
            if rest.is_empty() {
                return home;
            }
            return home.join(rest);
        }
    }
    PathBuf::from(trimmed)
}

fn install_vault(state: &AppState, path: PathBuf, create: bool) -> Result<VaultSummary> {
    let vault = if create {
        Vault::create(&path)?
    } else {
        Vault::open(&path)?
    };

    let summary = vault.summary()?;
    if let Some(previous) = state.replace_vault(vault)? {
        // Best-effort checkpoint; Database::drop retries the checkpoint anyway.
        let _ = previous.close();
    }

    // Restart watchers when opening/switching vaults so the new vault always
    // receives an initial scan of the local session stores.
    state.restart_watchers();

    Ok(summary)
}

#[tauri::command]
pub async fn vault_status(
    state: State<'_, AppState>,
) -> std::result::Result<Option<VaultSummary>, String> {
    let state = state.inner().clone();
    run_blocking(move || state.summary()).await
}

#[tauri::command]
pub async fn vault_create(
    state: State<'_, AppState>,
    path: String,
) -> std::result::Result<VaultSummary, String> {
    let state = state.inner().clone();
    let path = expand_home(&path);
    run_blocking(move || install_vault(&state, path, true)).await
}

#[tauri::command]
pub async fn vault_open(
    state: State<'_, AppState>,
    path: String,
) -> std::result::Result<VaultSummary, String> {
    let state = state.inner().clone();
    let path = expand_home(&path);
    run_blocking(move || install_vault(&state, path, false)).await
}

#[tauri::command]
pub async fn vault_close(state: State<'_, AppState>) -> std::result::Result<(), String> {
    let state = state.inner().clone();
    run_blocking(move || {
        // Stop watching before closing so no event can race the close.
        state.stop_watchers();
        if let Some(vault) = state.take_vault()? {
            vault.close()?;
        }
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn vault_validate(path: String) -> std::result::Result<VaultValidation, String> {
    let path = expand_home(&path);
    run_blocking(move || Ok(Vault::validate(&path))).await
}

#[tauri::command]
pub async fn search_messages(
    state: State<'_, AppState>,
    query: String,
    limit: Option<usize>,
    offset: Option<usize>,
    platform: Option<String>,
    conversation_id: Option<String>,
) -> std::result::Result<Vec<crate::db::SearchHit>, String> {
    let state = state.inner().clone();
    let options = SearchOptions {
        limit: limit.unwrap_or(50),
        offset: offset.unwrap_or(0),
        platform: platform.filter(|value| !value.is_empty()),
        conversation_id: conversation_id.filter(|value| !value.is_empty()),
    };

    run_blocking(move || state.with_vault(|vault| vault.db().search_messages(&query, &options)))
        .await
}

#[tauri::command]
pub async fn list_conversations(
    state: State<'_, AppState>,
    limit: Option<usize>,
    offset: Option<usize>,
    platform: Option<String>,
) -> std::result::Result<Vec<crate::db::ConversationSummary>, String> {
    let state = state.inner().clone();
    let limit = limit.unwrap_or(50);
    let offset = offset.unwrap_or(0);
    let platform = platform.filter(|value| !value.is_empty());

    run_blocking(move || {
        state.with_vault(|vault| {
            vault
                .db()
                .list_conversations_for_platform(limit, offset, platform.as_deref())
        })
    })
    .await
}

#[tauri::command]
pub async fn get_conversation(
    state: State<'_, AppState>,
    conversation_id: String,
) -> std::result::Result<ConversationDetail, String> {
    let state = state.inner().clone();
    run_blocking(move || state.with_vault(|vault| vault.db().get_conversation(&conversation_id)))
        .await
}

/// Read raw bytes for a vault-relative asset. Only paths inside `assets/` that
/// pass traversal validation can be read.
#[tauri::command]
pub async fn read_asset(
    state: State<'_, AppState>,
    relative_path: String,
) -> std::result::Result<tauri::ipc::Response, String> {
    let state = state.inner().clone();
    let bytes = run_blocking(move || {
        state.with_vault(|vault| {
            let path = resolve_asset_path(vault.root(), &relative_path)?;
            let metadata =
                std::fs::metadata(&path).map_err(|error| ChatistoryError::io(&path, error))?;
            if !metadata.is_file() {
                return Err(ChatistoryError::NotFound(relative_path));
            }
            if metadata.len() > 512 * 1024 * 1024 {
                return Err(ChatistoryError::InvalidPayload(
                    "asset is too large to preview".to_string(),
                ));
            }
            std::fs::read(&path).map_err(|error| ChatistoryError::io(&path, error))
        })
    })
    .await?;

    Ok(tauri::ipc::Response::new(bytes))
}

#[tauri::command]
pub async fn export_aivault(
    state: State<'_, AppState>,
    destination: String,
) -> std::result::Result<ArchiveReport, String> {
    let state = state.inner().clone();
    let destination = expand_home(&destination);

    run_blocking(move || state.with_vault(|vault| export_vault(vault, &destination))).await
}

#[tauri::command]
pub async fn merge_aivault(
    state: State<'_, AppState>,
    source: String,
) -> std::result::Result<MergeReport, String> {
    let state = state.inner().clone();
    let source = expand_home(&source);

    run_blocking(move || state.with_vault(|vault| merge_vault(&source, vault))).await
}

#[tauri::command]
pub async fn ingest_conversation(
    state: State<'_, AppState>,
    payload: IngestConversationPayload,
) -> std::result::Result<IngestOutcome, String> {
    let state = state.inner().clone();
    run_blocking(move || {
        let (local_prepared, _remote) = prepare_local_assets(&payload);
        state.with_vault(|vault| {
            let outcome = process_payload(vault.db(), &payload)?;
            if !local_prepared.is_empty() {
                let _ = persist_payload_assets(vault, &payload, &local_prepared);
            }
            Ok(outcome)
        })
    })
    .await
}

#[tauri::command]
pub async fn ingest_server_status(
    state: State<'_, AppState>,
) -> std::result::Result<IngestServerStatus, String> {
    Ok(state.inner().ingest_server_status())
}

#[tauri::command]
pub async fn watcher_status(
    state: State<'_, AppState>,
) -> std::result::Result<WatcherStatusReport, String> {
    Ok(state.inner().watcher_status())
}

fn parse_import_platform(value: &str) -> Result<Platform> {
    match value.trim().to_ascii_lowercase().as_str() {
        "chatgpt" | "openai" => Ok(Platform::Chatgpt),
        "claude" | "anthropic" => Ok(Platform::Claude),
        "gemini" | "google" | "takeout" => Ok(Platform::Gemini),
        "aider" => Ok(Platform::Aider),
        "continue" | "continue_dev" | "continue-dev" => Ok(Platform::ContinueDev),
        "cline" => Ok(Platform::Cline),
        "roo" | "roo_code" | "roo-code" => Ok(Platform::RooCode),
        "kilo" | "kilo_code" | "kilo-code" => Ok(Platform::KiloCode),
        "lmstudio" | "lm_studio" | "lm-studio" => Ok(Platform::LmStudio),
        "openwebui" | "open_webui" | "open-webui" => Ok(Platform::OpenWebUi),
        "anythingllm" | "anything_llm" => Ok(Platform::Anythingllm),
        "cherry" | "cherry_studio" | "cherry-studio" => Ok(Platform::CherryStudio),
        "jan" | "jan_ai" => Ok(Platform::Jan),
        "chatbox" => Ok(Platform::Chatbox),
        "cursor" | "cursor_ide" => Ok(Platform::Cursor),
        "local" | "local_llm" | "generic" => Ok(Platform::LocalLlm),
        other => Err(ChatistoryError::InvalidPayload(format!(
            "unknown import platform {other:?}; expected chatgpt, claude, gemini, aider, \
             continue, cline, roo_code, kilo_code, lm_studio, open_webui, anythingllm, \
             cherry_studio, chatbox, cursor, jan or local_llm"
        ))),
    }
}

#[tauri::command]
pub async fn bulk_import(
    state: State<'_, AppState>,
    platform: String,
    path: String,
) -> std::result::Result<ImportReport, String> {
    let state = state.inner().clone();
    let platform = parse_import_platform(&platform).map_err(|error| error.to_string())?;
    let path = expand_home(&path);

    run_blocking(move || state.with_vault(|vault| import_export(platform, &path, vault))).await
}
