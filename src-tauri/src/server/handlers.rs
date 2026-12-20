use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, JsonRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::http::header::CONTENT_TYPE;
use axum::http::HeaderMap;
use axum::Json;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::ingest::{
    conversation_platform_by_id, persist_payload_assets, prepare_local_assets, process_payload,
    resolve_message_id, store_asset_bytes, AssetReport, AssetType, IngestConversationPayload,
    IngestOutcome, NewAsset, PreparedAsset, PreparedAssetContent, StoredAsset,
};

use super::error::ApiError;
use super::ServerState;

const MAX_CONCURRENT_DOWNLOADS: usize = 4;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HealthResponse {
    pub status: &'static str,
    pub version: &'static str,
    pub vault_open: bool,
    pub vault_id: Option<String>,
    pub conversations: i64,
    pub messages: i64,
    pub assets: i64,
    pub uptime_ms: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IngestResponse {
    pub ingest: IngestOutcome,
    pub assets: AssetReport,
}

#[derive(Debug, Deserialize)]
pub(crate) struct AssetUploadQuery {
    pub conversation_id: String,
    #[serde(default)]
    pub message_external_id: Option<String>,
    #[serde(default)]
    pub message_id: Option<String>,
    #[serde(default)]
    pub asset_type: Option<String>,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub source_url: Option<String>,
}

pub(crate) async fn health(State(state): State<ServerState>) -> Json<HealthResponse> {
    let vault = state.vault.clone();
    let summary = tokio::task::spawn_blocking(move || vault.summary().ok().flatten())
        .await
        .unwrap_or(None);

    Json(HealthResponse {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
        vault_open: summary.is_some(),
        vault_id: summary.as_ref().map(|vault| vault.vault_id.to_string()),
        conversations: summary.as_ref().map_or(0, |vault| vault.conversations),
        messages: summary.as_ref().map_or(0, |vault| vault.messages),
        assets: summary.as_ref().map_or(0, |vault| vault.assets),
        uptime_ms: state.started_at.elapsed().as_millis() as u64,
    })
}

pub(crate) async fn ingest(
    State(state): State<ServerState>,
    payload: Result<Json<IngestConversationPayload>, JsonRejection>,
) -> Result<Json<IngestResponse>, ApiError> {
    let _permit = state
        .ingest_permits
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| ApiError::internal("ingest server is shutting down"))?;

    let Json(payload) = payload.map_err(json_rejection)?;
    payload.validate().map_err(ApiError::from)?;

    if !state.vault.is_open() {
        return Err(ApiError::conflict(
            "no vault is open; open a vault in the desktop app first",
        ));
    }

    // 1. Commit conversation text + local/inline/data:/pre-uploaded assets FIRST
    //    so slow or failing provider media URLs never block or lose text.
    let (local_prepared, remote_refs) = prepare_local_assets(&payload);
    let payload_arc = Arc::new(payload);

    let vault = state.vault.clone();
    let first_payload = Arc::clone(&payload_arc);
    let (target_vault_id, ingest_outcome, mut asset_report) =
        tokio::task::spawn_blocking(move || {
            vault.with_vault(|vault| {
                let vault_id = vault.meta().vault_id;
                let ingest = process_payload(vault.db(), &first_payload)?;
                let assets = if local_prepared.is_empty() {
                    AssetReport::default()
                } else {
                    persist_payload_assets(vault, &first_payload, &local_prepared)?
                };
                Ok((vault_id, ingest, assets))
            })
        })
        .await
        .map_err(|error| ApiError::internal(format!("ingest task failed: {error}")))??;

    state.notify_vault_changed();

    // 2. Download remote HTTP(S) assets concurrently and persist them to the
    //    same vault that received the conversation text.
    if !remote_refs.is_empty() {
        let remote_prepared = download_remote_assets(&state, remote_refs).await;
        let vault = state.vault.clone();
        let second_payload = Arc::clone(&payload_arc);

        let remote_report = tokio::task::spawn_blocking(move || {
            vault.with_vault(|vault| {
                if vault.meta().vault_id != target_vault_id {
                    return Ok(AssetReport {
                        failed: remote_prepared.len(),
                        errors: vec![
                            "vault changed before remote assets finished downloading".to_string()
                        ],
                        ..AssetReport::default()
                    });
                }
                persist_payload_assets(vault, &second_payload, &remote_prepared)
            })
        })
        .await
        .map_err(|error| ApiError::internal(format!("asset persist task failed: {error}")))??;

        asset_report.stored += remote_report.stored;
        asset_report.deduplicated += remote_report.deduplicated;
        asset_report.failed += remote_report.failed;
        asset_report.errors.extend(remote_report.errors);
        state.notify_vault_changed();
    }

    Ok(Json(IngestResponse {
        ingest: ingest_outcome,
        assets: asset_report,
    }))
}

