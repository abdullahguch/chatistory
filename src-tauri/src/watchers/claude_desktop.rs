//! Claude Desktop (Cowork / Code) session transcript adapter.
//!
//! Recent Claude Desktop releases keep local agent sessions in the app data
//! directory under `local-agent-mode-sessions/` or `claude-code-sessions/`.
//! Each session's transcript is a Claude Code JSONL log nested below a
//! `.claude/projects/<project-slug>/<cliSessionId>.jsonl` path inside the
//! session storage folder. The line format matches Claude Code (`user`,
//! `assistant`, `system`, `summary`, `custom-title`, `uuid` / `parentUuid`
//! trees, thinking blocks, tool calls/results and inline image blocks), so
//! parsing is shared with [`super::claude_code`].
//!
//! Desktop transcripts are namespaced (`claude-desktop:<cliSessionId>`) and
//! stored under `Platform::Claude` with `origin: "claude_desktop"`, keeping
//! them distinct from Claude Code CLI sessions and Claude web exports.

use std::path::{Path, PathBuf};

use walkdir::WalkDir;

use crate::error::Result;
use crate::ingest::{
    persist_payload_assets, process_payload, IngestConversationPayload, Platform, PreparedAsset,
};
use crate::vault::Vault;

use super::claude_code::{self, SessionContext};
use super::AdapterScan;

const SESSION_ROOTS: [&str; 2] = ["local-agent-mode-sessions", "claude-code-sessions"];
const MAX_SCAN_DEPTH: usize = 18;

fn root_is_session_dir(root: &Path) -> bool {
    root.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| SESSION_ROOTS.contains(&name))
}

fn is_ignored_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("audit.jsonl"))
}

/// Whether `path` is a session transcript below the watched Claude Desktop
/// root. `audit.jsonl` files and unrelated app caches are ignored.
pub fn is_relevant(root: &Path, path: &Path) -> bool {
    if path.extension().and_then(|extension| extension.to_str()) != Some("jsonl")
        || is_ignored_name(path)
    {
        return false;
    }
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    if relative.as_os_str().is_empty() {
        return false;
    }
    if root_is_session_dir(root) {
        return true;
    }
    relative.components().any(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(|name| SESSION_ROOTS.contains(&name))
    })
}

fn session_roots(root: &Path) -> Vec<PathBuf> {
    if root_is_session_dir(root) {
        return vec![root.to_path_buf()];
    }
    SESSION_ROOTS
        .iter()
        .map(|name| root.join(name))
        .filter(|path| path.is_dir())
        .collect()
}

/// Scan every Claude Desktop session transcript under the watched root.
pub fn scan_root(vault: &Vault, root: &Path) -> AdapterScan {
    let mut scan = AdapterScan::default();
    if !root.is_dir() {
        return scan;
    }

    let mut files: Vec<PathBuf> = Vec::new();
    for session_root in session_roots(root) {
        files.extend(
            WalkDir::new(&session_root)
                .min_depth(1)
                .max_depth(MAX_SCAN_DEPTH)
                .into_iter()
                .flatten()
                .filter(|entry| entry.file_type().is_file())
                .map(|entry| entry.path().to_path_buf())
                .filter(|path| is_relevant(root, path)),
        );
    }
    files.sort();
    files.dedup();

    for path in files {
        match ingest_file(vault, root, &path) {
            Ok((conversations, messages)) => {
                scan.conversations += conversations;
                scan.messages += messages;
            }
            Err(error) => scan.record_error(format!("{}: {error}", path.display())),
        }
    }

    scan
}

/// Ingest one Claude Desktop transcript, returning `(conversations, messages)`.
pub fn ingest_file(vault: &Vault, root: &Path, path: &Path) -> Result<(u64, u64)> {
    let (payload, prepared) = build_payload(root, path)?;
    let outcome = process_payload(vault.db(), &payload)?;
    if !prepared.is_empty() {
        persist_payload_assets(vault, &payload, &prepared)?;
    }
    Ok((
        1,
        (outcome.inserted_messages + outcome.updated_messages) as u64,
    ))
}

fn relative_key(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    let mut key = String::new();
    for component in relative.components() {
        if !key.is_empty() {
            key.push('/');
        }
        key.push_str(&component.as_os_str().to_string_lossy());
    }
    key
}

/// Normalize one desktop transcript into a canonical Claude conversation.
pub fn build_payload(
    root: &Path,
    path: &Path,
) -> Result<(IngestConversationPayload, Vec<PreparedAsset>)> {
    let base_stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .unwrap_or("session");
    let is_subagent = path.strip_prefix(root).ok().is_some_and(|relative| {
        relative
            .components()
            .any(|component| component.as_os_str() == "subagents")
    });

    let external_id = if is_subagent {
        format!("claude-desktop:{}", relative_key(root, path))
    } else {
        format!("claude-desktop:{base_stem}")
    };

    let context = SessionContext {
        platform: Platform::Claude,
        origin: "claude_desktop",
        external_id,
        session_id: base_stem.to_string(),
        fallback_label: "Claude Desktop session",
        initial_workspace_path: None,
        project: None,
    };
    claude_code::build_payload_with(path, context)
}
