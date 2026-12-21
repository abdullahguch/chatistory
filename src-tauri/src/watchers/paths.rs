//! Default locations of local AI tool session stores.
//!
//! Environment overrides (`OPENCODE_DATA_DIR`, `XDG_DATA_HOME`,
//! `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `CONTINUE_GLOBAL_DIR`) let tests and power
//! users relocate the stores. `CHATISTORY_VSCODE_GLOBAL_STORAGE` may point at one
//! or more `globalStorage` directories for editor-hosted agents. Desktop AI apps
//! can be relocated with `CHATISTORY_CLAUDE_DESKTOP_DIR`,
//! `CHATISTORY_CHATGPT_DESKTOP_DIR`, `CHATISTORY_GEMINI_DESKTOP_DIR` and
//! `CHATISTORY_ANTIGRAVITY_DIR` (or `ANTIGRAVITY_DIR`).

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
    /// LM Studio home directory containing `conversations/` and `user-files/`.
    pub lm_studio: Option<PathBuf>,
    /// Open WebUI data directory containing `webui.db`.
    pub open_webui: Option<PathBuf>,
    /// AnythingLLM `storage` directory containing `anythingllm.db`.
    pub anythingllm: Option<PathBuf>,
    /// Jan `data` directory containing `threads/`.
    pub jan: Option<PathBuf>,
    /// Cursor `User` directory containing `globalStorage/state.vscdb` and
    /// `workspaceStorage/*/state.vscdb`.
    pub cursor: Option<PathBuf>,
    /// Claude Desktop app data directory containing `local-agent-mode-sessions/`
    /// and `claude-code-sessions/`.
    pub claude_desktop: Option<PathBuf>,
    /// ChatGPT Desktop app data directory containing `conversations-*` profiles.
    pub chatgpt_desktop: Option<PathBuf>,
    /// Gemini Desktop cache directory searched for encrypted `ChatInfo2.store`
    /// databases (detection only).
    pub gemini_desktop: Option<PathBuf>,
    /// Antigravity data directory containing `brain/` transcripts and
    /// `conversation_summaries.db`.
    pub antigravity: Option<PathBuf>,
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
            lm_studio: default_lm_studio_root(),
            open_webui: default_open_webui_root(),
            anythingllm: default_anythingllm_root(),
            jan: default_jan_root(),
            cursor: default_cursor_root(),
            claude_desktop: default_claude_desktop_root(),
            chatgpt_desktop: default_chatgpt_desktop_root(),
            gemini_desktop: default_gemini_desktop_root(),
            antigravity: default_antigravity_root(),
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
            lm_studio: None,
            open_webui: None,
            anythingllm: None,
            jan: None,
            cursor: None,
            claude_desktop: None,
            chatgpt_desktop: None,
            gemini_desktop: None,
            antigravity: None,
        }
    }

    /// Attach an explicit Cursor `User` directory.
    pub fn with_cursor(mut self, cursor: Option<PathBuf>) -> Self {
        self.cursor = cursor;
        self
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

    /// Attach an explicit LM Studio home directory.
    pub fn with_lm_studio(mut self, lm_studio: Option<PathBuf>) -> Self {
        self.lm_studio = lm_studio;
        self
    }

    /// Attach an explicit Open WebUI data directory.
    pub fn with_open_webui(mut self, open_webui: Option<PathBuf>) -> Self {
        self.open_webui = open_webui;
        self
    }

    /// Attach an explicit AnythingLLM storage directory.
    pub fn with_anythingllm(mut self, anythingllm: Option<PathBuf>) -> Self {
        self.anythingllm = anythingllm;
        self
    }

    /// Attach an explicit Jan data directory.
    pub fn with_jan(mut self, jan: Option<PathBuf>) -> Self {
        self.jan = jan;
        self
    }

    /// Attach an explicit Claude Desktop app data directory.
    pub fn with_claude_desktop(mut self, claude_desktop: Option<PathBuf>) -> Self {
        self.claude_desktop = claude_desktop;
        self
    }

    /// Attach an explicit ChatGPT Desktop app data directory.
    pub fn with_chatgpt_desktop(mut self, chatgpt_desktop: Option<PathBuf>) -> Self {
        self.chatgpt_desktop = chatgpt_desktop;
        self
    }

    /// Attach an explicit Gemini Desktop cache directory.
    pub fn with_gemini_desktop(mut self, gemini_desktop: Option<PathBuf>) -> Self {
        self.gemini_desktop = gemini_desktop;
        self
    }

    /// Attach an explicit Antigravity data directory.
    pub fn with_antigravity(mut self, antigravity: Option<PathBuf>) -> Self {
        self.antigravity = antigravity;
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

    #[cfg(target_os = "windows")]
    for env_key in ["LOCALAPPDATA", "APPDATA"] {
        if let Some(base) = non_empty_env(env_key) {
            let candidate = base.join("opencode");
            if candidate.exists() {
                return Some(candidate);
            }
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
        ["Code", "Code - Insiders", "VSCodium", "Cursor", "Windsurf"]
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
        ["Code", "Code - Insiders", "VSCodium", "Cursor", "Windsurf"]
            .into_iter()
            .map(|app| app_data.join(app).join("User"))
            .collect()
    } else {
        let config_home = non_empty_env("XDG_CONFIG_HOME")
            .or_else(|| home_dir().map(|home| home.join(".config")));
        let Some(config_home) = config_home else {
            return Vec::new();
        };
        ["Code", "Code - Insiders", "VSCodium", "Cursor", "Windsurf"]
            .into_iter()
            .map(|app| config_home.join(app).join("User"))
            .collect()
    };

    user_config_dirs
        .into_iter()
        .map(|dir| dir.join("globalStorage"))
        .collect()
}

/// LM Studio keeps chats in `<home>/conversations` and uploads in
/// `<home>/user-files`. The active home is recorded in
/// `~/.lmstudio-home-pointer`; older installs used `~/.lmstudio`, newer ones
/// default to `~/.cache/lm-studio`.
fn default_lm_studio_root() -> Option<PathBuf> {
    if let Some(explicit) = non_empty_env("LMSTUDIO_HOME") {
        return Some(explicit);
    }

    if let Some(home) = home_dir() {
        let pointer = home.join(".lmstudio-home-pointer");
        if let Ok(contents) = std::fs::read_to_string(&pointer) {
            let path = PathBuf::from(contents.trim());
            if !path.as_os_str().is_empty() {
                return Some(path);
            }
        }
    }

    let home = home_dir()?;
    let cache = home.join(".cache/lm-studio");
    if cache.join("conversations").is_dir() {
        return Some(cache);
    }
    Some(home.join(".lmstudio"))
}

/// Open WebUI stores `webui.db` in its data directory (`DATA_DIR`).
fn default_open_webui_root() -> Option<PathBuf> {
    if let Some(explicit) = non_empty_env("CHATISTORY_OPEN_WEBUI_DATA_DIR")
        .or_else(|| non_empty_env("OPEN_WEBUI_DATA_DIR"))
    {
        return Some(explicit);
    }

    let home = home_dir()?;
    for candidate in [home.join(".open-webui"), home.join("open-webui")] {
        if candidate.join("webui.db").is_file() || candidate.join("data/webui.db").is_file() {
            return Some(candidate);
        }
    }
    Some(home.join(".open-webui"))
}

/// AnythingLLM desktop keeps `anythingllm.db` under `storage/`.
fn default_anythingllm_root() -> Option<PathBuf> {
    if let Some(explicit) = non_empty_env("ANYTHINGLLM_STORAGE_DIR") {
        return Some(explicit);
    }

    if cfg!(target_os = "macos") {
        return home_dir()
            .map(|home| home.join("Library/Application Support/anythingllm-desktop/storage"));
    }
    if cfg!(target_os = "windows") {
        return non_empty_env("APPDATA")
            .map(|app_data| app_data.join("anythingllm-desktop/storage"));
    }

    let config_home =
        non_empty_env("XDG_CONFIG_HOME").or_else(|| home_dir().map(|home| home.join(".config")));
    config_home.map(|config| config.join("anythingllm-desktop/storage"))
}

fn default_cursor_root() -> Option<PathBuf> {
    if let Some(explicit) = non_empty_env("CHATISTORY_CURSOR_DIR") {
        return Some(explicit);
    }

    if cfg!(target_os = "macos") {
        return home_dir().map(|home| home.join("Library/Application Support/Cursor/User"));
    }
    if cfg!(target_os = "windows") {
        return non_empty_env("APPDATA").map(|app_data| app_data.join("Cursor/User"));
    }
    let config_home =
        non_empty_env("XDG_CONFIG_HOME").or_else(|| home_dir().map(|home| home.join(".config")));
    config_home.map(|config| config.join("Cursor/User"))
}

/// Jan stores each thread under `<data dir>/threads/<thread_id>/`.
fn default_jan_root() -> Option<PathBuf> {
    if let Some(explicit) = non_empty_env("JAN_DATA_DIR") {
        return Some(explicit);
    }

    let mut candidates: Vec<PathBuf> = if cfg!(target_os = "macos") {
        home_dir()
            .map(|home| {
                vec![
                    home.join("Library/Application Support/Jan/data"),
                    home.join("jan/data"),
                    home.join("jan"),
                ]
            })
            .unwrap_or_default()
    } else if cfg!(target_os = "windows") {
        let mut paths = Vec::new();
        if let Some(app_data) = non_empty_env("APPDATA") {
            paths.push(app_data.join("Jan/data"));
        }
        if let Some(home) = home_dir() {
            paths.push(home.join("jan/data"));
            paths.push(home.join("jan"));
        }
        paths
    } else {
        let data_home = non_empty_env("XDG_DATA_HOME")
            .or_else(|| home_dir().map(|home| home.join(".local/share")));
        let mut paths = Vec::new();
        if let Some(data_home) = &data_home {
            paths.push(data_home.join("Jan/data"));
        }
        if let Some(home) = home_dir() {
            paths.push(home.join("jan/data"));
            paths.push(home.join("jan"));
        }
        paths
    };

    // Respect Jan's `settings.json` `data_folder` pointer when present.
    let settings_candidates: Vec<PathBuf> = candidates
        .iter()
        .map(|candidate| candidate.join("settings.json"))
        .collect();
    for settings in settings_candidates {
        if let Ok(text) = std::fs::read_to_string(&settings) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(folder) = value.get("data_folder").and_then(|v| v.as_str()) {
                    let trimmed = folder.trim();
                    if !trimmed.is_empty() {
                        candidates.insert(0, PathBuf::from(trimmed));
                    }
                }
            }
        }
    }

    if let Some(existing) = candidates
        .iter()
        .find(|candidate| candidate.join("threads").is_dir())
    {
        return Some(existing.clone());
    }
    candidates.into_iter().next()
}

