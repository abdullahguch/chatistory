mod common;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chatistory_lib::importers::{import_export, ImportReport};
use chatistory_lib::ingest::Platform;
use chatistory_lib::vault::{Vault, VaultHandle};
use chatistory_lib::watchers::{
    antigravity, chatgpt_desktop, claude_code, claude_desktop, codex, continue_dev, gemini_desktop,
    opencode, vscode_agents, WatcherManager, WatcherRoots, WatcherStatusReport,
};

/// Every watcher adapter (`AdapterKind::ALL`): OpenCode, Claude Code, Codex,
/// Continue.dev, VS Code agents, LM Studio, Jan, Open WebUI, AnythingLLM,
/// Cursor, Claude Desktop, ChatGPT Desktop, Gemini Desktop and Antigravity.
const WATCHER_ADAPTERS: usize = 14;

fn fixture_root(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn temp_vault() -> (tempfile::TempDir, Vault) {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    (directory, vault)
}

fn messages_by_external_id(database: &chatistory_lib::db::Database) -> HashMap<String, String> {
    database
        .with_connection(|conn| {
            let mut statement =
                conn.prepare("SELECT external_message_id, content_markdown FROM messages")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut map = HashMap::new();
            for row in rows {
                let (id, content) = row?;
                map.insert(id, content);
            }
            Ok(map)
        })
        .unwrap()
}

fn parents_by_external_id(
    database: &chatistory_lib::db::Database,
) -> HashMap<String, Option<String>> {
    database
        .with_connection(|conn| {
            let mut statement = conn.prepare(
                "SELECT m.external_message_id, p.external_message_id
                 FROM messages m
                 LEFT JOIN messages p ON p.id = m.parent_message_id",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })?;
            let mut map = HashMap::new();
            for row in rows {
                let (id, parent) = row?;
                map.insert(id, parent);
            }
            Ok(map)
        })
        .unwrap()
}

fn thinking_for(database: &chatistory_lib::db::Database, external_id: &str) -> Option<String> {
    database
        .with_connection(|conn| {
            Ok(conn
                .query_row(
                    "SELECT thinking_markdown FROM messages WHERE external_message_id = ?1",
                    [external_id],
                    |row| row.get::<_, Option<String>>(0),
                )
                .ok()
                .flatten())
        })
        .unwrap()
}

fn roles_by_external_id(database: &chatistory_lib::db::Database) -> HashMap<String, String> {
    database
        .with_connection(|conn| {
            let mut statement = conn.prepare("SELECT external_message_id, role FROM messages")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut map = HashMap::new();
            for row in rows {
                let (id, role) = row?;
                map.insert(id, role);
            }
            Ok(map)
        })
        .unwrap()
}

fn asset_rows(database: &chatistory_lib::db::Database) -> Vec<(String, String, String)> {
    database
        .with_connection(|conn| {
            let mut statement = conn.prepare(
                "SELECT relative_path, sha256, download_status FROM assets ORDER BY relative_path",
            )?;
            let rows =
                statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            let mut result = Vec::new();
            for row in rows {
                result.push(row?);
            }
            Ok(result)
        })
        .unwrap()
}

fn conversation_platforms_and_sources(
    database: &chatistory_lib::db::Database,
) -> Vec<(String, String, String)> {
    database
        .with_connection(|conn| {
            let mut statement = conn.prepare(
                "SELECT platform, source_type, external_id FROM conversations ORDER BY external_id",
            )?;
            let rows =
                statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            let mut result = Vec::new();
            for row in rows {
                result.push(row?);
            }
            Ok(result)
        })
        .unwrap()
}

fn conversation_metadata(
    database: &chatistory_lib::db::Database,
    external_id: &str,
) -> serde_json::Value {
    database
        .with_connection(|conn| {
            let raw: String = conn.query_row(
                "SELECT metadata_json FROM conversations WHERE external_id = ?1",
                [external_id],
                |row| row.get(0),
            )?;
            Ok(serde_json::from_str(&raw).unwrap_or_else(|_| serde_json::json!({})))
        })
        .unwrap()
}

fn conversation_title(database: &chatistory_lib::db::Database, external_id: &str) -> String {
    database
        .with_connection(|conn| {
            Ok(conn.query_row(
                "SELECT title FROM conversations WHERE external_id = ?1",
                [external_id],
                |row| row.get(0),
            )?)
        })
        .unwrap()
}

fn wait_for(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if condition() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    condition()
}

fn summarize_status(status: &WatcherStatusReport) -> String {
    format!(
        "watchers={:?} error={:?}",
        status
            .watchers
            .iter()
            .map(|watcher| (
                watcher.adapter.clone(),
                watcher.running,
                watcher.last_error.clone()
            ))
            .collect::<Vec<_>>(),
        status.error
    )
}

// ---------------------------------------------------------------------------
// OpenCode watcher adapter
// ---------------------------------------------------------------------------

#[test]
fn opencode_fixture_scan_imports_sessions_parts_and_assets() {
    let (_directory, vault) = temp_vault();
    let root = fixture_root("opencode");
    let scan = opencode::scan_root(&vault, &root);

    assert!(scan.errors.is_empty(), "errors: {:?}", scan.errors);
    assert_eq!(scan.conversations, 2);

    let conversations = conversation_platforms_and_sources(vault.db());
    assert_eq!(conversations.len(), 2);
    assert!(conversations
        .iter()
        .all(|(platform, source, _)| platform == "opencode" && source == "desktop_watcher"));

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages.len(), 4);
    assert!(messages["msg_01_user"].contains("500 error"));
    assert!(messages["msg_02_assistant"].contains("HttpOnly"));
    assert!(messages["msg_02_assistant"].contains("**Tool: bash**"));
    assert!(messages["msg_02_assistant"].contains("4 passed"));
    assert_eq!(
        thinking_for(vault.db(), "msg_02_assistant").as_deref(),
        Some("Check the session cookie handling.")
    );
    assert!(messages["msg2_02_assistant"].contains("tiny screenshot"));

    let parents = parents_by_external_id(vault.db());
    assert_eq!(parents["msg_02_assistant"].as_deref(), Some("msg_01_user"));
    assert_eq!(
        parents["msg2_02_assistant"].as_deref(),
        Some("msg2_01_user")
    );

    // The inline data-URI screenshot from ses_02 was written into the vault.
    let assets = asset_rows(vault.db());
    assert_eq!(assets.len(), 1);
    assert_eq!(assets[0].2, "completed");
    assert!(assets[0].0.starts_with("assets/opencode/"));
    assert!(assets[0].0.ends_with(".png"));
    let stored_path = vault.root().join(&assets[0].0);
    assert_eq!(fs::read(stored_path).unwrap(), b"hello screenshot");
}

#[test]
fn opencode_rescan_is_idempotent_and_recovers_from_malformed_files() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("opencode");
    copy_dir(&fixture_root("opencode"), &root);
    // Corrupt one part file; the session must still import with the remaining parts.
    fs::write(
        root.join("storage/part/msg_02_assistant/prt_99.json"),
        b"{not valid json",
    )
    .unwrap();

    let (_vault_dir, vault) = temp_vault();
    let first = opencode::scan_root(&vault, &root);
    assert_eq!(first.conversations, 2);
    let stats_after_first = vault.db().stats().unwrap();
    assert_eq!(stats_after_first.messages, 4);

    let second = opencode::scan_root(&vault, &root);
    assert_eq!(second.conversations, 2);
    assert_eq!(vault.db().stats().unwrap().messages, 4);
    assert_eq!(vault.db().stats().unwrap().conversations, 2);
    assert_eq!(vault.db().stats().unwrap().assets, 1);
}

#[test]
fn opencode_single_file_ingest_resolves_session_from_part_file() {
    let (_directory, vault) = temp_vault();
    let root = fixture_root("opencode");
    let part = root.join("storage/part/msg_02_assistant/prt_03.json");

    assert!(opencode::is_relevant(&root, &part));
    let session_id = opencode::session_id_for_path(&root, &part);
    assert_eq!(session_id.as_deref(), Some("ses_01"));

    let (conversations, _messages) = opencode::ingest_file(&vault, &root, &part).unwrap();
    assert_eq!(conversations, 1);
    assert_eq!(vault.db().stats().unwrap().conversations, 1);
}

// ---------------------------------------------------------------------------
// Claude Code watcher adapter
// ---------------------------------------------------------------------------

#[test]
fn claude_code_fixture_imports_branches_thinking_and_tools() {
    let (_directory, vault) = temp_vault();
    let root = fixture_root("claude_code/projects");
    let scan = claude_code::scan_root(&vault, &root);

    assert!(scan.errors.is_empty(), "errors: {:?}", scan.errors);
    assert_eq!(scan.conversations, 1);

    let conversations = conversation_platforms_and_sources(vault.db());
    assert_eq!(
        conversations,
        vec![(
            "claude_code".to_string(),
            "desktop_watcher".to_string(),
            "session-1".to_string()
        )]
    );

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages.len(), 4);
    assert!(messages["a-1"].contains("split it into modules"));
    assert!(messages["a-1"].contains("**Tool call: Read**"));
    assert!(messages["t-1"].contains("fn parse() {}"));
    assert!(messages["u-2"].contains("Also add tests."));
    assert_eq!(
        thinking_for(vault.db(), "a-1").as_deref(),
        Some("Split into modules.")
    );

    let parents = parents_by_external_id(vault.db());
    assert_eq!(parents["u-1"], None);
    assert_eq!(parents["a-1"].as_deref(), Some("u-1"));
    assert_eq!(parents["u-2"].as_deref(), Some("a-1"));

    let roles = roles_by_external_id(vault.db());
    assert_eq!(roles["u-1"], "user");
    assert_eq!(roles["a-1"], "assistant");
    assert_eq!(roles["t-1"], "tool");
    assert_eq!(roles["u-2"], "user");

    let title: String = vault
        .db()
        .with_connection(|conn| {
            Ok(conn.query_row("SELECT title FROM conversations", [], |row| row.get(0))?)
        })
        .unwrap();
    assert_eq!(title, "Refactor the parser");

    // Rescanning is idempotent.
    let again = claude_code::scan_root(&vault, &root);
    assert_eq!(again.conversations, 1);
    let stats = vault.db().stats().unwrap();
    assert_eq!(stats.conversations, 1);
    assert_eq!(stats.messages, 4);
}

#[test]
fn claude_code_isolates_malformed_lines_and_files() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("projects");
    let project = root.join("-Users-demo-app");
    fs::create_dir_all(&project).unwrap();

    let mut log = String::new();
    log.push_str("this line is not json\n");
    log.push_str("{\"type\":\"summary\",\"summary\":\"Broken-session survival\"}\n");
    log.push_str(
        "{\"type\":\"user\",\"uuid\":\"u1\",\"timestamp\":\"2024-05-01T12:00:00Z\",\"message\":{\"role\":\"user\",\"content\":\"hello\"}}\n",
    );
    fs::write(project.join("good.jsonl"), log).unwrap();
    fs::write(project.join("bad.jsonl"), "not-json\n{}\n").unwrap();

    let (_vault_dir, vault) = temp_vault();
    let scan = claude_code::scan_root(&vault, &root);
    assert_eq!(scan.conversations, 1);
    assert_eq!(scan.errors.len(), 1, "errors: {:?}", scan.errors);
    assert_eq!(vault.db().stats().unwrap().messages, 1);
}

#[test]
fn claude_code_stores_base64_image_assets() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("projects");
    let project = root.join("-Users-demo-app");
    fs::create_dir_all(&project).unwrap();
    let line = serde_json::json!({
        "type": "user",
        "uuid": "u1",
        "timestamp": "2024-05-01T12:00:00Z",
        "message": {
            "role": "user",
            "content": [
                { "type": "text", "text": "What is this?" },
                {
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": "image/png",
                        "data": "aGVsbG8gc2NyZWVuc2hvdA=="
                    }
                }
            ]
        }
    });
    fs::write(project.join("img.jsonl"), format!("{line}\n")).unwrap();

    let (_vault_dir, vault) = temp_vault();
    let scan = claude_code::scan_root(&vault, &root);
    assert!(scan.errors.is_empty());
    assert_eq!(vault.db().stats().unwrap().messages, 1);

    let assets = asset_rows(vault.db());
    assert_eq!(assets.len(), 1);
    assert_eq!(assets[0].2, "completed");
    let bytes = fs::read(vault.root().join(&assets[0].0)).unwrap();
    assert_eq!(bytes, b"hello screenshot");
}

// ---------------------------------------------------------------------------
// Codex CLI watcher adapter
// ---------------------------------------------------------------------------

#[test]
fn codex_fixture_imports_messages_tools_thinking_and_images() {
    let (_directory, vault) = temp_vault();
    let root = fixture_root("codex/sessions");
    let scan = codex::scan_root(&vault, &root);

    assert!(scan.errors.is_empty(), "errors: {:?}", scan.errors);
    assert_eq!(scan.conversations, 1);

    let conversations = conversation_platforms_and_sources(vault.db());
    assert_eq!(
        conversations,
        vec![(
            "codex".to_string(),
            "desktop_watcher".to_string(),
            "codex-session-1".to_string()
        )]
    );

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages.len(), 7);
    assert!(messages
        .values()
        .any(|text| text.contains("Why does the build fail?")));

    // The injected environment context is stored as a system message.
    let roles = roles_by_external_id(vault.db());
    assert_eq!(
        roles
            .values()
            .filter(|role| role.as_str() == "system")
            .count(),
        1
    );

    let call_id = messages
        .iter()
        .find(|(_, text)| text.contains("**Tool call: shell**"))
        .map(|(id, _)| id.clone())
        .expect("tool call message");
    assert!(messages[&call_id].contains("\"cargo\""));

    let output_id = messages
        .iter()
        .find(|(_, text)| text.contains("could not compile"))
        .map(|(id, _)| id.clone())
        .expect("tool output message");
    // JSON-serialized Codex tool output is unwrapped instead of double-encoded.
    assert!(!messages[&output_id].contains("exit_code"));
    assert_eq!(roles[&output_id], "tool");

    let assistant_id = messages
        .iter()
        .find(|(_, text)| text.contains("missing a semicolon"))
        .map(|(id, _)| id.clone())
        .expect("assistant message");
    assert_eq!(roles[&assistant_id], "assistant");
    assert_eq!(
        thinking_for(vault.db(), &assistant_id).as_deref(),
        Some("Check the build log.")
    );

    let parents = parents_by_external_id(vault.db());
    assert_eq!(parents[&assistant_id].as_deref(), Some(output_id.as_str()));
    assert_eq!(
        parents.values().filter(|parent| parent.is_none()).count(),
        1
    );

    let model_slug: Option<String> = vault
        .db()
        .with_connection(|conn| {
            Ok(conn.query_row("SELECT model_slug FROM conversations", [], |row| row.get(0))?)
        })
        .unwrap();
    assert_eq!(model_slug.as_deref(), Some("gpt-5-codex"));

    let title: String = vault
        .db()
        .with_connection(|conn| {
            Ok(conn.query_row("SELECT title FROM conversations", [], |row| row.get(0))?)
        })
        .unwrap();
    assert_eq!(title, "Why does the build fail?");

    // The inline data-URL screenshot from the later user turn is stored.
    let assets = asset_rows(vault.db());
    assert_eq!(assets.len(), 1);
    assert_eq!(assets[0].2, "completed");
    assert!(assets[0].0.starts_with("assets/codex/"));
    let stored_path = vault.root().join(&assets[0].0);
    assert_eq!(fs::read(stored_path).unwrap(), b"hello screenshot");

    // Rescanning is idempotent.
    let again = codex::scan_root(&vault, &root);
    assert_eq!(again.conversations, 1);
    let stats = vault.db().stats().unwrap();
    assert_eq!(stats.conversations, 1);
    assert_eq!(stats.messages, 7);
}

