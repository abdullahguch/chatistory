//! Native file-system watchers for local AI coding tools.
//!
//! Each adapter is isolated: OpenCode session stores, Claude Code JSONL logs,
//! Codex CLI rollout logs, Continue.dev sessions and VS Code agent tasks are
//! watched with the `notify` crate, debounced, and normalized into
//! [`crate::ingest::IngestConversationPayload`] values. A parse error in one
//! session is recorded in the watcher status and never stops the watcher.
//!
//! Adapters may resolve several roots (for example one `globalStorage` directory
//! per installed editor). Watchers are started when a vault is opened and stopped
//! when it is closed, so events are never ingested into the wrong vault.

pub mod antigravity;
pub mod anythingllm;
pub mod chatgpt_desktop;
pub mod claude_code;
pub mod claude_desktop;
pub mod codex;
pub mod common;
pub mod continue_dev;
pub mod cursor;
pub mod gemini_desktop;
pub mod jan;
pub mod lm_studio;
pub mod open_webui;
pub mod opencode;
mod paths;
pub mod vscode_agents;

pub use paths::WatcherRoots;

/// Callback invoked whenever a watcher ingests new or updated messages.
pub type VaultChangedCallback = Arc<dyn Fn() + Send + Sync>;

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use notify::event::EventKind;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;

use crate::error::Result;
use crate::util::now_millis;
use crate::vault::{Vault, VaultHandle};

const DEBOUNCE: Duration = Duration::from_millis(350);
const MAX_DEBOUNCE: Duration = Duration::from_secs(2);
const TICK: Duration = Duration::from_millis(120);
const ROOT_RETRY: Duration = Duration::from_millis(1500);
const MAX_BATCH: usize = 64;
const MAX_STATUS_ERROR_CHARS: usize = 400;

/// Summary of one adapter scan or single-file ingest pass.
#[derive(Debug, Default, Clone)]
pub struct AdapterScan {
    pub conversations: u64,
    pub messages: u64,
    pub errors: Vec<String>,
}

impl AdapterScan {
    pub fn record_error(&mut self, message: impl Into<String>) {
        if self.errors.len() < 10 {
            self.errors.push(message.into());
        }
    }
}

/// Live status for one adapter, returned to the UI.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WatcherStatus {
    pub adapter: String,
    pub root: Option<String>,
    pub running: bool,
    pub files_processed: u64,
    pub conversations_ingested: u64,
    pub messages_ingested: u64,
    pub last_event_at: Option<i64>,
    pub last_error: Option<String>,
}

/// Serialized view of every watcher plus a manager-level error.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WatcherStatusReport {
    pub watchers: Vec<WatcherStatus>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdapterKind {
    OpenCode,
    ClaudeCode,
    Codex,
    ContinueDev,
    VscodeAgents,
    LmStudio,
    Jan,
    OpenWebUi,
    Anythingllm,
    Cursor,
    ClaudeDesktop,
    ChatgptDesktop,
    GeminiDesktop,
    Antigravity,
}

