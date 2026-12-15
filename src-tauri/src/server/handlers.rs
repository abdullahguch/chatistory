use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, JsonRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::http::header::CONTENT_TYPE;
use axum::http::HeaderMap;
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::ingest::{
    conversation_platform_by_id, persist_payload_assets, process_payload, resolve_message_id,
    store_asset_bytes, AssetReport, AssetType, IngestConversationPayload, IngestOutcome, NewAsset,
    PreparedAsset, PreparedAssetContent, StoredAsset,
};

use super::error::ApiError;
use super::ServerState;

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
    let Json(payload) = payload.map_err(json_rejection)?;
    payload.validate().map_err(ApiError::from)?;

    if !state.vault.is_open() {
        return Err(ApiError::conflict(
            "no vault is open; open a vault in the desktop app first",
        ));
    }

    let prepared = prepare_assets(&state, &payload).await;
    let vault = state.vault.clone();

    let response = tokio::task::spawn_blocking(move || {
        vault.with_vault(|vault| {
            let ingest = process_payload(vault.db(), &payload)?;
            let assets = persist_payload_assets(vault, &payload, &prepared)?;
            Ok(IngestResponse { ingest, assets })
        })
    })
    .await
    .map_err(|error| ApiError::internal(format!("ingest task failed: {error}")))??;

    Ok(Json(response))
}

pub(crate) async fn upload_asset(
    State(state): State<ServerState>,
    query: Result<Query<AssetUploadQuery>, QueryRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<StoredAsset>, ApiError> {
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

    let message_id = {
        let database = state.vault.clone();
        let conversation = conversation_id.clone();
        let direct = query.message_id.clone();
        let external = query.message_external_id.clone();

        tokio::task::spawn_blocking(move || {
            database.with_vault(|vault| {
                conversation_platform_by_id(vault.db(), &conversation)?;

                if let Some(message_id) = direct {
                    return Ok(Some(message_id));
                }
                match external {
                    Some(external_id) => {
                        resolve_message_id(vault.db(), &conversation, external_id.trim()).map(Some)
                    }
                    None => Ok(None),
                }
            })
        })
        .await
        .map_err(|error| ApiError::internal(format!("asset task failed: {error}")))??
    };

    let vault = state.vault.clone();
    let conversation = conversation_id.clone();
    let filename = query.filename.clone();
    let source_url = query.source_url.clone();

    let stored = tokio::task::spawn_blocking(move || {
        vault.with_vault(|vault| {
            store_asset_bytes(
                vault.db(),
                vault.root(),
                NewAsset {
                    conversation_id: &conversation,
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

    Ok(Json(stored))
}

pub(crate) async fn not_found() -> ApiError {
    ApiError::not_found("unknown ingest endpoint")
}

async fn prepare_assets(
    state: &ServerState,
    payload: &IngestConversationPayload,
) -> Vec<PreparedAsset> {
    let mut prepared = Vec::new();

    for (message_index, message) in payload.messages.iter().enumerate() {
        for (asset_index, asset) in message.assets.iter().enumerate() {
            let content = if let Some(text) = &asset.inline_text_content {
                PreparedAssetContent::Bytes {
                    bytes: text.as_bytes().to_vec(),
                    mime_type: None,
                }
            } else if let Some(sha256) = &asset.sha256 {
                PreparedAssetContent::PreUploaded {
                    sha256: sha256.clone(),
                }
            } else if let Some(url) = &asset.source_url {
                match state.downloader.download(url).await {
                    Ok(downloaded) => PreparedAssetContent::Bytes {
                        bytes: downloaded.bytes,
                        mime_type: downloaded.content_type,
                    },
                    Err(error) => PreparedAssetContent::Failed(error.to_string()),
                }
            } else {
                PreparedAssetContent::Failed(
                    "asset has no source_url, inline_text_content or sha256".to_string(),
                )
            };

            prepared.push(PreparedAsset {
                message_index,
                asset_index,
                content,
            });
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