#[test]
fn codex_isolates_malformed_lines_and_falls_back_to_event_messages() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("sessions");
    let day = root.join("2026/01/02");
    fs::create_dir_all(&day).unwrap();

    fs::write(day.join("rollout-bad.jsonl"), "not-json\n{}\n").unwrap();

    let fallback = [
        serde_json::json!({
            "timestamp": "2026-01-03T09:00:00Z",
            "type": "session_meta",
            "payload": { "id": "legacy-session", "cwd": "/Users/demo/legacy" }
        }),
        serde_json::json!({
            "timestamp": "2026-01-03T09:00:01Z",
            "type": "event_msg",
            "payload": { "type": "user_message", "message": "Legacy prompt" }
        }),
        serde_json::json!({
            "timestamp": "2026-01-03T09:00:02Z",
            "type": "event_msg",
            "payload": { "type": "agent_reasoning", "text": "Legacy reasoning." }
        }),
        serde_json::json!({
            "timestamp": "2026-01-03T09:00:03Z",
            "type": "event_msg",
            "payload": { "type": "agent_message", "message": "Legacy answer" }
        }),
    ];
    let mut contents = String::new();
    for line in fallback {
        contents.push_str(&serde_json::to_string(&line).unwrap());
        contents.push('\n');
    }
    fs::write(day.join("rollout-legacy.jsonl"), contents).unwrap();

    let (_vault_dir, vault) = temp_vault();
    let scan = codex::scan_root(&vault, &root);
    assert_eq!(scan.conversations, 1);
    assert_eq!(scan.errors.len(), 1, "errors: {:?}", scan.errors);

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages.len(), 2);
    assert!(messages.values().any(|text| text == "Legacy prompt"));
    assert!(messages.values().any(|text| text == "Legacy answer"));

    let assistant_id = messages
        .iter()
        .find(|(_, text)| text.as_str() == "Legacy answer")
        .map(|(id, _)| id.clone())
        .unwrap();
    assert_eq!(
        thinking_for(vault.db(), &assistant_id).as_deref(),
        Some("Legacy reasoning.")
    );
}

// ---------------------------------------------------------------------------
// Continue.dev watcher adapter
// ---------------------------------------------------------------------------

fn continue_session(id: &str, title: &str) -> serde_json::Value {
    serde_json::json!({
        "sessionId": id,
        "title": title,
        "workspaceDirectory": "/Users/demo/app",
        "history": [
            { "message": { "role": "user", "content": [{ "type": "text", "text": "Explain this repo" }] } },
            { "message": {
                "role": "assistant",
                "content": "It is a Rust app.",
                "modelTitle": "qwen2.5-coder",
                "toolCalls": [{
                    "function": { "name": "readFile", "arguments": "{\"path\":\"Cargo.toml\"}" }
                }]
            } }
        ]
    })
}

#[test]
fn continue_dev_scan_imports_sessions_and_skips_index_files() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("sessions");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("continue-1.json"),
        serde_json::to_vec(&continue_session("continue-1", "Continue live test")).unwrap(),
    )
    .unwrap();
    // The store keeps an index file next to the sessions; it is not a session.
    fs::write(root.join("sessions.json"), b"[]").unwrap();

    let (_vault_dir, vault) = temp_vault();
    let scan = continue_dev::scan_root(&vault, &root);
    assert!(scan.errors.is_empty(), "errors: {:?}", scan.errors);
    assert_eq!(scan.conversations, 1);
    assert_eq!(scan.messages, 2);

    let conversations = conversation_platforms_and_sources(vault.db());
    assert_eq!(
        conversations,
        vec![(
            "continue_dev".to_string(),
            "desktop_watcher".to_string(),
            "continue-1".to_string()
        )]
    );

    let messages = messages_by_external_id(vault.db());
    assert!(messages["continue-1:msg-0"].contains("Explain this repo"));
    assert!(messages["continue-1:msg-1"].contains("**Tool call: readFile**"));

    let parents = parents_by_external_id(vault.db());
    assert_eq!(parents["continue-1:msg-0"], None);
    assert_eq!(
        parents["continue-1:msg-1"].as_deref(),
        Some("continue-1:msg-0")
    );

    let (title, workspace, model): (String, Option<String>, Option<String>) = vault
        .db()
        .with_connection(|conn| {
            Ok(conn.query_row(
                "SELECT title, workspace_path, model_slug FROM conversations",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?)
        })
        .unwrap();
    assert_eq!(title, "Continue live test");
    assert_eq!(workspace.as_deref(), Some("/Users/demo/app"));
    assert_eq!(model.as_deref(), Some("qwen2.5-coder"));

    let again = continue_dev::scan_root(&vault, &root);
    assert_eq!(again.conversations, 1);
    assert_eq!(vault.db().stats().unwrap().messages, 2);
}

// ---------------------------------------------------------------------------
// Cline / Roo Code / Kilo Code watcher adapter
// ---------------------------------------------------------------------------

/// Write one agent task under `<globalStorage>/<extension>/tasks/<id>/`.
fn write_cline_task(global_storage: &Path, extension: &str, task_id: &str) {
    let task = global_storage.join(extension).join("tasks").join(task_id);
    fs::create_dir_all(&task).unwrap();

    let history = serde_json::json!([
        { "role": "user", "content": [{ "type": "text", "text": "Add a changelog" }] },
        { "role": "assistant", "content": [
            { "type": "text", "text": "Reading the repo first." },
            { "type": "tool_use", "id": "t1", "name": "readFile", "input": { "path": "README.md" } }
        ] },
        { "role": "user", "content": [
            { "type": "text", "text": "Here is the screenshot" },
            {
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": "image/png",
                    "data": "aGVsbG8gc2NyZWVuc2hvdA=="
                }
            }
        ] }
    ]);
    fs::write(
        task.join("api_conversation_history.json"),
        serde_json::to_vec(&history).unwrap(),
    )
    .unwrap();

    let metadata = serde_json::json!({
        "model_usage": { "anthropic/claude-sonnet-4": { "tokensIn": 10 } },
        "environment_history": [{ "cwd": "/Users/demo/app" }]
    });
    fs::write(
        task.join("task_metadata.json"),
        serde_json::to_vec(&metadata).unwrap(),
    )
    .unwrap();
}

#[test]
fn vscode_agents_scan_detects_variants_and_stores_inline_images() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("globalStorage");
    write_cline_task(&root, "saoudrizwan.claude-dev", "1751234567890");
    write_cline_task(&root, "rooveterinaryinc.roo-cline", "1751234567891");
    write_cline_task(&root, "kilocode.kilo-code-nightly", "task-uuid-1");

    let (_vault_dir, vault) = temp_vault();
    let scan = vscode_agents::scan_root(&vault, &root);
    assert!(scan.errors.is_empty(), "errors: {:?}", scan.errors);
    assert_eq!(scan.conversations, 3);

    let conversations = conversation_platforms_and_sources(vault.db());
    let platforms: Vec<&str> = conversations
        .iter()
        .map(|(platform, _, _)| platform.as_str())
        .collect();
    assert_eq!(platforms, vec!["cline", "roo_code", "kilo_code"]);
    assert!(conversations
        .iter()
        .all(|(_, source, _)| source == "desktop_watcher"));

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages.len(), 9);
    assert!(messages["1751234567890:msg-1"].contains("**Tool call: readFile**"));

    let parents = parents_by_external_id(vault.db());
    assert_eq!(parents["1751234567890:msg-0"], None);
    assert_eq!(
        parents["1751234567890:msg-1"].as_deref(),
        Some("1751234567890:msg-0")
    );
    assert_eq!(
        parents["1751234567890:msg-2"].as_deref(),
        Some("1751234567890:msg-1")
    );

    let (title, workspace, model): (String, Option<String>, Option<String>) = vault
        .db()
        .with_connection(|conn| {
            Ok(conn.query_row(
                "SELECT title, workspace_path, model_slug FROM conversations
                 WHERE platform = 'cline'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?)
        })
        .unwrap();
    assert_eq!(title, "Add a changelog");
    assert_eq!(workspace.as_deref(), Some("/Users/demo/app"));
    assert_eq!(model.as_deref(), Some("anthropic/claude-sonnet-4"));

    let assets = asset_rows(vault.db());
    assert_eq!(assets.len(), 3);
    assert!(assets.iter().all(|asset| asset.2 == "completed"));
    assert!(assets[0].0.starts_with("assets/cline/"));
    let bytes = fs::read(vault.root().join(&assets[0].0)).unwrap();
    assert_eq!(bytes, b"hello screenshot");

    let again = vscode_agents::scan_root(&vault, &root);
    assert_eq!(again.conversations, 3);
    assert_eq!(vault.db().stats().unwrap().messages, 9);
}

#[test]
fn vscode_agents_falls_back_to_ui_messages_for_old_tasks() {
    let directory = tempfile::tempdir().expect("temp dir");
    let task = directory
        .path()
        .join("globalStorage/saoudrizwan.claude-dev/tasks/legacy");
    fs::create_dir_all(&task).unwrap();
    let ui_messages = serde_json::json!([
        { "ts": 1_751_234_567_000i64, "say": "text", "text": "Hello from old Cline" },
        { "ts": 1_751_234_568_000i64, "say": "user_feedback", "text": "And a follow-up" },
        { "ts": 1_751_234_569_000i64, "say": "api_req_started", "text": "{}" }
    ]);
    fs::write(
        task.join("ui_messages.json"),
        serde_json::to_vec(&ui_messages).unwrap(),
    )
    .unwrap();

    let (_vault_dir, vault) = temp_vault();
    let scan = vscode_agents::scan_root(&vault, &directory.path().join("globalStorage"));
    assert!(scan.errors.is_empty(), "errors: {:?}", scan.errors);
    assert_eq!(scan.conversations, 1);

    let roles = roles_by_external_id(vault.db());
    assert_eq!(roles["legacy:msg-0"], "assistant");
    assert_eq!(roles["legacy:msg-1"], "user");
    assert_eq!(vault.db().stats().unwrap().messages, 2);
}

// ---------------------------------------------------------------------------
// Claude Desktop watcher adapter
// ---------------------------------------------------------------------------

#[test]
fn claude_desktop_fixture_imports_sessions_and_ignores_audit_logs() {
    let (_directory, vault) = temp_vault();
    let root = fixture_root("claude_desktop");
    let scan = claude_desktop::scan_root(&vault, &root);

    assert!(scan.errors.is_empty(), "errors: {:?}", scan.errors);
    assert_eq!(scan.conversations, 1);
    assert_eq!(scan.messages, 3);

    let conversations = conversation_platforms_and_sources(vault.db());
    assert_eq!(
        conversations,
        vec![(
            "claude".to_string(),
            "desktop_watcher".to_string(),
            "claude-desktop:cli-session-1".to_string()
        )]
    );
    assert_eq!(
        conversation_title(vault.db(), "claude-desktop:cli-session-1"),
        "Desktop Launch Plan"
    );
    assert_eq!(
        conversation_metadata(vault.db(), "claude-desktop:cli-session-1")["origin"],
        "claude_desktop"
    );

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages.len(), 3);
    assert!(messages["du-1"].contains("Create a launch checklist"));
    assert!(messages["da-1"].contains("Here is the checklist."));
    assert!(messages["da-1"].contains("**Tool call: Write**"));
    assert!(messages["da-1"].contains("\"path\": \"plan.md\""));
    assert!(messages["dt-1"].contains("File written"));
    assert_eq!(
        thinking_for(vault.db(), "da-1").as_deref(),
        Some("Outline the steps.")
    );
    assert!(!messages.values().any(|text| text.contains("audit noise")));

    let roles = roles_by_external_id(vault.db());
    assert_eq!(roles["du-1"], "user");
    assert_eq!(roles["da-1"], "assistant");
    assert_eq!(roles["dt-1"], "tool");

    let parents = parents_by_external_id(vault.db());
    assert_eq!(parents["du-1"], None);
    assert_eq!(parents["da-1"].as_deref(), Some("du-1"));
    assert_eq!(parents["dt-1"].as_deref(), Some("da-1"));

    let workspace: Option<String> = vault
        .db()
        .with_connection(|conn| {
            Ok(conn.query_row(
                "SELECT workspace_path FROM conversations WHERE external_id = 'claude-desktop:cli-session-1'",
                [],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(workspace.as_deref(), Some("/Users/demo/DesktopProject"));

    let again = claude_desktop::scan_root(&vault, &root);
    assert_eq!(again.conversations, 1);
    let stats = vault.db().stats().unwrap();
    assert_eq!(stats.conversations, 1);
    assert_eq!(stats.messages, 3);
}

#[test]
fn claude_desktop_reads_claude_code_sessions_and_namespaces_subagents() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("Claude");
    let session = root
        .join("claude-code-sessions")
        .join("account")
        .join("session-9");
    let project = session.join(".claude/projects/-Users-demo-app");
    fs::create_dir_all(project.join("subagents")).unwrap();

    let write_log = |path: &Path, uuid: &str, text: &str| {
        let line = serde_json::json!({
            "type": "user",
            "uuid": uuid,
            "timestamp": "2025-07-01T12:00:00Z",
            "cwd": "/Users/demo/app",
            "message": { "role": "user", "content": text }
        });
        fs::write(path, format!("{}\n", serde_json::to_string(&line).unwrap())).unwrap();
    };
    write_log(
        &project.join("code-live.jsonl"),
        "main-1",
        "Main desktop session",
    );
    write_log(
        &project.join("subagents/research.jsonl"),
        "sub-1",
        "Subagent desktop session",
    );
    // A stray JSONL outside the session storage directories must be ignored.
    fs::write(root.join("other.jsonl"), "{}\n").unwrap();

    let (_vault_dir, vault) = temp_vault();
    let scan = claude_desktop::scan_root(&vault, &root);
    assert!(scan.errors.is_empty(), "errors: {:?}", scan.errors);
    assert_eq!(scan.conversations, 2);
    assert_eq!(scan.messages, 2);

    let conversations = conversation_platforms_and_sources(vault.db());
    let ids: Vec<&str> = conversations.iter().map(|(_, _, id)| id.as_str()).collect();
    assert!(ids.contains(&"claude-desktop:code-live"), "ids: {ids:?}");
    assert!(
        ids.iter()
            .any(|id| id.starts_with("claude-desktop:") && id.ends_with("subagents/research.jsonl")),
        "ids: {ids:?}"
    );
    assert!(conversations
        .iter()
        .all(|(platform, source, _)| platform == "claude" && source == "desktop_watcher"));

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages["main-1"], "Main desktop session");
    assert_eq!(messages["sub-1"], "Subagent desktop session");
}

#[test]
fn claude_desktop_isolates_malformed_files() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("Claude");
    let logs = root
        .join("local-agent-mode-sessions")
        .join("session-bad")
        .join(".claude/projects/project");
    fs::create_dir_all(&logs).unwrap();
    fs::write(logs.join("broken.jsonl"), "not-json\n{}\n").unwrap();
    fs::write(
        logs.join("good.jsonl"),
        "{\"type\":\"user\",\"uuid\":\"good-1\",\"timestamp\":\"2025-07-01T12:00:00Z\",\"message\":{\"role\":\"user\",\"content\":\"Still imported\"}}\n",
    )
    .unwrap();

    let (_vault_dir, vault) = temp_vault();
    let scan = claude_desktop::scan_root(&vault, &root);
    assert_eq!(scan.conversations, 1);
    assert_eq!(scan.errors.len(), 1, "errors: {:?}", scan.errors);
    assert_eq!(vault.db().stats().unwrap().messages, 1);
}