impl AdapterKind {
    const ALL: [AdapterKind; 14] = [
        AdapterKind::OpenCode,
        AdapterKind::ClaudeCode,
        AdapterKind::Codex,
        AdapterKind::ContinueDev,
        AdapterKind::VscodeAgents,
        AdapterKind::LmStudio,
        AdapterKind::Jan,
        AdapterKind::OpenWebUi,
        AdapterKind::Anythingllm,
        AdapterKind::Cursor,
        AdapterKind::ClaudeDesktop,
        AdapterKind::ChatgptDesktop,
        AdapterKind::GeminiDesktop,
        AdapterKind::Antigravity,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::OpenCode => "opencode",
            Self::ClaudeCode => "claude_code",
            Self::Codex => "codex",
            Self::ContinueDev => "continue_dev",
            Self::VscodeAgents => "vscode_agents",
            Self::LmStudio => "lm_studio",
            Self::Jan => "jan",
            Self::OpenWebUi => "open_webui",
            Self::Anythingllm => "anythingllm",
            Self::Cursor => "cursor",
            Self::ClaudeDesktop => "claude_desktop",
            Self::ChatgptDesktop => "chatgpt_desktop",
            Self::GeminiDesktop => "gemini_desktop",
            Self::Antigravity => "antigravity",
        }
    }

    fn roots(self, roots: &WatcherRoots) -> Vec<PathBuf> {
        match self {
            Self::OpenCode => roots.opencode.iter().cloned().collect(),
            Self::ClaudeCode => roots.claude_code.iter().cloned().collect(),
            Self::Codex => roots.codex.iter().cloned().collect(),
            Self::ContinueDev => roots.continue_dev.iter().cloned().collect(),
            Self::VscodeAgents => roots.vscode_agents.clone(),
            Self::LmStudio => roots.lm_studio.iter().cloned().collect(),
            Self::Jan => roots.jan.iter().cloned().collect(),
            Self::OpenWebUi => roots.open_webui.iter().cloned().collect(),
            Self::Anythingllm => roots.anythingllm.iter().cloned().collect(),
            Self::Cursor => roots.cursor.iter().cloned().collect(),
            Self::ClaudeDesktop => roots.claude_desktop.iter().cloned().collect(),
            Self::ChatgptDesktop => roots.chatgpt_desktop.iter().cloned().collect(),
            Self::GeminiDesktop => roots.gemini_desktop.iter().cloned().collect(),
            Self::Antigravity => roots.antigravity.iter().cloned().collect(),
        }
    }

    fn is_relevant(self, root: &Path, path: &Path) -> bool {
        match self {
            Self::OpenCode => opencode::is_relevant(root, path),
            Self::ClaudeCode => claude_code::is_relevant(root, path),
            Self::Codex => codex::is_relevant(root, path),
            Self::ContinueDev => continue_dev::is_relevant(root, path),
            Self::VscodeAgents => vscode_agents::is_relevant(root, path),
            Self::LmStudio => lm_studio::is_relevant(root, path),
            Self::Jan => jan::is_relevant(root, path),
            Self::OpenWebUi => open_webui::is_relevant(root, path),
            Self::Anythingllm => anythingllm::is_relevant(root, path),
            Self::Cursor => cursor::is_relevant(root, path),
            Self::ClaudeDesktop => claude_desktop::is_relevant(root, path),
            Self::ChatgptDesktop => chatgpt_desktop::is_relevant(root, path),
            Self::GeminiDesktop => gemini_desktop::is_relevant(root, path),
            Self::Antigravity => antigravity::is_relevant(root, path),
        }
    }

    fn scan_root(self, vault: &Vault, root: &Path) -> AdapterScan {
        match self {
            Self::OpenCode => opencode::scan_root(vault, root),
            Self::ClaudeCode => claude_code::scan_root(vault, root),
            Self::Codex => codex::scan_root(vault, root),
            Self::ContinueDev => continue_dev::scan_root(vault, root),
            Self::VscodeAgents => vscode_agents::scan_root(vault, root),
            Self::LmStudio => lm_studio::scan_root(vault, root),
            Self::Jan => jan::scan_root(vault, root),
            Self::OpenWebUi => open_webui::scan_root(vault, root),
            Self::Anythingllm => anythingllm::scan_root(vault, root),
            Self::Cursor => cursor::scan_root(vault, root),
            Self::ClaudeDesktop => claude_desktop::scan_root(vault, root),
            Self::ChatgptDesktop => chatgpt_desktop::scan_root(vault, root),
            Self::GeminiDesktop => gemini_desktop::scan_root(vault, root),
            Self::Antigravity => antigravity::scan_root(vault, root),
        }
    }

    fn ingest_path(self, vault: &Vault, root: &Path, path: &Path) -> Result<(u64, u64)> {
        match self {
            Self::OpenCode => opencode::ingest_file(vault, root, path),
            Self::ClaudeCode => claude_code::ingest_file(vault, root, path),
            Self::Codex => codex::ingest_file(vault, root, path),
            Self::ContinueDev => continue_dev::ingest_file(vault, path),
            Self::VscodeAgents => vscode_agents::ingest_file(vault, root, path),
            Self::LmStudio => lm_studio::ingest_file(vault, path),
            Self::Jan => jan::ingest_file(vault, path),
            Self::OpenWebUi => open_webui::ingest_file(vault, path),
            Self::Anythingllm => anythingllm::ingest_file(vault, path),
            Self::Cursor => cursor::ingest_file(vault, path),
            Self::ClaudeDesktop => claude_desktop::ingest_file(vault, root, path),
            Self::ChatgptDesktop => chatgpt_desktop::ingest_file(vault, root, path),
            Self::GeminiDesktop => gemini_desktop::ingest_file(vault, root, path),
            Self::Antigravity => antigravity::ingest_file(vault, root, path),
        }
    }
}

