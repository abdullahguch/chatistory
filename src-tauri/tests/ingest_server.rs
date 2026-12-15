mod common;

use std::path::PathBuf;

use chatistory_lib::ingest::Platform;
use chatistory_lib::server::{IngestServer, ServerConfig};
use chatistory_lib::util::sha256_hex;
use chatistory_lib::vault::{Vault, VaultHandle};
use common::{simple_payload, T0, T1};
use reqwest::StatusCode;
use serde_json::{json, Value};

struct TestBridge {
    _directory: tempfile::TempDir,
    root: PathBuf,
    handle: VaultHandle,
    _server: IngestServer,
    token: String,
    base_url: String,
}

impl TestBridge {
    fn start() -> Self {
        let directory = tempfile::tempdir().expect("temp dir");
        let root = directory.path().join("vault");
        let vault = Vault::create(&root).expect("create vault");

        let handle = VaultHandle::new();
        handle.replace(vault).expect("install vault");

        let token = "0123456789abcdef".repeat(4);
        let server =
            IngestServer::start(ServerConfig::for_testing(), handle.clone(), token.clone())
                .expect("start ingest bridge");

        let base_url = format!("http://{}", server.local_addr());

        Self {
            _directory: directory,
            root,
            handle,
            _server: server,
            token,
            base_url,
        }
    }

    fn client(&self) -> reqwest::Client {
        reqwest::Client::new()
    }

    fn auth(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        request.bearer_auth(&self.token)
    }

    fn asset_rows(&self) -> Vec<(String, String, i64)> {
        self.handle
            .with_vault(|vault| {
                vault.db().with_connection(|connection| {
                    let mut statement = connection
                        .prepare("SELECT relative_path, sha256, byte_size FROM assets")?;
                    let rows = statement
                        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    Ok(rows)
                })
            })
            .expect("read assets")
    }
}