// ---------------------------------------------------------------------------
// ChatGPT Desktop watcher adapter
// ---------------------------------------------------------------------------

#[test]
fn chatgpt_desktop_fixture_imports_plaintext_profiles_and_flat_messages() {
    let (_directory, vault) = temp_vault();
    let root = fixture_root("chatgpt_desktop");
    let scan = chatgpt_desktop::scan_root(&vault, &root);

    assert!(scan.errors.is_empty(), "errors: {:?}", scan.errors);
    assert_eq!(scan.conversations, 2);
    assert_eq!(scan.messages, 5);

    let conversations = conversation_platforms_and_sources(vault.db());
    assert_eq!(
        conversations,
        vec![
            (
                "chatgpt".to_string(),
                "desktop_watcher".to_string(),
                "desktop-conv-1".to_string()
            ),
            (
                "chatgpt".to_string(),
                "desktop_watcher".to_string(),
                "desktop-flat-1".to_string()
            ),
        ]
    );
    assert_eq!(
        conversation_title(vault.db(), "desktop-conv-1"),
        "Desktop Architecture"
    );
    assert_eq!(
        conversation_title(vault.db(), "desktop-flat-1"),
        "Flat Desktop Chat"
    );
    for external_id in ["desktop-conv-1", "desktop-flat-1"] {
        let metadata = conversation_metadata(vault.db(), external_id);
        assert_eq!(
            metadata["origin"], "chatgpt_desktop",
            "metadata: {metadata}"
        );
    }

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages.len(), 5);
    assert_eq!(messages["m1"], "Design a sync strategy");
    assert_eq!(messages["m2"], "Use a local queue.");
    assert_eq!(messages["m3"], "Branch alternative answer.");
    assert_eq!(messages["fm1"], "Flat question");
    assert_eq!(messages["fm2"], "Flat answer");

    let roles = roles_by_external_id(vault.db());
    assert_eq!(roles["m1"], "user");
    assert_eq!(roles["m2"], "assistant");
    assert_eq!(roles["m3"], "assistant");
    assert_eq!(roles["fm1"], "user");
    assert_eq!(roles["fm2"], "assistant");

    let parents = parents_by_external_id(vault.db());
    assert_eq!(parents["m1"], None);
    assert_eq!(parents["m2"].as_deref(), Some("m1"));
    // The regenerated answer is a sibling branch, not a linear append.
    assert_eq!(parents["m3"].as_deref(), Some("m1"));
    assert_eq!(parents["fm1"], None);
    assert_eq!(parents["fm2"].as_deref(), Some("fm1"));

    let again = chatgpt_desktop::scan_root(&vault, &root);
    assert_eq!(again.conversations, 2);
    let stats = vault.db().stats().unwrap();
    assert_eq!(stats.conversations, 2);
    assert_eq!(stats.messages, 5);
}

#[test]
fn chatgpt_desktop_detects_only_conversation_files_within_profiles() {
    let root = Path::new("/tmp/chatgpt");
    assert!(chatgpt_desktop::is_relevant(
        root,
        &root.join("conversations-abc/conv.json")
    ));
    assert!(chatgpt_desktop::is_relevant(
        root,
        &root.join("conversations-v2-abc/conv.data")
    ));
    assert!(!chatgpt_desktop::is_relevant(
        root,
        &root.join("conversations-abc/notes.txt")
    ));
    assert!(!chatgpt_desktop::is_relevant(
        root,
        &root.join("other/conv.json")
    ));
}

fn seal_chatgpt_fixture(plaintext: &[u8], key: &[u8; 32], nonce: [u8; 12]) -> Vec<u8> {
    use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
    let unbound = UnboundKey::new(&AES_256_GCM, key).unwrap();
    let sealing = LessSafeKey::new(unbound);
    let mut in_out = plaintext.to_vec();
    let nonce_value = Nonce::assume_unique_for_key(nonce);
    sealing
        .seal_in_place_append_tag(nonce_value, Aad::empty(), &mut in_out)
        .unwrap();
    let mut sealed = nonce.to_vec();
    sealed.extend_from_slice(&in_out);
    sealed
}

#[test]
fn chatgpt_desktop_decrypts_v2_v3_profiles_with_supplied_key() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("com.openai.chat");
    let key = [17u8; 32];
    let plaintext = br#"{
      "id": "encrypted-conv-1",
      "title": "Encrypted Desktop Chat",
      "mapping": {
        "n1": {
          "id": "n1", "parent": null,
          "message": {
            "id": "e1", "author": { "role": "user" }, "create_time": 1750000000.0,
            "content": { "content_type": "text", "parts": ["Secret local question"] }
          }
        },
        "n2": {
          "id": "n2", "parent": "n1",
          "message": {
            "id": "e2", "author": { "role": "assistant" }, "create_time": 1750000001.0,
            "content": { "content_type": "text", "parts": ["Secret local answer"] }
          }
        }
      }
    }"#;
    for (profile, suffix) in [
        ("conversations-v2-abc", "v2"),
        ("conversations-v3-abc", "v3"),
    ] {
        let dir = root.join(profile);
        fs::create_dir_all(&dir).unwrap();
        let body = String::from_utf8(plaintext.to_vec())
            .unwrap()
            .replace("encrypted-conv-1", &format!("encrypted-conv-{suffix}"))
            .replace("\"e1\"", &format!("\"e1-{suffix}\""))
            .replace("\"e2\"", &format!("\"e2-{suffix}\""));
        let sealed = seal_chatgpt_fixture(body.as_bytes(), &key, [4u8; 12]);
        fs::write(dir.join(format!("{profile}.data")), sealed).unwrap();
    }

    let (_vault_dir, vault) = temp_vault();
    // Without a key the encrypted files are skipped with actionable guidance.
    let missing = chatgpt_desktop::scan_root_with_key(&vault, &root, None);
    assert_eq!(missing.conversations, 0);
    assert_eq!(missing.messages, 0);
    assert_eq!(missing.errors.len(), 1, "errors: {:?}", missing.errors);
    assert!(missing.errors[0].contains("CHATGPT_ENCRYPTION_KEY"));
    assert!(missing.errors[0].contains("encrypted"));

    // A wrong key reports decryption failures and ingests nothing.
    let wrong_key = [99u8; 32];
    let wrong = chatgpt_desktop::scan_root_with_key(&vault, &root, Some(&wrong_key));
    assert_eq!(wrong.conversations, 0);
    assert_eq!(wrong.messages, 0);
    assert_eq!(wrong.errors.len(), 2, "errors: {:?}", wrong.errors);
    assert!(wrong.errors.iter().all(|error| error.contains("decrypt")));

    let scan = chatgpt_desktop::scan_root_with_key(&vault, &root, Some(&key));
    assert!(scan.errors.is_empty(), "errors: {:?}", scan.errors);
    assert_eq!(scan.conversations, 2);
    assert_eq!(scan.messages, 4);
    let conversations = conversation_platforms_and_sources(vault.db());
    assert!(conversations
        .iter()
        .all(|(platform, source, _)| { platform == "chatgpt" && source == "desktop_watcher" }));
    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages["e1-v2"], "Secret local question");
    assert_eq!(messages["e2-v2"], "Secret local answer");
    assert_eq!(messages["e1-v3"], "Secret local question");
    assert_eq!(messages["e2-v3"], "Secret local answer");

    // Re-ingesting with a new vault instance is idempotent.
    let (_second_dir, second_vault) = temp_vault();
    let again = chatgpt_desktop::scan_root_with_key(&second_vault, &root, Some(&key));
    assert_eq!(again.conversations, 2);
    let stats = second_vault.db().stats().unwrap();
    assert_eq!(stats.conversations, 2);
    assert_eq!(stats.messages, 4);
}

#[test]
fn chatgpt_desktop_rejects_encrypted_garbage_and_non_profile_files() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("com.openai.chat");
    let encrypted = root.join("conversations-v2-abc");
    fs::create_dir_all(&encrypted).unwrap();
    fs::write(encrypted.join("short.data"), [1u8; 8]).unwrap();

    let key = [1u8; 32];
    let (_vault_dir, vault) = temp_vault();
    let scan = chatgpt_desktop::scan_root_with_key(&vault, &root, Some(&key));
    assert_eq!(scan.conversations, 0);
    assert_eq!(scan.errors.len(), 1, "errors: {:?}", scan.errors);
    assert!(
        scan.errors[0].contains("too short"),
        "errors: {:?}",
        scan.errors
    );

    let stray = root.join("other/conversation.json");
    fs::create_dir_all(stray.parent().unwrap()).unwrap();
    fs::write(&stray, "{}").unwrap();
    assert!(!chatgpt_desktop::is_relevant(&root, &stray));
    let (_plain_dir, plain_vault) = temp_vault();
    let plain = chatgpt_desktop::ingest_file(&plain_vault, &root, &stray);
    assert!(plain.is_err());
    assert_eq!(plain_vault.db().stats().unwrap().conversations, 0);
}

// ---------------------------------------------------------------------------
// Antigravity watcher adapter
// ---------------------------------------------------------------------------

fn write_antigravity_summaries(root: &Path) {
    let conn = rusqlite::Connection::open(root.join("conversation_summaries.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE conversation_summaries (
            conversation_id TEXT PRIMARY KEY,
            title TEXT NOT NULL DEFAULT '',
            parent_conversation_id TEXT NOT NULL DEFAULT '',
            agent_name TEXT NOT NULL DEFAULT '',
            workspace_uris TEXT NOT NULL DEFAULT '',
            last_modified_time TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT ''
        );",
    )
    .unwrap();
    let workspace = r#"["file:///Users/demo/My%20Project"]"#;
    conn.execute(
        "INSERT INTO conversation_summaries
         (conversation_id, title, parent_conversation_id, agent_name, workspace_uris, last_modified_time, status)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            "parent-1",
            "Parent Project",
            "",
            "",
            workspace,
            "2026-11-23 10:31:36.195188+00:00",
            "CASCADE_RUN_STATUS_IDLE",
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries
         (conversation_id, title, parent_conversation_id, agent_name, workspace_uris, last_modified_time, status)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            "child-1",
            "",
            "parent-1",
            "research",
            workspace,
            "2026-11-23 10:32:00.000000+00:00",
            "CASCADE_RUN_STATUS_IDLE",
        ],
    )
    .unwrap();
}

