//! Default locations of local AI tool session stores.
//!
//! Environment overrides (`OPENCODE_DATA_DIR`, `XDG_DATA_HOME`,
//! `CLAUDE_CONFIG_DIR`, `CODEX_HOME`) let tests and power users relocate the
//! stores.

use std::path::PathBuf;

/// Roots watched for the supported local tools.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WatcherRoots {
    /// OpenCode data directory containing `storage/session`, `storage/message`
    /// and `storage/part`.
    pub opencode: Option<PathBuf>,
    /// Claude Code `projects` directory containing `**/*.jsonl` session logs.
    pub claude_code: Option<PathBuf>,
    /// Codex CLI `sessions` directory containing `**/rollout-*.jsonl` logs.
    pub codex: Option<PathBuf>,
}

impl WatcherRoots {
    /// Resolve roots from environment variables and the user's home directory.
    pub fn defaults() -> Self {
        Self {
            opencode: default_opencode_root(),
            claude_code: default_claude_code_root(),
            codex: default_codex_root(),
        }
    }

    /// Explicit roots, primarily for tests and diagnostics.
    pub fn custom(opencode: Option<PathBuf>, claude_code: Option<PathBuf>) -> Self {
        Self {
            opencode,
            claude_code,
            codex: None,
        }
    }

    /// Attach an explicit Codex sessions root.
    pub fn with_codex(mut self, codex: Option<PathBuf>) -> Self {
        self.codex = codex;
        self
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

fn non_empty_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

fn default_opencode_root() -> Option<PathBuf> {
    if let Some(explicit) = non_empty_env("OPENCODE_DATA_DIR") {
        return Some(explicit);
    }

    let data_home =
        non_empty_env("XDG_DATA_HOME").or_else(|| home_dir().map(|home| home.join(".local/share")));
    if let Some(data_home) = &data_home {
        let candidate = data_home.join("opencode");
        if candidate.exists() {
            return Some(candidate);
        }
    }

    #[cfg(target_os = "macos")]
    if let Some(home) = home_dir() {
        let candidate = home.join("Library/Application Support/opencode");
        if candidate.exists() {
            return Some(candidate);
        }
    }

    data_home.map(|data_home| data_home.join("opencode"))
}

fn default_claude_code_root() -> Option<PathBuf> {
    if let Some(config) = non_empty_env("CLAUDE_CONFIG_DIR") {
        if config.file_name().and_then(|name| name.to_str()) == Some("projects") {
            return Some(config);
        }
        return Some(config.join("projects"));
    }

    home_dir().map(|home| home.join(".claude/projects"))
}

fn default_codex_root() -> Option<PathBuf> {
    if let Some(home) = non_empty_env("CODEX_HOME") {
        if home.file_name().and_then(|name| name.to_str()) == Some("sessions") {
            return Some(home);
        }
        return Some(home.join("sessions"));
    }

    home_dir().map(|home| home.join(".codex/sessions"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_roots_are_preserved() {
        let roots = WatcherRoots::custom(
            Some(PathBuf::from("/tmp/opencode")),
            Some(PathBuf::from("/tmp/claude/projects")),
        )
        .with_codex(Some(PathBuf::from("/tmp/codex/sessions")));
        assert_eq!(roots.opencode, Some(PathBuf::from("/tmp/opencode")));
        assert_eq!(
            roots.claude_code,
            Some(PathBuf::from("/tmp/claude/projects"))
        );
        assert_eq!(roots.codex, Some(PathBuf::from("/tmp/codex/sessions")));
    }
}