fn default_claude_desktop_root() -> Option<PathBuf> {
    if let Some(explicit) = non_empty_env("CHATISTORY_CLAUDE_DESKTOP_DIR")
        .or_else(|| non_empty_env("CLAUDE_DESKTOP_DIR"))
    {
        return Some(explicit);
    }

    if cfg!(target_os = "macos") {
        return home_dir().map(|home| home.join("Library/Application Support/Claude"));
    }
    if cfg!(target_os = "windows") {
        return non_empty_env("APPDATA").map(|app_data| app_data.join("Claude"));
    }
    let config_home =
        non_empty_env("XDG_CONFIG_HOME").or_else(|| home_dir().map(|home| home.join(".config")));
    config_home.map(|config| config.join("Claude"))
}

fn default_chatgpt_desktop_root() -> Option<PathBuf> {
    if let Some(explicit) = non_empty_env("CHATISTORY_CHATGPT_DESKTOP_DIR")
        .or_else(|| non_empty_env("CHATGPT_DESKTOP_DIR"))
    {
        return Some(explicit);
    }

    if cfg!(target_os = "macos") {
        return home_dir().map(|home| home.join("Library/Application Support/com.openai.chat"));
    }
    if cfg!(target_os = "windows") {
        return non_empty_env("APPDATA").map(|app_data| app_data.join("com.openai.chat"));
    }
    let config_home =
        non_empty_env("XDG_CONFIG_HOME").or_else(|| home_dir().map(|home| home.join(".config")));
    config_home.map(|config| config.join("com.openai.chat"))
}

