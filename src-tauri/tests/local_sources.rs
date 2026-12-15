mod common;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chatistory_lib::importers::{import_export, ImportReport};
use chatistory_lib::ingest::Platform;
use chatistory_lib::vault::{Vault, VaultHandle};
use chatistory_lib::watchers::{
    claude_code, codex, continue_dev, opencode, vscode_agents, WatcherManager, WatcherRoots,
    WatcherStatusReport,
};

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
        manager.status().iter().all(|watcher| watcher.running)
    });
    let status = manager.status();
    assert_eq!(status.len(), 5);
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
    assert_eq!(status.len(), 5);
    assert!(status
        .iter()
        .all(|watcher| !watcher.running && watcher.last_error.is_some()));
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

> Add a date parser

#### Here is a parser:

```python
def parse(value):
    return value
```

> Now rename it

#### Renamed.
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