pub(crate) async fn upload_asset(
    State(state): State<ServerState>,
    query: Result<Query<AssetUploadQuery>, QueryRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<StoredAsset>, ApiError> {
    let _permit = state
        .ingest_permits
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| ApiError::internal("ingest server is shutting down"))?;

    let Query(query) = query.map_err(|error| {
        ApiError::bad_request(format!(
            "invalid upload query parameters: {}",
            error.body_text()
        ))
    })?;
    let body = body.map_err(|error| {
        if error.status() == axum::http::StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::payload_too_large(format!(
                "asset exceeds the {} byte limit",
                state.max_asset_bytes
            ))
        } else {
            ApiError::bad_request(format!("could not read asset body: {}", error.body_text()))
        }
    })?;

    if body.is_empty() {
        return Err(ApiError::bad_request("asset body must not be empty"));
    }

    let mime_type = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("application/octet-stream")
        .to_string();

    let asset_type = match query
        .asset_type
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value) => AssetType::parse(value).ok_or_else(|| {
            ApiError::bad_request(format!(
                "unknown asset_type {value}; expected image, audio, video, document or code_artifact"
            ))
        })?,
        None => AssetType::from_mime(&mime_type),
    };

    let conversation_id = query.conversation_id.trim().to_string();
    if conversation_id.is_empty() {
        return Err(ApiError::bad_request("conversation_id is required"));
    }

    let direct_message_id = query
        .message_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let external_message_id = query
        .message_external_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let filename = query.filename.clone();
    let source_url = query.source_url.clone();
    let vault = state.vault.clone();

    let stored = tokio::task::spawn_blocking(move || {
        vault.with_vault(|vault| {
            conversation_platform_by_id(vault.db(), &conversation_id)?;

            let message_id = if let Some(message_id) = direct_message_id {
                Some(message_id)
            } else {
                match external_message_id {
                    Some(external_id) => Some(resolve_message_id(
                        vault.db(),
                        &conversation_id,
                        &external_id,
                    )?),
                    None => None,
                }
            };

            store_asset_bytes(
                vault.db(),
                vault.root(),
                NewAsset {
                    conversation_id: &conversation_id,
                    message_id: message_id.as_deref(),
                    asset_type,
                    mime_type: &mime_type,
                    original_filename: filename.as_deref(),
                    source_url: source_url.as_deref(),
                },
                &body,
            )
        })
    })
    .await
    .map_err(|error| ApiError::internal(format!("asset task failed: {error}")))??;

    state.notify_vault_changed();
    Ok(Json(stored))
}

pub(crate) async fn not_found() -> ApiError {
    ApiError::not_found("unknown ingest endpoint")
}

async fn download_remote_assets(
    state: &ServerState,
    remote_refs: Vec<(usize, usize, String, AssetType)>,
) -> Vec<PreparedAsset> {
    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_DOWNLOADS));
    let mut handles = Vec::with_capacity(remote_refs.len());

    for (message_index, asset_index, url, expected_type) in remote_refs {
        let downloader = Arc::clone(&state.downloader);
        let permits = Arc::clone(&semaphore);
        handles.push(tokio::spawn(async move {
            let _permit = permits.acquire_owned().await.ok();
            let content = match downloader
                .download_with_expected_type(&url, Some(expected_type))
                .await
            {
                Ok(downloaded) => PreparedAssetContent::Bytes {
                    bytes: downloaded.bytes,
                    mime_type: downloaded.content_type,
                },
                Err(error) => PreparedAssetContent::Failed(error.to_string()),
            };
            PreparedAsset {
                message_index,
                asset_index,
                content,
            }
        }));
    }

    let mut prepared = Vec::with_capacity(handles.len());
    for handle in handles {
        if let Ok(item) = handle.await {
            prepared.push(item);
        }
    }
    prepared
}

fn json_rejection(rejection: JsonRejection) -> ApiError {
    if rejection.status() == axum::http::StatusCode::PAYLOAD_TOO_LARGE {
        ApiError::payload_too_large("ingest payload is too large")
    } else {
        ApiError::bad_request(format!("invalid ingest payload: {}", rejection.body_text()))
    }
}