fn default_gemini_desktop_root() -> Option<PathBuf> {
    if let Some(explicit) = non_empty_env("CHATISTORY_GEMINI_DESKTOP_DIR")
        .or_else(|| non_empty_env("GEMINI_DESKTOP_CACHE_DIR"))
    {
        return Some(explicit);
    }

    if cfg!(target_os = "macos") {
        return home_dir().map(|home| home.join("Library/Caches/com.google.GeminiMacOS"));
    }
    if cfg!(target_os = "windows") {
        return non_empty_env("LOCALAPPDATA").map(|local| local.join("com.google.GeminiMacOS"));
    }
    let cache_home =
        non_empty_env("XDG_CACHE_HOME").or_else(|| home_dir().map(|home| home.join(".cache")));
    cache_home.map(|cache| cache.join("com.google.GeminiMacOS"))
}

fn default_antigravity_root() -> Option<PathBuf> {
    if let Some(explicit) =
        non_empty_env("CHATISTORY_ANTIGRAVITY_DIR").or_else(|| non_empty_env("ANTIGRAVITY_DIR"))
    {
        return Some(explicit);
    }
    home_dir().map(|home| home.join(".gemini/antigravity"))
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
        assert!(roots.lm_studio.is_none());
        assert!(roots.open_webui.is_none());
        assert!(roots.anythingllm.is_none());
        assert!(roots.jan.is_none());
        assert!(roots.claude_desktop.is_none());
        assert!(roots.chatgpt_desktop.is_none());
        assert!(roots.gemini_desktop.is_none());
        assert!(roots.antigravity.is_none());
    }

    #[test]
    fn local_app_roots_can_be_attached() {
        let roots = WatcherRoots::custom(None, None)
            .with_lm_studio(Some(PathBuf::from("/tmp/lm-studio")))
            .with_open_webui(Some(PathBuf::from("/tmp/open-webui")))
            .with_anythingllm(Some(PathBuf::from("/tmp/anythingllm/storage")))
            .with_jan(Some(PathBuf::from("/tmp/Jan/data")))
            .with_claude_desktop(Some(PathBuf::from("/tmp/Claude")))
            .with_chatgpt_desktop(Some(PathBuf::from("/tmp/com.openai.chat")))
            .with_gemini_desktop(Some(PathBuf::from("/tmp/com.google.GeminiMacOS")))
            .with_antigravity(Some(PathBuf::from("/tmp/antigravity")));
        assert_eq!(roots.lm_studio, Some(PathBuf::from("/tmp/lm-studio")));
        assert_eq!(roots.open_webui, Some(PathBuf::from("/tmp/open-webui")));
        assert_eq!(
            roots.anythingllm,
            Some(PathBuf::from("/tmp/anythingllm/storage"))
        );
        assert_eq!(roots.jan, Some(PathBuf::from("/tmp/Jan/data")));
        assert_eq!(roots.claude_desktop, Some(PathBuf::from("/tmp/Claude")));
        assert_eq!(
            roots.chatgpt_desktop,
            Some(PathBuf::from("/tmp/com.openai.chat"))
        );
        assert_eq!(
            roots.gemini_desktop,
            Some(PathBuf::from("/tmp/com.google.GeminiMacOS"))
        );
        assert_eq!(roots.antigravity, Some(PathBuf::from("/tmp/antigravity")));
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