fn write_antigravity_transcript(root: &Path, conversation_id: &str, lines: &[String]) -> PathBuf {
    let logs = root
        .join("brain")
        .join(conversation_id)
        .join(".system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    let path = logs.join("transcript.jsonl");
    fs::write(&path, lines.join("\n")).unwrap();
    path
}

#[test]
fn antigravity_transcript_imports_metadata_tools_media_and_rewind_branches() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("antigravity");
    fs::create_dir_all(&root).unwrap();
    write_antigravity_summaries(&root);

    let generated = root.join("generated.png");
    fs::write(&generated, b"antigravity-image-bytes").unwrap();
    let media_line = serde_json::json!({
        "step_index": 3,
        "source": "MODEL",
        "type": "GENERIC",
        "status": "DONE",
        "created_at": "2026-11-23T10:15:08Z",
        "content": "Generated an image.",
        "media": [
            { "mime_type": "image/png", "uri": format!("file://{}", generated.display()) },
            { "mime_type": "image/jpeg", "uri": "file:///does/not/exist.jpg" }
        ]
    });
    let lines: Vec<String> = vec![
        serde_json::json!({
            "step_index": 0,
            "source": "SYSTEM",
            "type": "SYSTEM_MESSAGE",
            "status": "DONE",
            "created_at": "2026-11-23T10:14:59Z",
            "content": "The following is a <SYSTEM_MESSAGE> not actually sent by the user. It is provided by the system as important information to pay attention to.\n\n<SYSTEM_MESSAGE>\n[Message] hello\n</SYSTEM_MESSAGE>"
        })
        .to_string(),
        serde_json::json!({
            "step_index": 1,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": "2026-11-23T10:14:59Z",
            "content": "<USER_REQUEST>\nCheck the codebase.\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-11-23T13:14:59+03:00.\n</ADDITIONAL_METADATA>"
        })
        .to_string(),
        serde_json::json!({
            "step_index": 2,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "model": "gemini-4",
            "created_at": "2026-11-23T10:15:00Z",
            "content": "I will inspect the repo.",
            "thinking": "Look at src.",
            "tool_calls": [
                { "name": "view_file", "args": { "Path": "\"src/main.rs\"" } },
                { "name": "noop" }
            ]
        })
        .to_string(),
        serde_json::to_string(&media_line).unwrap(),
        serde_json::json!({
            "step_index": 4,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": "2026-11-23T10:16:00Z",
            "content": "Try another branch"
        })
        .to_string(),
        serde_json::json!({
            "step_index": 5,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-11-23T10:16:01Z",
            "content": "Original step five"
        })
        .to_string(),
        serde_json::json!({
            "step_index": 6,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": "2026-11-23T10:16:02Z",
            "content": "Original follow-up"
        })
        .to_string(),
        // The user rewound the chat; the replacement branch restarts at step 5
        // and is appended after the original steps 5-6.
        serde_json::json!({
            "step_index": 5,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-11-23T10:17:00Z",
            "content": "Rewound step five"
        })
        .to_string(),
        serde_json::json!({
            "step_index": 6,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": "2026-11-23T10:17:01Z",
            "content": "Rewound follow-up"
        })
        .to_string(),
        serde_json::json!({
            "step_index": 7,
            "source": "SYSTEM",
            "type": "ERROR_MESSAGE",
            "status": "DONE",
            "created_at": "2026-11-23T10:17:02Z",
            "error": "API error (attempt 1): unexpected EOF"
        })
        .to_string(),
        "this line is not json".to_string(),
        String::new(),
    ];
    let transcript = write_antigravity_transcript(&root, "parent-1", &lines);
    // The expanded duplicate transcript must not be ingested twice.
    fs::write(
        transcript.with_file_name("transcript_full.jsonl"),
        serde_json::json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "content": "duplicate full transcript entry"
        })
        .to_string(),
    )
    .unwrap();

    let child_lines = vec![
        serde_json::json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": "2026-11-23T10:32:00Z",
            "content": "Research this"
        })
        .to_string(),
        serde_json::json!({
            "step_index": 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-11-23T10:32:01Z",
            "content": "Research done."
        })
        .to_string(),
    ];
    write_antigravity_transcript(&root, "child-1", &child_lines);

    let (_vault_dir, vault) = temp_vault();
    let scan = antigravity::scan_root(&vault, &root);
    assert!(scan.errors.is_empty(), "errors: {:?}", scan.errors);
    assert_eq!(scan.conversations, 2);
    assert_eq!(scan.messages, 12);

    let conversations = conversation_platforms_and_sources(vault.db());
    assert_eq!(
        conversations,
        vec![
            (
                "gemini".to_string(),
                "desktop_watcher".to_string(),
                "antigravity:child-1".to_string()
            ),
            (
                "gemini".to_string(),
                "desktop_watcher".to_string(),
                "antigravity:parent-1".to_string()
            ),
        ]
    );
    assert_eq!(
        conversation_title(vault.db(), "antigravity:parent-1"),
        "Parent Project"
    );
    // A child subagent with an empty summary title uses its first user prompt.
    assert_eq!(
        conversation_title(vault.db(), "antigravity:child-1"),
        "Research this"
    );

    let parent_meta = conversation_metadata(vault.db(), "antigravity:parent-1");
    assert_eq!(parent_meta["origin"], "antigravity");
    assert_eq!(parent_meta["conversation_id"], "parent-1");
    assert_eq!(parent_meta["summary_status"], "CASCADE_RUN_STATUS_IDLE");
    assert_eq!(
        parent_meta["workspace_uris"][0],
        "file:///Users/demo/My%20Project"
    );

    let child_meta = conversation_metadata(vault.db(), "antigravity:child-1");
    assert_eq!(child_meta["origin"], "antigravity");
    assert_eq!(child_meta["agent_name"], "research");
    assert_eq!(child_meta["parent_conversation_id"], "parent-1");

    let (workspace, model): (Option<String>, Option<String>) = vault
        .db()
        .with_connection(|conn| {
            Ok(conn.query_row(
                "SELECT workspace_path, model_slug FROM conversations
                 WHERE external_id = 'antigravity:parent-1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!(workspace.as_deref(), Some("/Users/demo/My Project"));
    assert_eq!(model.as_deref(), Some("gemini-4"));

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages.len(), 12);
    let system = &messages["antigravity:parent-1:step-0"];
    assert!(system.contains("[Message] hello"), "system: {system}");
    assert!(!system.contains("not actually sent by the user"));

    let user = &messages["antigravity:parent-1:step-1"];
    assert_eq!(user, "Check the codebase.");
    assert!(!user.contains("<ADDITIONAL_METADATA>"));
    assert!(!user.contains("<USER_REQUEST>"));

    let planner = &messages["antigravity:parent-1:step-2"];
    assert!(planner.contains("I will inspect the repo."));
    assert!(planner.contains("**Tool call: view_file**"));
    assert!(planner.contains("\"Path\": \"src/main.rs\""));
    assert!(planner.contains("**Tool call: noop**"));
    assert!(planner.contains("{}"));
    assert_eq!(
        thinking_for(vault.db(), "antigravity:parent-1:step-2").as_deref(),
        Some("Look at src.")
    );
    assert_eq!(
        messages["antigravity:parent-1:step-3"],
        "Generated an image."
    );
    assert!(!messages
        .values()
        .any(|text| text.contains("duplicate full transcript entry")));
    assert!(!messages
        .values()
        .any(|text| text.contains("<SYSTEM_MESSAGE>")));

    let roles = roles_by_external_id(vault.db());
    assert_eq!(roles["antigravity:parent-1:step-0"], "system");
    assert_eq!(roles["antigravity:parent-1:step-1"], "user");
    assert_eq!(roles["antigravity:parent-1:step-2"], "assistant");
    assert_eq!(roles["antigravity:parent-1:step-3"], "assistant");
    assert_eq!(roles["antigravity:parent-1:step-7"], "system");
    assert_eq!(
        messages["antigravity:parent-1:step-7"],
        "API error (attempt 1): unexpected EOF"
    );

    let parents = parents_by_external_id(vault.db());
    assert_eq!(parents["antigravity:parent-1:step-0"], None);
    assert_eq!(
        parents["antigravity:parent-1:step-1"].as_deref(),
        Some("antigravity:parent-1:step-0")
    );
    assert_eq!(
        parents["antigravity:parent-1:step-6"].as_deref(),
        Some("antigravity:parent-1:step-5")
    );
    // The rewound branch forks from step 4 while the original step 5 stays
    // attached to step 4 as well.
    assert_eq!(
        parents["antigravity:parent-1:step-5"].as_deref(),
        Some("antigravity:parent-1:step-4")
    );
    assert_eq!(
        messages["antigravity:parent-1:step-5-2"],
        "Rewound step five"
    );
    assert_eq!(
        parents["antigravity:parent-1:step-5-2"].as_deref(),
        Some("antigravity:parent-1:step-4")
    );
    assert_eq!(
        parents["antigravity:parent-1:step-6-2"].as_deref(),
        Some("antigravity:parent-1:step-5-2")
    );
    assert_eq!(
        parents["antigravity:parent-1:step-7"].as_deref(),
        Some("antigravity:parent-1:step-6-2")
    );
    assert_eq!(roles["antigravity:parent-1:step-5-2"], "assistant");

    let assets = asset_rows(vault.db());
    assert_eq!(assets.len(), 1, "assets: {assets:?}");
    assert_eq!(assets[0].2, "completed");
    assert_eq!(
        fs::read(vault.root().join(&assets[0].0)).unwrap(),
        b"antigravity-image-bytes"
    );
    let mime: String = vault
        .db()
        .with_connection(|conn| {
            Ok(conn.query_row("SELECT mime_type FROM assets", [], |row| row.get(0))?)
        })
        .unwrap();
    assert_eq!(mime, "image/png");

    let again = antigravity::scan_root(&vault, &root);
    assert_eq!(again.conversations, 2);
    let stats = vault.db().stats().unwrap();
    assert_eq!(stats.conversations, 2);
    assert_eq!(stats.messages, 12);
    assert_eq!(stats.assets, 1);
}

#[test]
fn antigravity_child_title_falls_back_to_parent_and_agent() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("antigravity");
    fs::create_dir_all(&root).unwrap();
    write_antigravity_summaries(&root);
    let child_lines = vec![serde_json::json!({
        "step_index": 0,
        "source": "SYSTEM",
        "type": "SYSTEM_MESSAGE",
        "status": "DONE",
        "created_at": "2026-11-23T10:32:00Z",
        "content": "Background maintenance"
    })
    .to_string()];
    write_antigravity_transcript(&root, "child-1", &child_lines);

    let (_vault_dir, vault) = temp_vault();
    let scan = antigravity::scan_root(&vault, &root);
    assert!(scan.errors.is_empty(), "errors: {:?}", scan.errors);
    assert_eq!(scan.conversations, 1);
    assert_eq!(
        conversation_title(vault.db(), "antigravity:child-1"),
        "Parent Project (research)"
    );
}

#[test]
fn antigravity_uses_transcript_full_only_when_transcript_is_missing() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("antigravity");
    let logs = root
        .join("brain")
        .join("full-only")
        .join(".system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    let line = serde_json::json!({
        "step_index": 1,
        "source": "USER_EXPLICIT",
        "type": "USER_INPUT",
        "created_at": "2026-11-23T10:00:00Z",
        "content": "Only the expanded transcript exists"
    });
    fs::write(logs.join("transcript_full.jsonl"), format!("{line}\n")).unwrap();

    let (_vault_dir, vault) = temp_vault();
    let scan = antigravity::scan_root(&vault, &root);
    assert!(scan.errors.is_empty(), "errors: {:?}", scan.errors);
    assert_eq!(scan.conversations, 1);
    let messages = messages_by_external_id(vault.db());
    assert_eq!(
        messages["antigravity:full-only:step-1"],
        "Only the expanded transcript exists"
    );
    assert_eq!(
        conversation_title(vault.db(), "antigravity:full-only"),
        "Only the expanded transcript exists"
    );
}

// ---------------------------------------------------------------------------
// Gemini Desktop detector
// ---------------------------------------------------------------------------

#[test]
fn gemini_desktop_reports_encrypted_cache_without_ingesting() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("com.google.GeminiMacOS");
    let user = root.join("Gemini/user1");
    fs::create_dir_all(&user).unwrap();
    let store = user.join("ChatInfo2.store");
    fs::write(&store, b"encrypted-cache").unwrap();
    fs::write(user.join("ChatInfo2.store-wal"), b"wal").unwrap();

    assert!(!gemini_desktop::is_relevant(&root, &store));

    let (_vault_dir, vault) = temp_vault();
    let scan = gemini_desktop::scan_root(&vault, &root);
    assert_eq!(scan.conversations, 0);
    assert_eq!(scan.messages, 0);
    assert_eq!(scan.errors.len(), 1, "errors: {:?}", scan.errors);
    let error = &scan.errors[0];
    assert!(error.contains("ChatInfo2.store"), "error: {error}");
    assert!(error.contains("/Applications/Gemini.app"), "error: {error}");
    assert!(error.contains("encrypted"), "error: {error}");

    assert_eq!(
        gemini_desktop::ingest_file(&vault, &root, &store).unwrap(),
        (0, 0)
    );
    assert_eq!(vault.db().stats().unwrap().conversations, 0);
    assert_eq!(vault.db().stats().unwrap().messages, 0);
}

// ---------------------------------------------------------------------------
// Real notify watcher manager
// ---------------------------------------------------------------------------

#[test]
fn watcher_manager_scans_on_start_and_picks_up_new_files() {
    let directory = tempfile::tempdir().expect("temp dir");
    let opencode_root = directory.path().join("opencode");
    let claude_root = directory.path().join("claude/projects");
    let codex_root = directory.path().join("codex/sessions");
    let continue_root = directory.path().join("continue/sessions");
    let vscode_root = directory.path().join("Code/User/globalStorage");
    copy_dir(&fixture_root("opencode"), &opencode_root);
    copy_dir(&fixture_root("codex/sessions"), &codex_root);
    fs::create_dir_all(&claude_root).unwrap();
    fs::create_dir_all(&continue_root).unwrap();
    fs::create_dir_all(&vscode_root).unwrap();

    fs::write(
        continue_root.join("continue-live.json"),
        serde_json::to_vec(&continue_session("continue-live", "Live Continue session")).unwrap(),
    )
    .unwrap();
    write_cline_task(&vscode_root, "saoudrizwan.claude-dev", "1751234567890");

    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let handle = VaultHandle::new();
    handle.replace(vault).expect("install vault");

    let roots = || {
        WatcherRoots::custom(Some(opencode_root.clone()), Some(claude_root.clone()))
            .with_codex(Some(codex_root.clone()))
            .with_continue_dev(Some(continue_root.clone()))
            .with_vscode_agents(vec![vscode_root.clone()])
    };

    let manager = WatcherManager::start(handle.clone(), roots());

    let initial = wait_for(Duration::from_secs(8), || {
        handle
            .with_vault(|vault| Ok(vault.db().stats()?.conversations >= 5))
            .unwrap_or(false)
    });
    if !initial {
        let probe = WatcherManager::start(handle.clone(), roots());
        let status = WatcherStatusReport {
            watchers: probe.status(),
            error: None,
        };
        panic!(
            "initial watcher scan did not finish: {}",
            summarize_status(&status)
        );
    }

    // Workers flip `running` on their first tick; give the last one a moment.
    let all_running = wait_for(Duration::from_secs(5), || {
        manager
            .status()
            .iter()
            .filter(|watcher| watcher.root.is_some())
            .all(|watcher| watcher.running)
    });
    let status = manager.status();
    assert_eq!(status.len(), WATCHER_ADAPTERS);
    assert!(
        all_running,
        "watchers did not report running: {}",
        summarize_status(&WatcherStatusReport {
            watchers: status.clone(),
            error: None,
        })
    );

    // Add a brand-new Claude Code session while the watcher is live.
    let project = claude_root.join("-Users-demo-app");
    fs::create_dir_all(&project).unwrap();
    let session = serde_json::json!({
        "type": "user",
        "uuid": "live-1",
        "timestamp": "2024-06-01T10:00:00Z",
        "message": { "role": "user", "content": "Written after watcher start" }
    });
    fs::write(project.join("live.jsonl"), format!("{session}\n")).unwrap();

    let picked_up = wait_for(Duration::from_secs(8), || {
        handle
            .with_vault(|vault| Ok(vault.db().stats()?.conversations >= 6))
            .unwrap_or(false)
    });
    if !picked_up {
        let status = WatcherStatusReport {
            watchers: manager.status(),
            error: None,
        };
        let conversations = handle
            .with_vault(|vault| Ok(conversation_platforms_and_sources(vault.db())))
            .unwrap();
        panic!(
            "live JSONL session was not ingested: {} conversations={conversations:?}",
            summarize_status(&status)
        );
    }

    // Appending to an OpenCode part must re-ingest the existing session
    // idempotently without creating a duplicate conversation.
    let part = opencode_root.join("storage/part/msg_01_user/prt_01.json");
    let updated = serde_json::json!({
        "id": "prt_01",
        "messageID": "msg_01_user",
        "sessionID": "ses_01",
        "type": "text",
        "text": "The login button throws a 500 error. Updated live."
    });
    fs::write(&part, serde_json::to_vec(&updated).unwrap()).unwrap();

    let updated_seen = wait_for(Duration::from_secs(8), || {
        handle
            .with_vault(|vault| {
                let content: Option<String> = vault.db().with_connection(|conn| {
                    Ok(conn
                        .query_row(
                            "SELECT content_markdown FROM messages WHERE external_message_id = 'msg_01_user' AND conversation_id IN (SELECT id FROM conversations WHERE external_id = 'ses_01')",
                            [],
                            |row| row.get(0),
                        )
                        .ok())
                })?;
                Ok(content
                    .as_deref()
                    .is_some_and(|text| text.contains("Updated live")))
            })
            .unwrap_or(false)
    });
    assert!(
        updated_seen,
        "live OpenCode session update was not ingested"
    );

    let stats = handle.with_vault(|vault| vault.db().stats()).unwrap();
    assert_eq!(stats.conversations, 6);
    assert_eq!(stats.assets, 3);

    manager.stop();

    let stopped = handle.with_vault(|vault| vault.db().stats()).unwrap();
    assert_eq!(stopped.conversations, 6);
}

#[test]
fn watcher_manager_reports_missing_roots_and_stops_cleanly() {
    let directory = tempfile::tempdir().expect("temp dir");
    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let handle = VaultHandle::new();
    handle.replace(vault).expect("install vault");

    let manager = WatcherManager::start(
        handle,
        WatcherRoots::custom(Some(directory.path().join("missing-opencode")), None),
    );
    let status = manager.status();
    assert_eq!(status.len(), WATCHER_ADAPTERS);
    assert!(status
        .iter()
        .all(|watcher| !watcher.running && watcher.last_error.is_some()));
    manager.stop();
}