struct Worker {
    status: Arc<Mutex<WatcherStatus>>,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

/// Owns the running watcher threads and their notify backends.
pub struct WatcherManager {
    workers: Vec<Worker>,
}

impl WatcherManager {
    /// Start one worker per adapter. Missing directories are not fatal: the
    /// worker reports `running: false` and attaches once the directory appears.
    pub fn start(vault: VaultHandle, roots: WatcherRoots) -> Self {
        Self::start_with_notifier(vault, roots, None)
    }

    /// Start watchers with an optional callback invoked after ingestion changes.
    pub fn start_with_notifier(
        vault: VaultHandle,
        roots: WatcherRoots,
        on_vault_changed: Option<VaultChangedCallback>,
    ) -> Self {
        let workers = AdapterKind::ALL
            .into_iter()
            .map(|kind| {
                spawn_worker(
                    kind,
                    kind.roots(&roots),
                    vault.clone(),
                    on_vault_changed.clone(),
                )
            })
            .collect();

        Self { workers }
    }

    /// Snapshot of every adapter's status.
    pub fn status(&self) -> Vec<WatcherStatus> {
        self.workers
            .iter()
            .map(|worker| {
                worker
                    .status
                    .lock()
                    .map(|status| status.clone())
                    .unwrap_or_else(|_| poisoned_status(&worker.status))
            })
            .collect()
    }

    /// Stop all workers and wait for their threads to exit.
    pub fn stop(mut self) {
        self.stop_workers();
    }