fn health_url(bridge: &TestBridge) -> String {
    format!("{}/v1/health", bridge.base_url)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejects_missing_and_wrong_bearer_tokens() {
    let bridge = TestBridge::start();
    let client = bridge.client();

    let response = client.get(health_url(&bridge)).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"], "unauthorized");

    let response = client
        .get(health_url(&bridge))
        .bearer_auth("f".repeat(64))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let response = client
        .get(health_url(&bridge))
        .bearer_auth(&bridge.token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let health: Value = response.json().await.unwrap();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["vaultOpen"], true);

    // Auth is enforced before the payload is parsed or persisted.
    let payload = simple_payload(
        "conv-unauthorized",
        Platform::Chatgpt,
        "Nope",
        "hello",
        "world",
    );
    let response = client
        .post(format!("{}/v1/ingest", bridge.base_url))
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let stats = bridge
        .handle
        .with_vault(|vault| vault.db().stats())
        .unwrap();
    assert_eq!(stats.conversations, 0);
    assert_eq!(stats.messages, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ingests_idempotently_over_loopback() {
    let bridge = TestBridge::start();
    let client = bridge.client();
    let url = format!("{}/v1/ingest", bridge.base_url);
    let payload = simple_payload(
        "conv-http-1",
        Platform::Chatgpt,
        "HTTP bridge",
        "Explain the bridge",
        "It listens on loopback only.",
    );

    let first: Value = bridge
        .auth(client.post(&url))
        .json(&payload)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first["ingest"]["insertedMessages"], 2);
    assert_eq!(first["ingest"]["createdConversation"], true);
    assert_eq!(
        first["ingest"]["conversationId"].as_str().unwrap().len(),
        36
    );

    let second: Value = bridge
        .auth(client.post(&url))
        .json(&payload)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(second["ingest"]["insertedMessages"], 0);
    assert_eq!(second["ingest"]["updatedMessages"], 0);
    assert_eq!(second["ingest"]["unchangedMessages"], 2);
    assert_eq!(second["ingest"]["createdConversation"], false);

    let health: Value = bridge
        .auth(client.get(health_url(&bridge)))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["conversations"], 1);
    assert_eq!(health["messages"], 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deduplicates_uploaded_assets_by_sha256() {
    let bridge = TestBridge::start();
    let client = bridge.client();
    let payload = simple_payload(
        "conv-assets-1",
        Platform::Chatgpt,
        "Assets",
        "Generate a picture",
        "Here it is.",
    );
    let ingest: Value = bridge
        .auth(client.post(format!("{}/v1/ingest", bridge.base_url)))
        .json(&payload)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let conversation_id = ingest["ingest"]["conversationId"]
        .as_str()
        .unwrap()
        .to_string();

    let bytes = b"identical asset bytes".to_vec();
    let expected_sha = sha256_hex(&bytes);
    let upload_url = format!(
        "{}/v1/ingest/asset?conversation_id={}&message_external_id=u1&asset_type=image&filename=photo.png",
        bridge.base_url, conversation_id
    );

    let first: Value = bridge
        .auth(client.post(&upload_url))
        .header(reqwest::header::CONTENT_TYPE, "image/png")
        .body(bytes.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first["sha256"], expected_sha);
    assert_eq!(first["deduplicated"], false);
    assert_eq!(first["assetType"], "image");
    assert_eq!(first["byteSize"], bytes.len() as i64);
    let relative_path = first["relativePath"].as_str().unwrap().to_string();
    assert!(relative_path.starts_with(&format!("assets/chatgpt/{conversation_id}/")));
    assert!(relative_path.ends_with(&format!("{expected_sha}.png")));

    let second: Value = bridge
        .auth(client.post(&upload_url))
        .header(reqwest::header::CONTENT_TYPE, "image/png")
        .body(bytes.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(second["sha256"], expected_sha);
    assert_eq!(second["deduplicated"], true);
    assert_eq!(second["assetId"], first["assetId"]);

    let stored = std::fs::read(bridge.root.join(&relative_path)).expect("asset file");
    assert_eq!(stored, bytes);

    let stats = bridge
        .handle
        .with_vault(|vault| vault.db().stats())
        .unwrap();
    assert_eq!(stats.assets, 1);

    let rows = bridge.asset_rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, relative_path);
    assert_eq!(rows[0].1, expected_sha);
    assert_eq!(rows[0].2, bytes.len() as i64);

    // Asset uploads are protected by the same bearer token.
    let unauthorized = client
        .post(&upload_url)
        .header(reqwest::header::CONTENT_TYPE, "image/png")
        .body(bytes)
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persists_inline_assets_from_ingest_payloads() {
    let bridge = TestBridge::start();
    let client = bridge.client();
    let payload = json!({
        "schema_version": 1,
        "platform": "local_llm",
        "source_type": "local_api",
        "external_id": "conv-inline-1",
        "title": "Code artifacts",
        "created_at": T0,
        "updated_at": T1,
        "messages": [{
            "external_message_id": "u1",
            "role": "user",
            "content_markdown": "Write a tiny script.",
            "created_at": T0,
            "assets": [{
                "asset_type": "code_artifact",
                "mime_type": "text/plain; charset=utf-8",
                "original_filename": "hello.py",
                "inline_text_content": "print('hello from the vault')\n"
            }]
        }]
    });

    let first: Value = bridge
        .auth(client.post(format!("{}/v1/ingest", bridge.base_url)))
        .json(&payload)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first["ingest"]["insertedMessages"], 1);
    assert_eq!(first["assets"]["stored"], 1);
    assert_eq!(first["assets"]["failed"], 0);

    let second: Value = bridge
        .auth(client.post(format!("{}/v1/ingest", bridge.base_url)))
        .json(&payload)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(second["ingest"]["unchangedMessages"], 1);
    assert_eq!(second["assets"]["stored"], 0);
    assert_eq!(second["assets"]["deduplicated"], 1);

    let rows = bridge.asset_rows();
    assert_eq!(rows.len(), 1);
    let contents = std::fs::read_to_string(bridge.root.join(&rows[0].0)).unwrap();
    assert_eq!(contents, "print('hello from the vault')\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn downloads_ephemeral_source_url_assets() {
    use axum::routing::get;
    use axum::Router;

    let bytes = b"remote-image-bytes".to_vec();
    let expected_sha = sha256_hex(&bytes);
    let remote_bytes = bytes.clone();
    let app = Router::new().route(
        "/signed/image.png",
        get(move || {
            let remote_bytes = remote_bytes.clone();
            async move {
                (
                    [(axum::http::header::CONTENT_TYPE, "image/png")],
                    remote_bytes,
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let remote_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let bridge = TestBridge::start();
    let payload = json!({
        "schema_version": 1,
        "platform": "grok",
        "source_type": "web_extension",
        "external_id": "conv-download-1",
        "title": "Downloaded media",
        "created_at": T0,
        "updated_at": T1,
        "messages": [{
            "external_message_id": "a1",
            "role": "assistant",
            "content_markdown": "Here is the image.",
            "created_at": T0,
            "assets": [{
                "asset_type": "image",
                "mime_type": "application/octet-stream",
                "source_url": format!("http://{remote_addr}/signed/image.png")
            }]
        }]
    });

    let response: Value = bridge
        .auth(
            bridge
                .client()
                .post(format!("{}/v1/ingest", bridge.base_url)),
        )
        .json(&payload)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response["assets"]["stored"], 1);
    assert_eq!(response["assets"]["failed"], 0);

    let rows = bridge.asset_rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, expected_sha);
    assert!(rows[0].0.ends_with(&format!("{expected_sha}.png")));
    assert_eq!(std::fs::read(bridge.root.join(&rows[0].0)).unwrap(), bytes);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_a_missing_vault_without_crashing() {
    let handle = VaultHandle::new();
    let token = "0123456789abcdef".repeat(4);
    let server = IngestServer::start(ServerConfig::for_testing(), handle, token.clone())
        .expect("start ingest bridge");
    let base_url = format!("http://{}", server.local_addr());
    let client = reqwest::Client::new();

    let health: Value = client
        .get(format!("{base_url}/v1/health"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["vaultOpen"], false);

    let payload = simple_payload(
        "conv-no-vault",
        Platform::Chatgpt,
        "No vault",
        "hello",
        "world",
    );
    let response = client
        .post(format!("{base_url}/v1/ingest"))
        .bearer_auth(&token)
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"], "conflict");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn answers_extension_preflight_without_a_token() {
    let bridge = TestBridge::start();
    let response = bridge
        .client()
        .request(reqwest::Method::OPTIONS, health_url(&bridge))
        .header(
            reqwest::header::ORIGIN,
            "chrome-extension://abcdefghijklmnop",
        )
        .header(reqwest::header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        response
            .headers()
            .get(reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|value| value.to_str().ok()),
        Some("chrome-extension://abcdefghijklmnop")
    );
}

#[test]
fn refuses_non_loopback_bind_addresses() {
    let config = ServerConfig {
        bind: "0.0.0.0:0".parse().unwrap(),
        ..ServerConfig::default()
    };
    assert!(config.validate().is_err());

    let error = IngestServer::start(config, VaultHandle::new(), "0123456789abcdef".repeat(4))
        .expect_err("non-loopback bind must fail");
    assert!(error.to_string().contains("non-loopback"));
}