#[test]
fn watcher_manager_picks_up_new_desktop_app_sessions_live() {
    let directory = tempfile::tempdir().expect("temp dir");
    let claude_root = directory.path().join("Claude");
    let chatgpt_root = directory.path().join("com.openai.chat");
    let gemini_root = directory.path().join("com.google.GeminiMacOS");
    let antigravity_root = directory.path().join("antigravity");
    copy_dir(&fixture_root("claude_desktop"), &claude_root);
    copy_dir(&fixture_root("chatgpt_desktop"), &chatgpt_root);

    let initial_antigravity = vec![serde_json::json!({
        "step_index": 0,
        "source": "USER_EXPLICIT",
        "type": "USER_INPUT",
        "created_at": "2026-11-23T10:00:00Z",
        "content": "Initial Antigravity prompt"
    })
    .to_string()];
    write_antigravity_transcript(&antigravity_root, "initial-1", &initial_antigravity);

    let gemini_user = gemini_root.join("Gemini/user1");
    fs::create_dir_all(&gemini_user).unwrap();
    fs::write(gemini_user.join("ChatInfo2.store"), b"encrypted-cache").unwrap();

    let vault = Vault::create(directory.path().join("vault")).expect("create vault");
    let handle = VaultHandle::new();
    handle.replace(vault).expect("install vault");
    let roots = WatcherRoots::custom(None, None)
        .with_claude_desktop(Some(claude_root.clone()))
        .with_chatgpt_desktop(Some(chatgpt_root.clone()))
        .with_gemini_desktop(Some(gemini_root.clone()))
        .with_antigravity(Some(antigravity_root.clone()));

    let manager = WatcherManager::start(handle.clone(), roots);

    let initial = wait_for(Duration::from_secs(10), || {
        handle
            .with_vault(|vault| Ok(vault.db().stats()?.conversations >= 4))
            .unwrap_or(false)
    });
    if !initial {
        let status = WatcherStatusReport {
            watchers: manager.status(),
            error: None,
        };
        panic!(
            "initial desktop scan did not finish: {}",
            summarize_status(&status)
        );
    }

    // Gemini Desktop's encrypted cache must surface as a persistent warning
    // rather than being silently ignored or crashing the watcher.
    let gemini_warned = wait_for(Duration::from_secs(5), || {
        manager.status().iter().any(|watcher| {
            watcher.adapter == "gemini_desktop"
                && watcher.running
                && watcher
                    .last_error
                    .as_deref()
                    .is_some_and(|error| error.contains("ChatInfo2.store"))
        })
    });
    assert!(gemini_warned, "status: {:?}", manager.status());

    // Write brand-new sessions for every desktop adapter while the app runs.
    let claude_session = claude_root.join(
        "local-agent-mode-sessions/live-folder/.claude/projects/-Users-demo-live/live-cli.jsonl",
    );
    fs::create_dir_all(claude_session.parent().unwrap()).unwrap();
    let claude_line = serde_json::json!({
        "type": "user",
        "uuid": "live-cd-1",
        "timestamp": "2025-07-02T12:00:00Z",
        "message": { "role": "user", "content": "Live Claude Desktop question" }
    });
    fs::write(&claude_session, format!("{claude_line}\n")).unwrap();

    let chatgpt_profile = chatgpt_root.join("conversations-live");
    fs::create_dir_all(&chatgpt_profile).unwrap();
    let chatgpt_value = serde_json::json!({
        "id": "desktop-live-1",
        "title": "Live ChatGPT Desktop",
        "mapping": {
            "n1": {
                "id": "n1",
                "parent": null,
                "message": {
                    "id": "u-live-1",
                    "author": { "role": "user" },
                    "create_time": 1750001000.0,
                    "content": { "content_type": "text", "parts": ["Live ChatGPT Desktop question"] }
                }
            }
        }
    });
    fs::write(
        chatgpt_profile.join("conv-live.json"),
        serde_json::to_vec(&chatgpt_value).unwrap(),
    )
    .unwrap();

    let live_antigravity = vec![serde_json::json!({
        "step_index": 0,
        "source": "USER_EXPLICIT",
        "type": "USER_INPUT",
        "created_at": "2026-11-23T10:01:00Z",
        "content": "Live Antigravity prompt"
    })
    .to_string()];
    write_antigravity_transcript(&antigravity_root, "live-1", &live_antigravity);

    let live_seen = wait_for(Duration::from_secs(10), || {
        handle
            .with_vault(|vault| Ok(vault.db().stats()?.conversations >= 7))
            .unwrap_or(false)
    });
    if !live_seen {
        let status = WatcherStatusReport {
            watchers: manager.status(),
            error: None,
        };
        let conversations = handle
            .with_vault(|vault| Ok(conversation_platforms_and_sources(vault.db())))
            .unwrap();
        panic!(
            "live desktop sessions were not ingested: {} conversations={conversations:?}",
            summarize_status(&status)
        );
    }

    let conversations = handle
        .with_vault(|vault| Ok(conversation_platforms_and_sources(vault.db())))
        .unwrap();
    let ids: Vec<&str> = conversations
        .iter()
        .map(|(_, _, external_id)| external_id.as_str())
        .collect();
    for expected in [
        "claude-desktop:cli-session-1",
        "claude-desktop:live-cli",
        "desktop-conv-1",
        "desktop-flat-1",
        "desktop-live-1",
        "antigravity:initial-1",
        "antigravity:live-1",
    ] {
        assert!(ids.contains(&expected), "missing {expected}: {ids:?}");
    }
    assert!(
        conversations
            .iter()
            .all(|(_, source, _)| source == "desktop_watcher"),
        "conversations: {conversations:?}"
    );

    let messages = handle
        .with_vault(|vault| Ok(messages_by_external_id(vault.db())))
        .unwrap();
    assert_eq!(messages["live-cd-1"], "Live Claude Desktop question");
    assert_eq!(messages["u-live-1"], "Live ChatGPT Desktop question");
    assert_eq!(
        messages["antigravity:live-1:step-0"],
        "Live Antigravity prompt"
    );
    assert!(manager.status().iter().any(|watcher| {
        watcher.adapter == "gemini_desktop"
            && watcher
                .last_error
                .as_deref()
                .is_some_and(|error| error.contains("ChatInfo2.store"))
    }));

    manager.stop();
}

// ---------------------------------------------------------------------------
// Bulk importers
// ---------------------------------------------------------------------------

fn assert_report_matches(report: &ImportReport, platform: &str) {
    assert_eq!(report.platform, platform);
    assert!(!report.source_path.is_empty());
}

#[test]
fn chatgpt_import_preserves_branches_multimodal_and_is_idempotent() {
    let (_directory, vault) = temp_vault();
    let root = fixture_root("chatgpt");

    let report = import_export(Platform::Chatgpt, &root, &vault).expect("import chatgpt");
    assert_report_matches(&report, "chatgpt");
    assert_eq!(report.conversations_seen, 1);
    assert_eq!(report.conversations_imported, 1);
    assert_eq!(report.created_conversations, 1);
    assert_eq!(report.messages_inserted, 4);
    assert_eq!(report.pending_assets, 1);
    assert_eq!(report.skipped, 0);
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages.len(), 4);
    assert!(messages["m-a1"].contains("Here is a cat."));
    assert!(messages["m-a2"].contains("fn main()"));
    assert_eq!(
        thinking_for(vault.db(), "m-a2").as_deref(),
        Some("The user wants a picture; offer code too.")
    );

    let parents = parents_by_external_id(vault.db());
    assert_eq!(parents["m-u1"], None);
    assert_eq!(parents["m-a1"].as_deref(), Some("m-u1"));
    assert_eq!(parents["m-a2"].as_deref(), Some("m-u1"));
    assert_eq!(parents["m-u2"].as_deref(), Some("m-a1"));

    let conversations = conversation_platforms_and_sources(vault.db());
    assert_eq!(
        conversations,
        vec![(
            "chatgpt".to_string(),
            "bulk_import".to_string(),
            "conv-chatgpt-1".to_string()
        )]
    );

    // The imported conversation has a pending asset pointer for the image,
    // which has no asset row until downloadable bytes are supplied.
    assert_eq!(report.pending_assets, 1);
    assert!(asset_rows(vault.db()).is_empty());

    let second = import_export(Platform::Chatgpt, &root, &vault).expect("re-import chatgpt");
    assert_eq!(second.created_conversations, 0);
    assert_eq!(second.messages_inserted, 0);
    assert_eq!(second.messages_updated, 0);
    assert_eq!(second.messages_unchanged, 4);
    assert_eq!(vault.db().stats().unwrap().conversations, 1);
}

#[test]
fn claude_import_stores_inline_attachment_and_handles_untitled_conversations() {
    let (_directory, vault) = temp_vault();
    let root = fixture_root("claude");

    let report = import_export(Platform::Claude, &root, &vault).expect("import claude");
    assert_report_matches(&report, "claude");
    assert_eq!(report.conversations_seen, 2);
    assert_eq!(report.conversations_imported, 2);
    assert_eq!(report.messages_inserted, 3);
    assert_eq!(report.assets_stored, 1);
    assert_eq!(report.pending_assets, 0);
    assert_eq!(report.skipped, 0);
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);

    let messages = messages_by_external_id(vault.db());
    assert!(messages["c-u1"].contains("Summarize notes.md"));
    assert!(messages["c-a1"].contains("ship phase 3"));
    assert!(messages["c-a1"].contains("**Tool call: read_file**"));
    assert_eq!(
        thinking_for(vault.db(), "c-a1").as_deref(),
        Some("Read the notes first.")
    );
    assert!(messages["d-u1"].contains("Hello from the second conversation"));

    let conversations = conversation_platforms_and_sources(vault.db());
    assert!(conversations
        .iter()
        .all(|(platform, source, _)| platform == "claude" && source == "bulk_import"));
    assert_eq!(conversations.len(), 2);

    let titles: HashMap<String, String> = vault
        .db()
        .with_connection(|conn| {
            let mut statement = conn.prepare("SELECT external_id, title FROM conversations")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut map = HashMap::new();
            for row in rows {
                let (id, title) = row?;
                map.insert(id, title);
            }
            Ok(map)
        })
        .unwrap();
    assert_eq!(titles["claude-conv-1"], "Claude export test");
    assert!(titles["claude-conv-no-title"].contains("Hello from the second"));

    let assets = asset_rows(vault.db());
    assert_eq!(assets.len(), 1);
    assert_eq!(assets[0].2, "completed");
    let stored = fs::read_to_string(vault.root().join(&assets[0].0)).unwrap();
    assert_eq!(stored, "# Notes\n- ship phase 3");

    let second = import_export(Platform::Claude, &root, &vault).expect("re-import claude");
    assert_eq!(second.created_conversations, 0);
    assert_eq!(second.messages_unchanged, 3);
    assert_eq!(second.assets_deduplicated, 1);
    assert_eq!(second.assets_stored, 0);
}

#[test]
fn gemini_import_groups_conversations_converts_html_and_resolves_media() {
    let (_directory, vault) = temp_vault();
    let root = fixture_root("gemini");

    let report = import_export(Platform::Gemini, &root, &vault).expect("import gemini");
    assert_report_matches(&report, "gemini");
    assert_eq!(report.conversations_seen, 1);
    assert_eq!(report.conversations_imported, 1);
    assert_eq!(report.messages_inserted, 4);
    assert_eq!(report.assets_stored, 1);
    assert_eq!(report.pending_assets, 1);
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);

    let conversations = conversation_platforms_and_sources(vault.db());
    assert_eq!(
        conversations,
        vec![(
            "gemini".to_string(),
            "bulk_import".to_string(),
            "c_abc123".to_string()
        )]
    );

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages.len(), 4);
    assert!(messages["u0"].contains("Explain rust ownership"));
    assert!(messages["a0"].contains("**memory safety**"));
    assert!(messages["a0"].contains("```rust"));
    assert!(messages["a0"].contains("let x = 5;"));
    assert!(messages["u1"].contains("Give me a diagram"));
    assert!(messages["a1"].contains("attached diagram & notes"));

    let parents = parents_by_external_id(vault.db());
    assert_eq!(parents["u0"], None);
    assert_eq!(parents["a0"].as_deref(), Some("u0"));
    assert_eq!(parents["u1"].as_deref(), Some("a0"));
    assert_eq!(parents["a1"].as_deref(), Some("u1"));

    let assets = asset_rows(vault.db());
    let completed: Vec<_> = assets
        .iter()
        .filter(|asset| asset.2 == "completed")
        .collect();
    assert_eq!(completed.len(), 1);
    assert!(
        completed[0].0.starts_with("assets/gemini/"),
        "unexpected asset path: {}",
        completed[0].0
    );
    assert!(completed[0].0.ends_with(".png"));
    assert_eq!(
        fs::read(vault.root().join(&completed[0].0)).unwrap(),
        b"PNG-DIAGRAM-FIXTURE-BYTES"
    );

    let second = import_export(Platform::Gemini, &root, &vault).expect("re-import gemini");
    assert_eq!(second.created_conversations, 0);
    assert_eq!(second.messages_unchanged, 4);
    assert_eq!(second.assets_deduplicated, 1);
    assert_eq!(second.assets_stored, 0);
}

#[test]
fn bulk_import_isolates_malformed_conversations() {
    let directory = tempfile::tempdir().expect("temp dir");
    let archive = directory.path().join("chatgpt");
    fs::create_dir_all(&archive).unwrap();
    let contents = serde_json::json!([
        { "id": "broken", "mapping": "not-an-object" },
        "this is not a conversation object",
        {
            "id": "good",
            "title": "Good conversation",
            "create_time": 1714564800.0,
            "mapping": {
                "u1": {
                    "id": "u1",
                    "parent": null,
                    "message": {
                        "id": "m-u1",
                        "author": { "role": "user" },
                        "content": { "content_type": "text", "parts": ["hello"] }
                    }
                }
            }
        }
    ]);
    fs::write(
        archive.join("conversations.json"),
        serde_json::to_vec(&contents).unwrap(),
    )
    .unwrap();

    let (_vault_dir, vault) = temp_vault();
    let report = import_export(Platform::Chatgpt, &archive, &vault).expect("import resiliently");
    assert_eq!(report.conversations_seen, 3);
    assert_eq!(report.conversations_imported, 1);
    assert_eq!(report.messages_inserted, 1);
    assert_eq!(report.skipped, 2);
    assert!(!report.errors.is_empty());
    assert!(report.errors.len() <= 50);

    // Malformed entries were isolated; the valid conversation is queryable.
    let stats = vault.db().stats().unwrap();
    assert_eq!(stats.conversations, 1);
    assert_eq!(stats.messages, 1);
}

#[test]
fn bulk_import_accepts_direct_file_paths_and_rejects_unsupported_platforms() {
    let (_directory, vault) = temp_vault();
    let file = fixture_root("chatgpt/conversations.json");
    let report = import_export(Platform::Chatgpt, &file, &vault).expect("file import");
    assert_eq!(report.conversations_imported, 1);

    let unsupported = import_export(Platform::Grok, &file, &vault);
    assert!(unsupported.is_err());

    let missing = import_export(
        Platform::Claude,
        &file.parent().unwrap().join("nope"),
        &vault,
    );
    assert!(missing.is_err());
}

