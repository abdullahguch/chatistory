//! Canonical ingestion pipeline.
//!
//! Every platform adapter (web extension, desktop watcher, bulk import, local
//! API) normalizes its native format into [`IngestConversationPayload`], which is
//! a strict mirror of `packages/shared/src/ingest-contract.ts`. The core pipeline
//! is platform-agnostic and idempotent.
//!
//! Phase 1 persists conversations and messages (including branching trees).
//! `IngestAssetRef`s are counted in [`IngestOutcome::pending_assets`] for the
//! Phase 2 media downloader, which writes the `assets/` table and files.

mod assets;
mod process;
mod types;

pub use assets::{
    conversation_platform_by_id, decode_data_url, persist_payload_assets, prepare_local_assets,
    resolve_message_id, store_asset_bytes, AssetReport, NewAsset, PreparedAsset,
    PreparedAssetContent, StoredAsset,
};
pub use process::{process_payload, process_payload_in_transaction};
pub use types::{
    AssetType, IngestAssetRef, IngestConversationPayload, IngestMessage, IngestOutcome,
    MessageRole, Platform, SourceType,
};
