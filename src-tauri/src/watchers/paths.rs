//! Default locations of local AI tool session stores.
//!
//! Environment overrides (`OPENCODE_DATA_DIR`, `XDG_DATA_HOME`,
//! `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `CONTINUE_GLOBAL_DIR`) let tests and power
//! users relocate the stores. `CHATISTORY_VSCODE_GLOBAL_STORAGE` may point at one
//! or more `globalStorage` directories for editor-hosted agents.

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
    /// Continue.dev `sessions` directory containing one JSON file per chat.
    pub continue_dev: Option<PathBuf>,
    /// `globalStorage` directories of every installed VS Code-family editor.
    pub vscode_agents: Vec<PathBuf>,
}

impl WatcherRoots {
    /// Resolve roots from environment variables and the user's home directory.
    pub fn defaults() -> Self {
        Self {
            opencode: default_opencode_root(),
            claude_code: default_claude_code_root(),
            codex: default_codex_root(),
            continue_dev: default_continue_dev_root(),
            vscode_agents: default_vscode_agents_roots(),
        }
    }

    /// Explicit roots, primarily for tests and diagnostics.
    pub fn custom(opencode: Option<PathBuf>, claude_code: Option<PathBuf>) -> Self {
        Self {
            opencode,
            claude_code,
            codex: None,
            continue_dev: None,
            vscode_agents: Vec::new(),
        }
    }

    /// Attach an explicit Codex sessions root.
    pub fn with_codex(mut self, codex: Option<PathBuf>) -> Self {
        self.codex = codex;
        self
    }

    /// Attach an explicit Continue.dev sessions root.
    pub fn with_continue_dev(mut self, continue_dev: Option<PathBuf>) -> Self {
        self.continue_dev = continue_dev;
        self
    }

    /// Attach explicit VS Code-family `globalStorage` roots.
    pub fn with_vscode_agents(mut self, vscode_agents: Vec<PathBuf>) -> Self {
        self.vscode_agents = vscode_agents;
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

fn default_continue_dev_root() -> Option<PathBuf> {
    if let Some(config) = non_empty_env("CONTINUE_CONFIG_DIR") {
        // `CONTINUE_CONFIG_DIR` already points at `<home>/.continue`.
        if config.file_name().and_then(|name| name.to_str()) == Some("sessions") {
            return Some(config);
        }
        return Some(config.join("sessions"));
    }
    if let Some(global) = non_empty_env("CONTINUE_GLOBAL_DIR") {
        if global.file_name().and_then(|name| name.to_str()) == Some("sessions") {
            return Some(global);
        }
        return Some(global.join("sessions"));
    }

    home_dir().map(|home| home.join(".continue/sessions"))
}

/// `globalStorage` folders for VS Code stable, Insiders, VSCodium and Cursor.
fn default_vscode_agents_roots() -> Vec<PathBuf> {
    if let Some(explicit) = non_empty_env("CHATISTORY_VSCODE_GLOBAL_STORAGE") {
        return std::env::split_paths(&explicit).collect();
    }

    let user_config_dirs: Vec<PathBuf> = if cfg!(target_os = "macos") {
        let Some(home) = home_dir() else {
            return Vec::new();
        };
        ["Code", "Code - Insiders", "VSCodium", "Cursor"]
            .into_iter()
            .map(|app| {
                home.join("Library/Application Support")
                    .join(app)
                    .join("User")
            })
            .collect()
    } else if cfg!(target_os = "windows") {
        let Some(app_data) = non_empty_env("APPDATA") else {
            return Vec::new();
        };
        ["Code", "Code - Insiders", "VSCodium", "Cursor"]
            .into_iter()
            .map(|app| app_data.join(app).join("User"))
            .collect()
    } else {
        let config_home = non_empty_env("XDG_CONFIG_HOME")
            .or_else(|| home_dir().map(|home| home.join(".config")));
        let Some(config_home) = config_home else {
            return Vec::new();
        };
        ["Code", "Code - Insiders", "VSCodium", "Cursor"]
            .into_iter()
            .map(|app| config_home.join(app).join("User"))
            .collect()
    };

    user_config_dirs
        .into_iter()
        .map(|dir| dir.join("globalStorage"))
        .collect()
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
        .with_codex(Some(PathBuf::from("/tmp/codex/sessions")))
        .with_continue_dev(Some(PathBuf::from("/tmp/continue/sessions")))
        .with_vscode_agents(vec![PathBuf::from("/tmp/Code/User/globalStorage")]);
        assert_eq!(roots.opencode, Some(PathBuf::from("/tmp/opencode")));
        assert_eq!(
            roots.claude_code,
            Some(PathBuf::from("/tmp/claude/projects"))
        );
        assert_eq!(roots.codex, Some(PathBuf::from("/tmp/codex/sessions")));
        assert_eq!(
            roots.continue_dev,
            Some(PathBuf::from("/tmp/continue/sessions"))
        );
        assert_eq!(
            roots.vscode_agents,
            vec![PathBuf::from("/tmp/Code/User/globalStorage")]
        );
    }

    #[test]
    fn custom_roots_start_without_optional_adapters() {
        let roots = WatcherRoots::custom(None, None);
        assert!(roots.codex.is_none());
        assert!(roots.continue_dev.is_none());
        assert!(roots.vscode_agents.is_empty());
    }

    #[test]
    fn vscode_global_storage_env_override_is_split() {
        // `std::env::set_var` is unsafe to race with other tests, so exercise
        // `split_paths` semantics directly.
        let joined = std::env::join_paths([
            PathBuf::from("/tmp/a/globalStorage"),
            PathBuf::from("/tmp/b/globalStorage"),
        ])
        .unwrap();
        let parsed: Vec<PathBuf> = std::env::split_paths(&joined).collect();
        assert_eq!(parsed.len(), 2);
    }
}