#[test]
fn aider_import_normalizes_history_files_and_is_idempotent() {
    let directory = tempfile::tempdir().expect("temp dir");
    let repo = directory.path().join("demo-repo");
    fs::create_dir_all(&repo).unwrap();
    let history = "\
# aider chat started at 2025-01-02 10:00:00

#### Add a date parser

Here is a parser:

```python
def parse(value):
    return value
```

#### Now rename it

Renamed.
";
    fs::write(repo.join(".aider.chat.history.md"), history).unwrap();

    let (_vault_dir, vault) = temp_vault();
    let report = import_export(Platform::Aider, directory.path(), &vault).expect("import aider");
    assert_report_matches(&report, "aider");
    assert_eq!(report.conversations_seen, 1);
    assert_eq!(report.conversations_imported, 1);
    assert_eq!(report.messages_inserted, 4);
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);

    let conversations = conversation_platforms_and_sources(vault.db());
    assert_eq!(conversations.len(), 1);
    assert_eq!(conversations[0].0, "aider");
    assert_eq!(conversations[0].1, "bulk_import");

    let messages = messages_by_external_id(vault.db());
    let ids: Vec<&String> = messages.keys().collect();
    assert_eq!(ids.len(), 4);
    let first_user = messages
        .values()
        .find(|text| text.contains("Add a date parser"))
        .expect("first prompt");
    assert!(first_user.starts_with("Add a date parser"));

    let parents = parents_by_external_id(vault.db());
    all_parents_form_a_chain(&parents);

    let (title, workspace): (String, Option<String>) = vault
        .db()
        .with_connection(|conn| {
            Ok(conn.query_row(
                "SELECT title, workspace_path FROM conversations",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!(title, "Add a date parser");
    assert!(workspace.unwrap().ends_with("demo-repo"));

    let created: i64 = vault
        .db()
        .with_connection(|conn| {
            Ok(conn.query_row("SELECT created_at FROM conversations", [], |row| row.get(0))?)
        })
        .unwrap();
    assert_eq!(created, 1_735_812_000_000);

    let second = import_export(Platform::Aider, directory.path(), &vault).expect("re-import");
    assert_eq!(second.created_conversations, 0);
    assert_eq!(second.messages_unchanged, 4);
    assert_eq!(vault.db().stats().unwrap().conversations, 1);

    let missing = import_export(
        Platform::Aider,
        &directory.path().join("no-aider-history"),
        &vault,
    );
    assert!(missing.is_err());
}

#[test]
fn generic_import_handles_markdown_jsonl_html_and_openai_logs() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("exports");
    let open_webui = root.join("open-webui");
    fs::create_dir_all(&open_webui).unwrap();

    fs::write(
        root.join("transcript.md"),
        "## User\nWhy is the sky blue?\n\n## Assistant\nRayleigh scattering.\n```js\n// not a role\n```\n",
    )
    .unwrap();

    let jsonl = [
        serde_json::json!({ "role": "user", "content": "Group these" }),
        serde_json::json!({ "role": "assistant", "content": "Grouped." }),
    ];
    let mut lines = String::new();
    for line in jsonl {
        lines.push_str(&serde_json::to_string(&line).unwrap());
        lines.push('\n');
    }
    fs::write(root.join("chat.jsonl"), lines).unwrap();

    fs::write(
        open_webui.join("conversation.json"),
        serde_json::to_vec(&serde_json::json!({
            "id": "owui-1",
            "title": "Open WebUI chat",
            "created_at": 1_700_000_000,
            "messages": [
                { "role": "user", "content": "ping" },
                { "role": "assistant", "content": "pong" }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        root.join("page.html"),
        "<div><b>User:</b> <p>html question</p><b>Assistant:</b><p>html answer</p></div>",
    )
    .unwrap();

    let (_vault_dir, vault) = temp_vault();
    let report = import_export(Platform::LocalLlm, &root, &vault).expect("import generic");
    assert_report_matches(&report, "local_llm");
    assert_eq!(report.conversations_seen, 4);
    assert_eq!(report.conversations_imported, 4);
    assert_eq!(report.skipped, 0);
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);

    let conversations = conversation_platforms_and_sources(vault.db());
    assert_eq!(conversations.len(), 4);
    assert!(conversations
        .iter()
        .all(|(platform, source, _)| platform == "local_llm" && source == "bulk_import"));

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages.len(), 8);
    assert!(messages
        .values()
        .any(|text| text.contains("Rayleigh scattering")));

    let formats: Vec<(String, String)> = vault
        .db()
        .with_connection(|conn| {
            let mut statement =
                conn.prepare("SELECT title, metadata_json FROM conversations ORDER BY title")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut result = Vec::new();
            for row in rows {
                result.push(row?);
            }
            Ok(result)
        })
        .unwrap();
    assert!(formats
        .iter()
        .any(|(title, metadata)| title == "Open WebUI chat"
            && metadata.contains("\"app\":\"open_webui\"")
            && metadata.contains("\"format\":\"json\"")));
    assert!(formats
        .iter()
        .any(|(_, metadata)| metadata.contains("\"format\":\"jsonl\"")));

    let second = import_export(Platform::LocalLlm, &root, &vault).expect("re-import");
    assert_eq!(second.created_conversations, 0);
    assert_eq!(second.messages_inserted, 0);
    assert_eq!(vault.db().stats().unwrap().conversations, 4);
}

#[test]
fn continue_dev_and_vscode_agent_importers_accept_copied_stores() {
    let directory = tempfile::tempdir().expect("temp dir");
    let sessions = directory.path().join("continue/sessions");
    fs::create_dir_all(&sessions).unwrap();
    fs::write(
        sessions.join("continue-2.json"),
        serde_json::to_vec(&continue_session("continue-2", "Bulk Continue")).unwrap(),
    )
    .unwrap();

    let global_storage = directory.path().join("globalStorage");
    write_cline_task(&global_storage, "saoudrizwan.claude-dev", "1751234567890");
    write_cline_task(&global_storage, "kilocode.kilo-code", "1751234567891");

    let (_vault_dir, vault) = temp_vault();

    let report =
        import_export(Platform::ContinueDev, &sessions, &vault).expect("import continue store");
    assert_report_matches(&report, "continue_dev");
    assert_eq!(report.conversations_imported, 1);

    // Selecting Cline must not pull in the Kilo Code task in the same folder.
    let report =
        import_export(Platform::Cline, &global_storage, &vault).expect("import cline tasks");
    assert_report_matches(&report, "cline");
    assert_eq!(report.conversations_seen, 1);
    assert_eq!(report.conversations_imported, 1);

    let report =
        import_export(Platform::KiloCode, &global_storage, &vault).expect("import kilo tasks");
    assert_report_matches(&report, "kilo_code");
    assert_eq!(report.conversations_imported, 1);

    let platforms: Vec<String> = conversation_platforms_and_sources(vault.db())
        .into_iter()
        .map(|(platform, _, _)| platform)
        .collect();
    assert_eq!(platforms, vec!["cline", "kilo_code", "continue_dev"]);
}

// ---------------------------------------------------------------------------
// Wave 2 local AI apps: LM Studio, Jan, Open WebUI, AnythingLLM, Cherry Studio
// ---------------------------------------------------------------------------

fn write_json(path: &Path, value: &serde_json::Value) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

fn conversation_titles(
    database: &chatistory_lib::db::Database,
) -> HashMap<String, (String, Option<String>)> {
    database
        .with_connection(|conn| {
            let mut statement =
                conn.prepare("SELECT external_id, title, model_slug FROM conversations")?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    (row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?),
                ))
            })?;
            let mut map = HashMap::new();
            for row in rows {
                let (id, value) = row?;
                map.insert(id, value);
            }
            Ok(map)
        })
        .unwrap()
}

#[test]
fn lm_studio_import_keeps_regenerations_images_and_thinking() {
    let directory = tempfile::tempdir().expect("temp dir");
    let home = directory.path().join("lm-studio");
    let image = home.join("user-files").join("upload.png");
    fs::create_dir_all(image.parent().unwrap()).unwrap();
    fs::write(&image, b"\x89PNG\r\n\x1a\nfake").unwrap();

    let conversation = home
        .join("conversations")
        .join("2025-06-27")
        .join("abc.conversation.json");
    write_json(
        &conversation,
        &serde_json::json!({
            "name": "Explain this crate",
            "createdAt": 1_751_012_639_307_i64,
            "userLastMessagedAt": 1_751_012_645_000_i64,
            "lastUsedModel": { "identifier": "qwen/qwen3-8b" },
            "messages": [
                {
                    "currentlySelected": 0,
                    "versions": [{
                        "role": "user",
                        "content": [
                            { "type": "text", "text": "Look at this screenshot" },
                            {
                                "type": "file",
                                "fileType": "image",
                                "fileIdentifier": "upload.png",
                                "name": "upload.png"
                            }
                        ]
                    }]
                },
                {
                    "currentlySelected": 1,
                    "versions": [
                        {
                            "role": "assistant",
                            "type": "multiStep",
                            "steps": [
                                {
                                    "type": "contentBlock",
                                    "style": { "type": "thinking" },
                                    "content": [{ "type": "text", "text": "planning" }]
                                },
                                {
                                    "type": "contentBlock",
                                    "content": [{ "type": "text", "text": "It parses logs." }]
                                }
                            ]
                        },
                        {
                            "role": "assistant",
                            "type": "multiStep",
                            "steps": [
                                {
                                    "type": "contentBlock",
                                    "content": [{ "type": "text", "text": "It parses rollout logs." }]
                                }
                            ]
                        }
                    ]
                }
            ]
        }),
    );

    let (_vault_dir, vault) = temp_vault();
    let report = import_export(Platform::LmStudio, &home, &vault).expect("import lm studio");
    assert_report_matches(&report, "lm_studio");
    assert_eq!(report.conversations_imported, 1);
    assert_eq!(report.messages_inserted, 3);
    assert_eq!(report.assets_stored, 1);
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);

    let messages = messages_by_external_id(vault.db());
    assert!(messages["abc:m1.v1"].contains("rollout logs"));
    assert_eq!(
        thinking_for(vault.db(), "abc:m1.v0").as_deref(),
        Some("planning")
    );

    let parents = parents_by_external_id(vault.db());
    assert_eq!(parents["abc:m0.v0"], None);
    // Both regenerated answers are siblings under the user message.
    assert_eq!(parents["abc:m1.v0"].as_deref(), Some("abc:m0.v0"));
    assert_eq!(parents["abc:m1.v1"].as_deref(), Some("abc:m0.v0"));

    let titles = conversation_titles(vault.db());
    assert_eq!(titles["abc"].0, "Explain this crate");
    assert_eq!(titles["abc"].1.as_deref(), Some("qwen/qwen3-8b"));

    let assets = asset_rows(vault.db());
    assert_eq!(assets.len(), 1);
    assert_eq!(assets[0].2, "completed");
    assert!(assets[0].0.starts_with("assets/lm_studio/"));

    // Re-importing the same store must not duplicate messages.
    let second = import_export(Platform::LmStudio, &home, &vault).expect("re-import");
    assert_eq!(second.messages_inserted, 0);
    assert_eq!(second.messages_unchanged, 3);
}

#[test]
fn jan_import_reads_thread_json_and_jsonl_messages() {
    let directory = tempfile::tempdir().expect("temp dir");
    let data = directory.path().join("Jan/data");
    let thread = data.join("threads").join("thread-1");
    fs::create_dir_all(&thread).unwrap();
    write_json(
        &thread.join("thread.json"),
        &serde_json::json!({
            "id": "thread-1",
            "title": "Summarize the release",
            "created": 1_751_018_400_000_i64,
            "updated": 1_751_018_470_000_i64,
            "model": { "id": "llama3.2" }
        }),
    );
    let messages = [
        serde_json::json!({
            "id": "m1",
            "role": "user",
            "created_at": 1_751_018_400_000_i64,
            "content": [{ "type": "text", "text": { "value": "Hello" } }]
        })
        .to_string(),
        serde_json::json!({
            "id": "m2",
            "role": "assistant",
            "created_at": 1_751_018_405_000_i64,
            "content": [
                { "type": "text", "text": { "value": "Hi!" } },
                { "type": "text", "text": { "value": "How can I help?" } }
            ]
        })
        .to_string(),
        "{not valid json".to_string(),
    ];
    fs::write(thread.join("messages.jsonl"), messages.join("\n")).unwrap();

    let (_vault_dir, vault) = temp_vault();
    let report = import_export(Platform::Jan, &data, &vault).expect("import jan");
    assert_report_matches(&report, "jan");
    assert_eq!(report.conversations_imported, 1);
    assert_eq!(report.messages_inserted, 2);
    assert_eq!(report.skipped, 0);

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages["m2"], "Hi!\n\nHow can I help?");
    let parents = parents_by_external_id(vault.db());
    assert_eq!(parents["m1"], None);
    assert_eq!(parents["m2"].as_deref(), Some("m1"));

    let titles = conversation_titles(vault.db());
    assert_eq!(titles["thread-1"].0, "Summarize the release");
    assert_eq!(titles["thread-1"].1.as_deref(), Some("llama3.2"));

    let conversations = conversation_platforms_and_sources(vault.db());
    assert_eq!(
        conversations,
        vec![(
            "jan".to_string(),
            "desktop_watcher".to_string(),
            "thread-1".to_string()
        )]
    );
}

fn create_open_webui_database(path: &Path) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE chat (id TEXT PRIMARY KEY, title TEXT, chat TEXT, created_at INTEGER, updated_at INTEGER);
         CREATE TABLE chat_message (id TEXT PRIMARY KEY, chat_id TEXT, parent_id TEXT, role TEXT, content TEXT, model_id TEXT, created_at INTEGER, files TEXT);
         CREATE TABLE file (id TEXT PRIMARY KEY, path TEXT, filename TEXT);",
    )
    .unwrap();

    conn.execute(
        "INSERT INTO chat VALUES ('c1', 'New Chat', ?, 1751018640, 1751018700)",
        [serde_json::json!({ "models": ["llama3.2"] }).to_string()],
    )
    .unwrap();
    for (id, parent, role, content, created) in [
        (
            "m1",
            None,
            "user",
            "\"Hello from Open WebUI\"",
            1_751_018_640_i64,
        ),
        (
            "m2",
            Some("m1"),
            "assistant",
            "[{\"type\":\"text\",\"text\":\"Hi!\"},{\"type\":\"image\",\"id\":\"f1\"}]",
            1_751_018_645,
        ),
    ] {
        conn.execute(
            "INSERT INTO chat_message VALUES (?1, 'c1', ?2, ?3, ?4, 'llama3.2', ?5, NULL)",
            rusqlite::params![id, parent, role, content, created],
        )
        .unwrap();
    }

    let screenshot = path.parent().unwrap().join("uploads").join("shot.png");
    fs::create_dir_all(screenshot.parent().unwrap()).unwrap();
    fs::write(&screenshot, b"png-bytes").unwrap();
    conn.execute(
        "INSERT INTO file VALUES ('f1', 'uploads/shot.png', 'shot.png')",
        [],
    )
    .unwrap();

    // A second, older chat whose tree only exists inside the `chat` JSON.
    let legacy = serde_json::json!({
        "history": {
            "messages": {
                "a": { "id": "a", "parentId": null, "role": "user", "content": "legacy question", "timestamp": 1_751_018_700 },
                "b": { "id": "b", "parentId": "a", "role": "assistant", "content": "legacy answer", "timestamp": 1_751_018_705 }
            },
            "currentId": "b"
        }
    });
    conn.execute(
        "INSERT INTO chat VALUES ('c2', 'Legacy chat', ?, 1751018700, 1751018710)",
        [legacy.to_string()],
    )
    .unwrap();
}

#[test]
fn open_webui_import_reads_chat_message_and_legacy_json_trees() {
    let directory = tempfile::tempdir().expect("temp dir");
    let data = directory.path().join("open-webui");
    fs::create_dir_all(&data).unwrap();
    create_open_webui_database(&data.join("webui.db"));

    let (_vault_dir, vault) = temp_vault();
    let report = import_export(Platform::OpenWebUi, &data, &vault).expect("import open webui");
    assert_report_matches(&report, "open_webui");
    assert_eq!(report.conversations_imported, 2);
    assert_eq!(report.messages_inserted, 4);
    assert_eq!(report.assets_stored, 1);
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);

    let messages = messages_by_external_id(vault.db());
    assert!(messages["m1"].contains("Hello from Open WebUI"));
    assert!(messages["b"].contains("legacy answer"));

    let parents = parents_by_external_id(vault.db());
    assert_eq!(parents["m1"], None);
    assert_eq!(parents["m2"].as_deref(), Some("m1"));
    assert_eq!(parents["a"], None);
    assert_eq!(parents["b"].as_deref(), Some("a"));

    let titles = conversation_titles(vault.db());
    // `New Chat` is generic, so the first user prompt becomes the title.
    assert_eq!(titles["c1"].0, "Hello from Open WebUI");
    assert_eq!(titles["c1"].1.as_deref(), Some("llama3.2"));
    assert_eq!(titles["c2"].0, "Legacy chat");

    let assets = asset_rows(vault.db());
    assert_eq!(assets.len(), 1);
    assert_eq!(assets[0].2, "completed");

    // The source database is never modified by the read-only import.
    let stored = fs::read(data.join("webui.db")).unwrap();
    assert!(stored.starts_with(b"SQLite format 3"));
}