    fn stop_workers(&mut self) {
        for worker in &self.workers {
            worker.shutdown.store(true, Ordering::Relaxed);
        }
        for worker in &mut self.workers {
            if let Some(handle) = worker.handle.take() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for WatcherManager {
    fn drop(&mut self) {
        self.stop_workers();
    }
}

fn poisoned_status(status: &Arc<Mutex<WatcherStatus>>) -> WatcherStatus {
    WatcherStatus {
        adapter: status
            .lock()
            .map(|status| status.adapter.clone())
            .unwrap_or_else(|_| "unknown".to_string()),
        root: None,
        running: false,
        files_processed: 0,
        conversations_ingested: 0,
        messages_ingested: 0,
        last_event_at: None,
        last_error: Some("watcher status mutex was poisoned".to_string()),
    }
}

fn spawn_worker(
    kind: AdapterKind,
    roots: Vec<PathBuf>,
    vault: VaultHandle,
    on_vault_changed: Option<VaultChangedCallback>,
) -> Worker {
    // Resolve symlinks and macOS `/var` -> `/private/var` prefixes up front so
    // event paths delivered by notify compare equal to the watched roots.
    let roots: Vec<PathBuf> = roots
        .into_iter()
        .map(|path| std::fs::canonicalize(&path).unwrap_or(path))
        .collect();

    let root_label = if roots.is_empty() {
        None
    } else {
        Some(
            roots
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(" · "),
        )
    };
    let initial_error = match roots.first() {
        None => Some("session directory could not be resolved".to_string()),
        Some(first) if !roots.iter().any(|path| path.is_dir()) => {
            Some(format!("waiting for session directory {}", first.display()))
        }
        Some(_) => None,
    };
    let status = Arc::new(Mutex::new(WatcherStatus {
        adapter: kind.name().to_string(),
        root: root_label,
        running: false,
        files_processed: 0,
        conversations_ingested: 0,
        messages_ingested: 0,
        last_event_at: None,
        last_error: initial_error,
    }));
    let shutdown = Arc::new(AtomicBool::new(false));

    if roots.is_empty() {
        return Worker {
            status,
            shutdown,
            handle: None,
        };
    }

    let thread_status = Arc::clone(&status);
    let thread_shutdown = Arc::clone(&shutdown);
    let handle = thread::Builder::new()
        .name(format!("chatistory-watch-{}", kind.name()))
        .spawn(move || {
            run_worker(
                kind,
                roots,
                vault,
                thread_status,
                thread_shutdown,
                on_vault_changed,
            );
        })
        .ok();

    Worker {
        status,
        shutdown,
        handle,
    }
}

fn run_worker(
    kind: AdapterKind,
    mut roots: Vec<PathBuf>,
    vault: VaultHandle,
    status: Arc<Mutex<WatcherStatus>>,
    shutdown: Arc<AtomicBool>,
    on_vault_changed: Option<VaultChangedCallback>,
) {
    let (sender, receiver) = mpsc::channel::<PathBuf>();
    let mut watchers: Vec<(PathBuf, RecommendedWatcher)> = Vec::new();
    let mut scanned: HashSet<PathBuf> = HashSet::new();
    let mut pending: HashSet<PathBuf> = HashSet::new();
    let mut last_event: Option<Instant> = None;
    let mut first_pending_at: Option<Instant> = None;
    let mut waiting: Option<String> = None;
    let mut waiting_initialized = false;

    while !shutdown.load(Ordering::Relaxed) {
        // Attach watchers for every root that exists and is not attached yet.
        // Re-canonicalize late-created roots so macOS `/var` -> `/private/var`
        // symlinks match event paths emitted by `notify`.
        for root in roots.iter_mut() {
            if !root.is_dir() {
                continue;
            }
            if let Ok(canonical) = std::fs::canonicalize(&*root) {
                if canonical != *root && !watchers.iter().any(|(path, _)| path == &*root) {
                    *root = canonical;
                }
            }
            if watchers.iter().any(|(path, _)| path == &*root) {
                continue;
            }
            match attach_watcher(root, sender.clone()) {
                Ok(watcher) => watchers.push((root.clone(), watcher)),
                Err(error) => {
                    update_status(&status, |state| {
                        state.running = false;
                        state.last_error = Some(truncate_error(&error));
                    });
                }
            }
        }

        // Drop watchers for roots that disappeared (editor uninstalled/moved).
        let attached_before = watchers.len();
        watchers.retain(|(root, _)| root.is_dir());
        if watchers.len() != attached_before {
            scanned.retain(|root| watchers.iter().any(|(path, _)| path == root));
            if watchers.is_empty() {
                pending.clear();
                last_event = None;
                first_pending_at = None;
            }
        }

        let current_waiting = if watchers.is_empty() {
            Some(match roots.first() {
                Some(first) => format!("waiting for session directory {}", first.display()),
                None => "session directory could not be resolved".to_string(),
            })
        } else {
            None
        };
        if !waiting_initialized || current_waiting != waiting {
            let message = current_waiting.clone();
            update_status(&status, |state| {
                state.running = message.is_none();
                if let Some(message) = message {
                    state.last_error = Some(truncate_error(&message));
                } else {
                    state.last_error = None;
                }
            });
            waiting = current_waiting;
            waiting_initialized = true;
        }

        // Initial scan for roots that just became available.
        for root in roots.iter() {
            if !watchers.iter().any(|(path, _)| path == root) {
                continue;
            }
            if scanned.insert(root.clone()) {
                perform_initial_scan(kind, root, &vault, &status, on_vault_changed.as_ref());
            }
        }

        if watchers.is_empty() {
            if !sleep_interruptible(&shutdown, Duration::from_millis(150), ROOT_RETRY) {
                break;
            }
            continue;
        }

        match receiver.recv_timeout(TICK) {
            Ok(path) => {
                let now = Instant::now();
                if roots.iter().any(|root| kind.is_relevant(root, &path)) {
                    pending.insert(path);
                    last_event = Some(now);
                    if first_pending_at.is_none() {
                        first_pending_at = Some(now);
                    }
                }
                // Drain all immediately queued events before checking debounce.
                while let Ok(more) = receiver.try_recv() {
                    if roots.iter().any(|root| kind.is_relevant(root, &more)) {
                        pending.insert(more);
                        last_event = Some(now);
                        if first_pending_at.is_none() {
                            first_pending_at = Some(now);
                        }
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        let debounce_elapsed = last_event.is_some_and(|instant| instant.elapsed() >= DEBOUNCE)
            || first_pending_at.is_some_and(|instant| instant.elapsed() >= MAX_DEBOUNCE);
        if !pending.is_empty() && debounce_elapsed {
            process_pending(
                kind,
                &roots,
                &vault,
                &status,
                &mut pending,
                on_vault_changed.as_ref(),
            );
            if pending.is_empty() {
                last_event = None;
                first_pending_at = None;
            } else {
                // Overflow remains queued; re-arm timers so it drains next cycle.
                let now = Instant::now();
                last_event = Some(now);
                first_pending_at = Some(now);
            }
        }
    }

    update_status(&status, |state| {
        state.running = false;
    });
}

fn attach_watcher(
    root: &Path,
    sender: Sender<PathBuf>,
) -> std::result::Result<RecommendedWatcher, String> {
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let Ok(event) = event else {
            return;
        };
        if matches!(event.kind, EventKind::Access(_) | EventKind::Remove(_)) {
            return;
        }
        for path in event.paths {
            let _ = sender.send(path);
        }
    })
    .map_err(|error| format!("could not create filesystem watcher: {error}"))?;

    watcher
        .watch(root, RecursiveMode::Recursive)
        .map_err(|error| format!("could not watch {}: {error}", root.display()))?;

    Ok(watcher)
}

fn sleep_interruptible(shutdown: &AtomicBool, step: Duration, total: Duration) -> bool {
    let deadline = Instant::now() + total;
    while Instant::now() < deadline {
        if shutdown.load(Ordering::Relaxed) {
            return false;
        }
        thread::sleep(step);
    }
    !shutdown.load(Ordering::Relaxed)
}

fn perform_initial_scan(
    kind: AdapterKind,
    root: &Path,
    vault: &VaultHandle,
    status: &Arc<Mutex<WatcherStatus>>,
    on_vault_changed: Option<&VaultChangedCallback>,
) {
    let outcome = vault.with_vault(|vault| Ok(kind.scan_root(vault, root)));
    match outcome {
        Ok(scan) => {
            let last_error = scan.errors.last().cloned();
            let changed = scan.conversations > 0 || scan.messages > 0;
            update_status(status, |state| {
                state.files_processed += scan.conversations;
                state.conversations_ingested += scan.conversations;
                state.messages_ingested += scan.messages;
                if scan.conversations > 0 {
                    state.last_event_at = Some(now_millis());
                }
                if let Some(error) = last_error {
                    state.last_error = Some(truncate_error(&error));
                }
            });
            if changed {
                if let Some(callback) = on_vault_changed {
                    callback();
                }
            }
        }
        Err(error) => update_status(status, |state| {
            state.last_error = Some(truncate_error(&error.to_string()));
        }),
    }
}

fn process_pending(
    kind: AdapterKind,
    roots: &[PathBuf],
    vault: &VaultHandle,
    status: &Arc<Mutex<WatcherStatus>>,
    pending: &mut HashSet<PathBuf>,
    on_vault_changed: Option<&VaultChangedCallback>,
) {
    let mut paths: Vec<PathBuf> = pending.drain().collect();
    paths.sort();
    paths.retain(|path| roots.iter().any(|root| kind.is_relevant(root, path)));

    let mut files = 0u64;
    let mut conversations = 0u64;
    let mut messages = 0u64;
    let mut last_error: Option<String> = None;
    let mut overflow: VecDeque<PathBuf> = VecDeque::new();

    for (index, path) in paths.iter().enumerate() {
        if index >= MAX_BATCH {
            overflow.push_back(path.clone());
            continue;
        }
        let Some(root) = roots.iter().find(|root| path.starts_with(root)) else {
            continue;
        };
        // Acquire the vault lock per file so UI reads and HTTP ingests can
        // interleave cleanly between files instead of stalling across a batch.
        match vault.with_vault(|vault| kind.ingest_path(vault, root, path)) {
            Ok((conversation_count, message_count)) => {
                files += 1;
                conversations += conversation_count;
                messages += message_count;
            }
            Err(crate::error::ChatistoryError::NotFound(_)) => {
                // Transient temp files or deleted sessions should not pollute last_error.
            }
            Err(error) => {
                files += 1;
                last_error = Some(truncate_error(&format!("{}: {error}", path.display())));
            }
        }
    }

    if files > 0 || last_error.is_some() {
        update_status(status, |state| {
            state.files_processed += files;
            state.conversations_ingested += conversations;
            state.messages_ingested += messages;
            state.last_event_at = Some(now_millis());
            if let Some(error) = last_error {
                state.last_error = Some(error);
            } else {
                state.last_error = None;
            }
        });
    }

    if conversations > 0 || messages > 0 {
        if let Some(callback) = on_vault_changed {
            callback();
        }
    }

    // Leave overflow for the next debounce cycle rather than blocking the
    // worker for an unbounded amount of time; re-queue the paths.
    for path in overflow {
        pending.insert(path);
    }
}

fn update_status(status: &Arc<Mutex<WatcherStatus>>, update: impl FnOnce(&mut WatcherStatus)) {
    if let Ok(mut guard) = status.lock() {
        update(&mut guard);
    }
}

fn truncate_error(message: &str) -> String {
    if message.chars().count() <= MAX_STATUS_ERROR_CHARS {
        return message.to_string();
    }
    let mut truncated: String = message.chars().take(MAX_STATUS_ERROR_CHARS).collect();
    truncated.push('…');
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapters_report_stable_names() {
        assert_eq!(AdapterKind::OpenCode.name(), "opencode");
        assert_eq!(AdapterKind::ClaudeCode.name(), "claude_code");
        assert_eq!(AdapterKind::Codex.name(), "codex");
        assert_eq!(AdapterKind::ContinueDev.name(), "continue_dev");
        assert_eq!(AdapterKind::VscodeAgents.name(), "vscode_agents");
        assert_eq!(AdapterKind::LmStudio.name(), "lm_studio");
        assert_eq!(AdapterKind::Jan.name(), "jan");
        assert_eq!(AdapterKind::OpenWebUi.name(), "open_webui");
        assert_eq!(AdapterKind::Anythingllm.name(), "anythingllm");
        assert_eq!(AdapterKind::Cursor.name(), "cursor");
        assert_eq!(AdapterKind::ClaudeDesktop.name(), "claude_desktop");
        assert_eq!(AdapterKind::ChatgptDesktop.name(), "chatgpt_desktop");
        assert_eq!(AdapterKind::GeminiDesktop.name(), "gemini_desktop");
        assert_eq!(AdapterKind::Antigravity.name(), "antigravity");
        assert_eq!(AdapterKind::ALL.len(), 14);
    }

    #[test]
    fn adapters_resolve_their_roots() {
        let roots = WatcherRoots::custom(
            Some(PathBuf::from("/tmp/opencode")),
            Some(PathBuf::from("/tmp/claude")),
        )
        .with_codex(Some(PathBuf::from("/tmp/codex")))
        .with_continue_dev(Some(PathBuf::from("/tmp/continue")))
        .with_vscode_agents(vec![PathBuf::from("/tmp/vscode")])
        .with_lm_studio(Some(PathBuf::from("/tmp/lm-studio")))
        .with_jan(Some(PathBuf::from("/tmp/Jan")))
        .with_open_webui(Some(PathBuf::from("/tmp/webui")))
        .with_anythingllm(Some(PathBuf::from("/tmp/anythingllm")))
        .with_claude_desktop(Some(PathBuf::from("/tmp/Claude")))
        .with_chatgpt_desktop(Some(PathBuf::from("/tmp/com.openai.chat")))
        .with_gemini_desktop(Some(PathBuf::from("/tmp/com.google.GeminiMacOS")))
        .with_antigravity(Some(PathBuf::from("/tmp/antigravity")));

        assert_eq!(
            AdapterKind::OpenCode.roots(&roots),
            vec![PathBuf::from("/tmp/opencode")]
        );
        assert_eq!(
            AdapterKind::LmStudio.roots(&roots),
            vec![PathBuf::from("/tmp/lm-studio")]
        );
        assert_eq!(
            AdapterKind::Jan.roots(&roots),
            vec![PathBuf::from("/tmp/Jan")]
        );
        assert_eq!(
            AdapterKind::OpenWebUi.roots(&roots),
            vec![PathBuf::from("/tmp/webui")]
        );
        assert_eq!(
            AdapterKind::Anythingllm.roots(&roots),
            vec![PathBuf::from("/tmp/anythingllm")]
        );
        assert_eq!(
            AdapterKind::ContinueDev.roots(&roots),
            vec![PathBuf::from("/tmp/continue")]
        );
        assert_eq!(
            AdapterKind::VscodeAgents.roots(&roots),
            vec![PathBuf::from("/tmp/vscode")]
        );
        assert_eq!(
            AdapterKind::ClaudeDesktop.roots(&roots),
            vec![PathBuf::from("/tmp/Claude")]
        );
        assert_eq!(
            AdapterKind::ChatgptDesktop.roots(&roots),
            vec![PathBuf::from("/tmp/com.openai.chat")]
        );
        assert_eq!(
            AdapterKind::GeminiDesktop.roots(&roots),
            vec![PathBuf::from("/tmp/com.google.GeminiMacOS")]
        );
        assert_eq!(
            AdapterKind::Antigravity.roots(&roots),
            vec![PathBuf::from("/tmp/antigravity")]
        );
    }

    #[test]
    fn truncates_long_errors() {
        let long = "x".repeat(MAX_STATUS_ERROR_CHARS + 25);
        let truncated = truncate_error(&long);
        assert_eq!(truncated.chars().count(), MAX_STATUS_ERROR_CHARS + 1);
        assert!(truncated.ends_with('…'));
    }
}