fn create_anythingllm_database(path: &Path) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE workspaces (id INTEGER PRIMARY KEY, name TEXT, slug TEXT);
         CREATE TABLE workspace_threads (id INTEGER PRIMARY KEY, name TEXT, slug TEXT, workspace_id INTEGER);
         CREATE TABLE workspace_chats (id INTEGER PRIMARY KEY, workspaceId INTEGER, prompt TEXT, response TEXT, thread_id INTEGER, createdAt TEXT);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO workspaces VALUES (1, 'Engineering', 'engineering')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO workspace_threads VALUES (7, 'Release checklist', 'release', 1)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO workspace_chats VALUES (1, 1, 'How do I ship?', ?, NULL, '2025-06-27 10:00:00.000 +00:00')",
        [serde_json::json!({
            "text": "Run the release workflow.",
            "sources": [{ "title": "docs/release.md", "url": "https://example.test/release" }],
            "metrics": { "model": "gpt-4o-mini" }
        })
        .to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO workspace_chats VALUES (2, 1, 'And the changelog?', ?, 7, '2025-06-27 10:05:00.000 +00:00')",
        [serde_json::json!({ "text": "Update CHANGELOG.md." }).to_string()],
    )
    .unwrap();
}

#[test]
fn anythingllm_import_groups_workspace_default_and_named_threads() {
    let directory = tempfile::tempdir().expect("temp dir");
    let storage = directory.path().join("storage");
    fs::create_dir_all(&storage).unwrap();
    create_anythingllm_database(&storage.join("anythingllm.db"));

    let (_vault_dir, vault) = temp_vault();
    let report =
        import_export(Platform::Anythingllm, &storage, &vault).expect("import anythingllm");
    assert_report_matches(&report, "anythingllm");
    assert_eq!(report.conversations_imported, 2);
    assert_eq!(report.messages_inserted, 4);
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);

    let titles = conversation_titles(vault.db());
    assert_eq!(titles["anythingllm-w1"].0, "Engineering");
    assert_eq!(titles["anythingllm-t7"].0, "Release checklist");
    assert_eq!(titles["anythingllm-w1"].1.as_deref(), Some("gpt-4o-mini"));

    let messages = messages_by_external_id(vault.db());
    assert!(messages["anythingllm-1-assistant"].contains("**Sources**"));
    assert!(messages["anythingllm-1-assistant"].contains("docs/release.md"));

    let parents = parents_by_external_id(vault.db());
    assert_eq!(parents["anythingllm-1-user"], None);
    assert_eq!(
        parents["anythingllm-1-assistant"].as_deref(),
        Some("anythingllm-1-user")
    );
    assert_eq!(parents["anythingllm-2-user"], None);
}

fn cherry_backup_zip(path: &Path) {
    let file = fs::File::create(path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    writer.start_file("data.json", options).unwrap();
    let backup = serde_json::json!({
        "version": 5,
        "indexedDB": {
            "topics": [{
                "id": "topic-1",
                "name": "Cherry refactor",
                "createdAt": "2025-06-27T10:00:00.000Z",
                "updatedAt": "2025-06-27T10:05:00.000Z",
                "messages": [
                    { "id": "m1", "role": "user", "content": "Plan the refactor", "createdAt": "2025-06-27T10:00:00.000Z" },
                    { "id": "m2", "role": "assistant", "content": "", "modelId": "openai::gpt-4o", "createdAt": "2025-06-27T10:00:05.000Z" }
                ]
            }],
            "message_blocks": [
                { "messageId": "m2", "type": "thinking", "content": "checking modules" },
                { "messageId": "m2", "type": "main_text", "content": "Split it into modules." },
                { "messageId": "m2", "type": "code", "content": "fn main() {}", "language": "rust" },
                { "messageId": "m2", "type": "image", "file": { "id": "file-1" } }
            ],
            "files": [{
                "id": "file-1",
                "name": "diagram.png",
                "origin_name": "diagram.png",
                "type": "image/png",
                "base64": "cG5nLWJ5dGVz"
            }]
        }
    });
    use std::io::Write;
    writer.write_all(backup.to_string().as_bytes()).unwrap();
    writer.finish().unwrap();
}

#[test]
fn cherry_studio_import_reads_backup_archives_and_inline_files() {
    let directory = tempfile::tempdir().expect("temp dir");
    let archive = directory.path().join("cherry-backup.zip");
    cherry_backup_zip(&archive);

    let (_vault_dir, vault) = temp_vault();
    let report =
        import_export(Platform::CherryStudio, &archive, &vault).expect("import cherry studio");
    assert_report_matches(&report, "cherry_studio");
    assert_eq!(report.conversations_imported, 1);
    assert_eq!(report.messages_inserted, 2);
    assert_eq!(report.assets_stored, 1);
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);

    let messages = messages_by_external_id(vault.db());
    assert!(messages["m2"].contains("Split it into modules."));
    assert!(messages["m2"].contains("```rust"));
    assert_eq!(
        thinking_for(vault.db(), "m2").as_deref(),
        Some("checking modules")
    );
    let parents = parents_by_external_id(vault.db());
    assert_eq!(parents["m1"], None);
    assert_eq!(parents["m2"].as_deref(), Some("m1"));

    let titles = conversation_titles(vault.db());
    assert_eq!(titles["topic-1"].0, "Cherry refactor");
    assert_eq!(titles["topic-1"].1.as_deref(), Some("openai::gpt-4o"));

    let assets = asset_rows(vault.db());
    assert_eq!(assets.len(), 1);
    assert_eq!(assets[0].2, "completed");
    assert!(assets[0].0.starts_with("assets/cherry_studio/"));

    let conversations = conversation_platforms_and_sources(vault.db());
    assert_eq!(
        conversations,
        vec![(
            "cherry_studio".to_string(),
            "bulk_import".to_string(),
            "topic-1".to_string()
        )]
    );

    let second = import_export(Platform::CherryStudio, &archive, &vault).expect("re-import cherry");
    assert_eq!(second.messages_inserted, 0);
    assert_eq!(second.messages_unchanged, 2);
    assert_eq!(second.assets_deduplicated, 1);
}

#[test]
fn local_app_importers_reject_unrelated_paths() {
    let directory = tempfile::tempdir().expect("temp dir");
    let empty = directory.path().join("empty");
    fs::create_dir_all(&empty).unwrap();
    let (_vault_dir, vault) = temp_vault();

    for platform in [
        Platform::LmStudio,
        Platform::Jan,
        Platform::OpenWebUi,
        Platform::Anythingllm,
        Platform::CherryStudio,
    ] {
        let error = import_export(platform, &empty, &vault).unwrap_err();
        assert!(
            matches!(error, chatistory_lib::ChatistoryError::NotFound(_)),
            "{platform} returned {error:?}"
        );
    }
}

fn all_parents_form_a_chain(parents: &HashMap<String, Option<String>>) {
    let roots = parents.values().filter(|parent| parent.is_none()).count();
    assert_eq!(roots, 1, "expected exactly one root: {parents:?}");
}

fn copy_dir(source: &Path, target: &Path) {
    fs::create_dir_all(target).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let destination = target.join(entry.file_name());
        if path.is_dir() {
            copy_dir(&path, &destination);
        } else {
            fs::copy(&path, &destination).unwrap();
        }
    }
}

#[test]
fn chatbox_import_reads_session_exports_and_parts_arrays() {
    let directory = tempfile::tempdir().expect("temp dir");
    let export = directory.path().join("chatbox-sessions.json");
    let payload = serde_json::json!({
        "sessions": [
            {
                "id": "chatbox-1",
                "name": "Chatbox plan",
                "model": "gpt-4o",
                "createdAt": "2025-06-27T10:00:00.000Z",
                "updatedAt": "2025-06-27T10:05:00.000Z",
                "messages": [
                    {
                        "id": "cb-1",
                        "role": "user",
                        "content": "Summarize the plan",
                        "timestamp": 1751018400000i64
                    },
                    {
                        "id": "cb-2",
                        "role": "assistant",
                        "content": [
                            { "type": "text", "text": "Step one, then step two." },
                            { "type": "image_url", "image_url": { "url": "https://example.com/plan.png" } }
                        ],
                        "timestamp": 1751018405000i64
                    },
                    {
                        "id": "cb-3",
                        "role": "user",
                        "content": "Thanks"
                    }
                ]
            }
        ]
    });
    fs::write(&export, payload.to_string()).unwrap();

    let (_vault_dir, vault) = temp_vault();
    let report = import_export(Platform::Chatbox, &export, &vault).expect("import chatbox");
    assert_report_matches(&report, "chatbox");
    assert_eq!(report.conversations_imported, 1);
    assert_eq!(report.messages_inserted, 3);

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages["cb-1"], "Summarize the plan");
    assert!(messages["cb-2"].contains("Step one, then step two."));
    assert_eq!(messages["cb-3"], "Thanks");

    let parents = parents_by_external_id(vault.db());
    assert_eq!(parents["cb-1"], None);
    assert_eq!(parents["cb-2"].as_deref(), Some("cb-1"));
    assert_eq!(parents["cb-3"].as_deref(), Some("cb-2"));

    let titles = conversation_titles(vault.db());
    assert_eq!(titles["chatbox-1"].0, "Chatbox plan");
    assert_eq!(titles["chatbox-1"].1.as_deref(), Some("gpt-4o"));

    let conversations = conversation_platforms_and_sources(vault.db());
    assert_eq!(
        conversations,
        vec![(
            "chatbox".to_string(),
            "bulk_import".to_string(),
            "chatbox-1".to_string()
        )]
    );

    let second = import_export(Platform::Chatbox, &export, &vault).expect("re-import chatbox");
    assert_eq!(second.messages_inserted, 0);
    assert_eq!(second.messages_unchanged, 3);
}

#[test]
fn chatbox_import_falls_back_to_first_prompt_and_skips_junk_sessions() {
    let directory = tempfile::tempdir().expect("temp dir");
    let export = directory.path().join("sessions.json");
    let payload = serde_json::json!([
        { "id": "empty", "name": "Nothing here", "messages": [] },
        { "id": "untitled", "messages": [{ "id": "u1", "role": "user", "content": "Only a prompt" }] }
    ]);
    fs::write(&export, payload.to_string()).unwrap();

    let (_vault_dir, vault) = temp_vault();
    let report = import_export(Platform::Chatbox, &export, &vault).expect("import chatbox");
    assert_eq!(report.conversations_imported, 1);
    assert_eq!(report.skipped, 1);

    let titles = conversation_titles(vault.db());
    assert_eq!(titles["untitled"].0, "Only a prompt");
}

#[test]
fn chatbox_import_reports_missing_exports_and_bad_json() {
    let directory = tempfile::tempdir().expect("temp dir");
    let (_vault_dir, vault) = temp_vault();

    let empty = directory.path().join("empty");
    fs::create_dir_all(&empty).unwrap();
    let error = import_export(Platform::Chatbox, &empty, &vault).unwrap_err();
    assert!(matches!(
        error,
        chatistory_lib::ChatistoryError::NotFound(_)
    ));

    let broken = directory.path().join("broken.json");
    fs::write(&broken, "{ not json").unwrap();
    let report = import_export(Platform::Chatbox, &broken, &vault).expect("import broken file");
    assert_eq!(report.conversations_imported, 0);
    assert_eq!(report.errors.len(), 1);
}

fn cursor_database(path: &Path, disk_kv: bool) {
    let conn = rusqlite::Connection::open(path).unwrap();
    if disk_kv {
        conn.execute_batch("CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB)")
            .unwrap();
        let composer = serde_json::json!({
            "composerId": "composer-1",
            "name": "Cursor refactor",
            "createdAt": 1751018400000i64,
            "lastUpdatedAt": 1751018410000i64,
            "modelConfig": { "modelName": "claude-sonnet-4" }
        });
        conn.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
            rusqlite::params!["composerData:composer-1", composer.to_string()],
        )
        .unwrap();

        let bubbles = [
            (
                "bubbleId:composer-1:b2",
                serde_json::json!({
                    "bubbleId": "b2",
                    "type": 2,
                    "text": "Use a BTreeMap.",
                    "thinking": "weighing options",
                    "createdAt": 1751018405000i64
                }),
            ),
            (
                "bubbleId:composer-1:b1",
                serde_json::json!({
                    "bubbleId": "b1",
                    "type": 1,
                    "text": "How should I dedupe?",
                    "createdAt": 1751018401000i64
                }),
            ),
        ];
        for (key, value) in bubbles {
            conn.execute(
                "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
                rusqlite::params![key, value.to_string()],
            )
            .unwrap();
        }
    } else {
        conn.execute_batch("CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value BLOB)")
            .unwrap();
        let chatdata = serde_json::json!({
            "tabs": [{
                "id": "tab-1",
                "chatTitle": "Legacy cursor chat",
                "bubbles": [
                    { "type": 1, "text": "Old question", "timingInfo": { "clientStartTime": 1751018400000i64 } },
                    { "type": 2, "text": "Old answer", "timingInfo": { "clientStartTime": 1751018402000i64 } }
                ]
            }]
        });
        conn.execute(
            "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
            rusqlite::params![
                "workbench.panel.aichat.view.aichat.chatdata",
                chatdata.to_string()
            ],
        )
        .unwrap();
    }
}

#[test]
fn cursor_import_reads_disk_kv_composers_and_orders_bubbles() {
    let directory = tempfile::tempdir().expect("temp dir");
    let data = directory.path().join("User").join("globalStorage");
    fs::create_dir_all(&data).unwrap();
    let database = data.join("state.vscdb");
    cursor_database(&database, true);

    let (_vault_dir, vault) = temp_vault();
    let report = import_export(Platform::Cursor, &data, &vault).expect("import cursor");
    assert_report_matches(&report, "cursor");
    assert_eq!(report.conversations_imported, 1);
    assert_eq!(report.messages_inserted, 2);

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages["b1"], "How should I dedupe?");
    assert_eq!(messages["b2"], "Use a BTreeMap.");
    assert_eq!(
        thinking_for(vault.db(), "b2").as_deref(),
        Some("weighing options")
    );

    let roles = roles_by_external_id(vault.db());
    assert_eq!(roles["b1"], "user");
    assert_eq!(roles["b2"], "assistant");

    let parents = parents_by_external_id(vault.db());
    assert_eq!(parents["b1"], None);
    assert_eq!(parents["b2"].as_deref(), Some("b1"));

    let titles = conversation_titles(vault.db());
    assert_eq!(titles["composer-1"].0, "Cursor refactor");
    assert_eq!(titles["composer-1"].1.as_deref(), Some("claude-sonnet-4"));

    let second = import_export(Platform::Cursor, &database, &vault).expect("re-import cursor");
    assert_eq!(second.messages_inserted, 0);
    assert_eq!(second.messages_unchanged, 2);
}

#[test]
fn cursor_import_falls_back_to_legacy_item_table_blobs() {
    let directory = tempfile::tempdir().expect("temp dir");
    let database = directory.path().join("state.vscdb");
    cursor_database(&database, false);

    let (_vault_dir, vault) = temp_vault();
    let report = import_export(Platform::Cursor, &database, &vault).expect("import cursor");
    assert_eq!(report.conversations_imported, 1);
    assert_eq!(report.messages_inserted, 2);

    let titles = conversation_titles(vault.db());
    assert_eq!(titles["tab-1"].0, "Legacy cursor chat");
    assert_eq!(titles["tab-1"].1, None);

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages["tab-1:msg-0"], "Old question");
    assert_eq!(messages["tab-1:msg-1"], "Old answer");
}

#[test]
fn cursor_import_reports_databases_without_chat_history() {
    let directory = tempfile::tempdir().expect("temp dir");
    let database = directory.path().join("state.vscdb");
    let conn = rusqlite::Connection::open(&database).unwrap();
    conn.execute_batch("CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value BLOB)")
        .unwrap();
    drop(conn);

    let (_vault_dir, vault) = temp_vault();
    let error = import_export(Platform::Cursor, &database, &vault).unwrap_err();
    assert!(matches!(
        error,
        chatistory_lib::ChatistoryError::NotFound(_)
    ));
}

// ---------------------------------------------------------------------------
// P1 regression tests
// ---------------------------------------------------------------------------

#[test]
fn opencode_sqlite_db_ingests_sessions_reasoning_and_tools() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("opencode");
    fs::create_dir_all(&root).unwrap();
    let db_path = root.join("opencode.db");

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE session (id TEXT PRIMARY KEY, title TEXT, directory TEXT, time_created INTEGER, time_updated INTEGER);
         CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
         CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, time_created INTEGER, data TEXT);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO session VALUES ('oc-sql-1', 'SQLite session', '/repo/app', 1735812000000, 1735812005000)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO message VALUES ('oc-m1', 'oc-sql-1', 1735812000000, ?1)",
        [r#"{"role":"user","model":{"modelID":"claude-sonnet-4"},"time":{"created":1735812000000}}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('oc-p1', 'oc-m1', 1735812000000, ?1)",
        [r#"{"type":"text","text":"Explain this bug"}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO message VALUES ('oc-m2', 'oc-sql-1', 1735812002000, ?1)",
        [r#"{"role":"assistant","parentID":"oc-m1","model":"claude-sonnet-4","time":{"created":1735812002000}}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('oc-p2', 'oc-m2', 1735812002000, ?1)",
        [r#"{"type":"reasoning","text":"Check the borrow checker."}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('oc-p3', 'oc-m2', 1735812002001, ?1)",
        [r#"{"type":"text","text":"The lifetime is too short."}"#],
    )
    .unwrap();
    drop(conn);

    let (_vault_dir, vault) = temp_vault();
    let scan = opencode::scan_root(&vault, &root);
    assert!(scan.errors.is_empty(), "errors: {:?}", scan.errors);
    assert_eq!(scan.conversations, 1);

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages.len(), 2);
    assert_eq!(messages["oc-m1"], "Explain this bug");
    assert_eq!(messages["oc-m2"], "The lifetime is too short.");

    let thinking: Option<String> = vault
        .db()
        .with_connection(|c| {
            Ok(c.query_row(
                "SELECT thinking_markdown FROM messages WHERE external_message_id = 'oc-m2'",
                [],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(thinking.as_deref(), Some("Check the borrow checker."));
}

#[test]
fn cursor_watcher_handles_headers_order_object_thinking_and_tool_data() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("Cursor/User");
    let global = root.join("globalStorage");
    fs::create_dir_all(&global).unwrap();
    let db_path = global.join("state.vscdb");

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value TEXT);
         CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO cursorDiskKV VALUES (?1, ?2)",
        [
            "composerData:cur-watch-1",
            r#"{"composerId":"cur-watch-1","name":"Cursor Live","createdAt":"2025-01-02T10:00:00Z","fullConversationHeadersOnly":[{"bubbleId":"b1","type":1},{"bubbleId":"b2","type":2}]}"#,
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO cursorDiskKV VALUES (?1, ?2)",
        [
            "bubbleId:cur-watch-1:b1",
            r#"{"bubbleId":"b1","type":1,"text":"Run cargo test"}"#,
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO cursorDiskKV VALUES (?1, ?2)",
        [
            "bubbleId:cur-watch-1:b2",
            r#"{"bubbleId":"b2","type":2,"text":"All green.","thinking":{"text":"Plan test invocation."},"toolFormerData":{"name":"run_terminal","params":"{\"cmd\":\"cargo test\"}","result":"ok"}}"#,
        ],
    )
    .unwrap();
    drop(conn);

    let (_vault_dir, vault) = temp_vault();
    let scan = chatistory_lib::watchers::cursor::scan_root(&vault, &root);
    assert!(scan.errors.is_empty(), "errors: {:?}", scan.errors);
    assert_eq!(scan.conversations, 1);

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages.len(), 2);
    let (assistant_id, assistant_text) = messages
        .iter()
        .find(|(_, text)| text.contains("All green."))
        .expect("cursor assistant message");
    assert!(assistant_text.contains("run_terminal"));

    let thinking: Option<String> = vault
        .db()
        .with_connection(|c| {
            Ok(c.query_row(
                "SELECT thinking_markdown FROM messages WHERE external_message_id = ?1",
                [assistant_id],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(thinking.as_deref(), Some("Plan test invocation."));
}

#[test]
fn gemini_takeout_supports_safe_html_item_attachments_and_html_activity() {
    let directory = tempfile::tempdir().expect("temp dir");
    let png_bytes = b"\x89PNG\r\n\x1a\nfake-gemini-img";
    fs::write(directory.path().join("shot.png"), png_bytes).unwrap();
    let json = serde_json::json!([
        {
            "header": "Gemini Apps",
            "title": "Prompted Describe this chart",
            "titleUrl": "https://gemini.google.com/app/conv-gem-1",
            "time": "2025-01-02T10:00:00.000Z",
            "safeHtmlItem": [
                { "html": "<p>It shows <strong>growth</strong>.</p>" }
            ],
            "attachedFiles": [
                { "exportName": "shot.png" }
            ]
        }
    ]);
    fs::write(
        directory.path().join("MyActivity.json"),
        serde_json::to_string(&json).unwrap(),
    )
    .unwrap();

    let (_vault_dir, vault) = temp_vault();
    let report = import_export(Platform::Gemini, directory.path(), &vault).expect("gemini json");
    assert_eq!(report.conversations_imported, 1);
    assert!(report.messages_inserted >= 2);
    assert_eq!(vault.db().stats().unwrap().assets, 1);

    // Also test MyActivity.html fallback.
    let html_dir = tempfile::tempdir().expect("temp dir");
    let html = r#"<!doctype html><html><body>
      <div class="outer-cell">
        <p class="mdl-typography--title">Gemini Apps</p>
        <div class="content-cell">Prompted Hello Gemini<br>Jan 2, 2025, 10:00:00 AM UTC<br><p>Hi there!</p></div>
      </div>
    </body></html>"#;
    fs::write(html_dir.path().join("MyActivity.html"), html).unwrap();
    let html_report =
        import_export(Platform::Gemini, html_dir.path(), &vault).expect("gemini html");
    assert_eq!(html_report.conversations_imported, 1);
    assert!(html_report.messages_inserted >= 2);
}

#[test]
fn chatgpt_export_resolves_media_and_thoughts() {
    let directory = tempfile::tempdir().expect("temp dir");
    let png_bytes = b"\x89PNG\r\n\x1a\nfake-chatgpt-img";
    fs::write(directory.path().join("file-abc123-photo.png"), png_bytes).unwrap();
    let export = serde_json::json!([
        {
            "id": "gpt-p1-1",
            "title": "Media & thoughts",
            "create_time": 1735812000.0,
            "update_time": 1735812005.0,
            "current_node": "n3",
            "mapping": {
                "n1": {
                    "id": "n1",
                    "parent": null,
                    "message": {
                        "id": "n1",
                        "author": { "role": "user" },
                        "create_time": 1735812000.0,
                        "content": {
                            "content_type": "multimodal_text",
                            "parts": [
                                "Analyze this image",
                                { "content_type": "image_asset_pointer", "asset_pointer": "file-service://file-abc123" }
                            ]
                        }
                    }
                },
                "n2": {
                    "id": "n2",
                    "parent": "n1",
                    "message": {
                        "id": "n2",
                        "author": { "role": "assistant" },
                        "create_time": 1735812001.0,
                        "content": {
                            "content_type": "thoughts",
                            "thoughts": [{ "summary": "Plan", "content": "Inspect pixels carefully." }]
                        }
                    }
                },
                "n3": {
                    "id": "n3",
                    "parent": "n2",
                    "message": {
                        "id": "n3",
                        "author": { "role": "assistant" },
                        "create_time": 1735812002.0,
                        "content": { "content_type": "text", "parts": ["Looks like a PNG."] }
                    }
                }
            }
        }
    ]);
    fs::write(
        directory.path().join("conversations.json"),
        serde_json::to_string(&export).unwrap(),
    )
    .unwrap();

    let (_vault_dir, vault) = temp_vault();
    let report = import_export(Platform::Chatgpt, directory.path(), &vault).expect("chatgpt");
    assert_eq!(report.conversations_imported, 1);
    assert_eq!(vault.db().stats().unwrap().assets, 1);
    let thinking_count: i64 = vault
        .db()
        .with_connection(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM messages WHERE thinking_markdown LIKE '%Inspect pixels%'",
                [],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(thinking_count, 1);
}

#[test]
fn claude_export_chains_missing_parents_and_maps_short_file_type() {
    let directory = tempfile::tempdir().expect("temp dir");
    let export = serde_json::json!([
        {
            "uuid": "claude-p1-1",
            "name": "Sequential",
            "created_at": "2025-01-02T10:00:00Z",
            "updated_at": "2025-01-02T10:00:05Z",
            "chat_messages": [
                {
                    "uuid": "cm-1",
                    "sender": "human",
                    "text": "Read this PDF",
                    "created_at": "2025-01-02T10:00:00Z",
                    "attachments": [
                        { "file_name": "spec.pdf", "file_type": "pdf", "extracted_content": "Spec body" }
                    ]
                },
                {
                    "uuid": "cm-2",
                    "sender": "assistant",
                    "text": "Done reading.",
                    "created_at": "2025-01-02T10:00:02Z"
                }
            ]
        }
    ]);
    fs::write(
        directory.path().join("conversations.json"),
        serde_json::to_string(&export).unwrap(),
    )
    .unwrap();

    let (_vault_dir, vault) = temp_vault();
    let report = import_export(Platform::Claude, directory.path(), &vault).expect("claude");
    assert_eq!(report.conversations_imported, 1);
    let parents = parents_by_external_id(vault.db());
    all_parents_form_a_chain(&parents);
    let mime: String = vault
        .db()
        .with_connection(|c| {
            Ok(c.query_row("SELECT mime_type FROM assets LIMIT 1", [], |row| row.get(0))?)
        })
        .unwrap();
    assert_eq!(mime, "application/pdf");
}

#[test]
fn open_webui_reads_plain_string_chat_message_content_and_data_images() {
    let directory = tempfile::tempdir().expect("temp dir");
    let data_dir = directory.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let db_path = data_dir.join("webui.db");

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE chat (id TEXT PRIMARY KEY, title TEXT, chat TEXT, created_at INTEGER, updated_at INTEGER);
         CREATE TABLE chat_message (id TEXT PRIMARY KEY, chat_id TEXT, parent_id TEXT, role TEXT, content TEXT, model_id TEXT, files TEXT, created_at INTEGER);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO chat VALUES ('ow-p1-1', 'Plain text chat', '{}', 1735812000, 1735812010)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO chat_message VALUES ('om-1', 'ow-p1-1', NULL, 'user', 'Hello plain string!', 'llama3', NULL, 1735812000)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO chat_message VALUES ('om-2', 'ow-p1-1', 'om-1', 'assistant', 'Hi back!', 'llama3', ?1, 1735812005)",
        [r#"[{"type":"image","url":"data:image/png;base64,aGVsbG8="}]"#],
    )
    .unwrap();
    drop(conn);

    let (_vault_dir, vault) = temp_vault();
    let scan = chatistory_lib::watchers::open_webui::scan_root(&vault, directory.path());
    assert!(scan.errors.is_empty(), "errors: {:?}", scan.errors);
    assert_eq!(scan.conversations, 1);

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages["om-1"], "Hello plain string!");
    assert_eq!(messages["om-2"], "Hi back!");
    assert_eq!(vault.db().stats().unwrap().assets, 1);
}

#[test]
fn lm_studio_preserves_sibling_branches_and_selected_parent() {
    let directory = tempfile::tempdir().expect("temp dir");
    let conv = serde_json::json!({
        "name": "Branch test",
        "createdAt": 1735812000000i64,
        "messages": [
            {
                "currentlySelected": 0,
                "versions": [
                    { "role": "user", "content": [{ "type": "text", "text": "Question" }] }
                ]
            },
            {
                "currentlySelected": 0,
                "versions": [
                    { "role": "assistant", "content": [{ "type": "text", "text": "Answer A" }] },
                    { "role": "assistant", "content": [{ "type": "text", "text": "Answer B" }] }
                ]
            },
            {
                "currentlySelected": 0,
                "versions": [
                    { "role": "user", "content": [{ "type": "text", "text": "Follow-up" }] }
                ]
            }
        ]
    });
    fs::write(
        directory.path().join("branch.conversation.json"),
        serde_json::to_string(&conv).unwrap(),
    )
    .unwrap();

    let (_vault_dir, vault) = temp_vault();
    let scan = chatistory_lib::watchers::lm_studio::scan_root(&vault, directory.path());
    assert!(scan.errors.is_empty(), "errors: {:?}", scan.errors);
    assert_eq!(scan.conversations, 1);

    let messages = messages_by_external_id(vault.db());
    assert_eq!(messages.len(), 4);
    let parents = parents_by_external_id(vault.db());
    let ans_a = messages
        .iter()
        .find(|(_, text)| text.as_str() == "Answer A")
        .map(|(id, _)| id.clone())
        .unwrap();
    let ans_b = messages
        .iter()
        .find(|(_, text)| text.as_str() == "Answer B")
        .map(|(id, _)| id.clone())
        .unwrap();
    let follow = messages
        .iter()
        .find(|(_, text)| text.as_str() == "Follow-up")
        .map(|(id, _)| id.clone())
        .unwrap();
    assert_eq!(parents[&ans_a], parents[&ans_b]);
    assert_eq!(parents[&follow].as_deref(), Some(ans_a.as_str()));
}

#[test]
fn read_only_db_open_copy_recovers_uncheckpointed_wal_rows() {
    let directory = tempfile::tempdir().expect("temp dir");
    let db_path = directory.path().join("wal-test.db");

    let writer = rusqlite::Connection::open(&db_path).unwrap();
    writer.pragma_update(None, "journal_mode", "WAL").unwrap();
    writer
        .execute_batch(
            "CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT);
             INSERT INTO notes VALUES (1, 'uncheckpointed-wal-row');",
        )
        .unwrap();
    // Keep `writer` open so changes remain in the WAL file.
    let ro = chatistory_lib::watchers::common::ReadOnlyDb::open_copy(&db_path)
        .expect("open_copy with WAL");
    let body: String = ro
        .conn
        .query_row("SELECT body FROM notes WHERE id = 1", [], |row| row.get(0))
        .unwrap();
    assert_eq!(body, "uncheckpointed-wal-row");
    drop(ro);
    drop(writer);
}
