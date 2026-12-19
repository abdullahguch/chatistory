use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::{ChatistoryError, Result};

/// Must match `packages/shared/src/ingest-contract.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Chatgpt,
    Claude,
    Gemini,
    Grok,
    Deepseek,
    Mistral,
    Qwen,
    Kimi,
    Zai,
    Poe,
    MetaAi,
    Copilot,
    Perplexity,
    Pi,
    CharacterAi,
    YouCom,
    Opencode,
    ClaudeCode,
    Codex,
    Aider,
    ContinueDev,
    Cline,
    RooCode,
    KiloCode,
    LmStudio,
    OpenWebUi,
    Anythingllm,
    CherryStudio,
    Jan,
    Chatbox,
    Cursor,
    LocalLlm,
}

impl Platform {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Chatgpt => "chatgpt",
            Self::Claude => "claude",
            Self::Gemini => "gemini",
            Self::Grok => "grok",
            Self::Deepseek => "deepseek",
            Self::Mistral => "mistral",
            Self::Qwen => "qwen",
            Self::Kimi => "kimi",
            Self::Zai => "zai",
            Self::Poe => "poe",
            Self::MetaAi => "meta_ai",
            Self::Copilot => "copilot",
            Self::Perplexity => "perplexity",
            Self::Pi => "pi",
            Self::CharacterAi => "character_ai",
            Self::YouCom => "you_com",
            Self::Opencode => "opencode",
            Self::ClaudeCode => "claude_code",
            Self::Codex => "codex",
            Self::Aider => "aider",
            Self::ContinueDev => "continue_dev",
            Self::Cline => "cline",
            Self::RooCode => "roo_code",
            Self::KiloCode => "kilo_code",
            Self::LmStudio => "lm_studio",
            Self::OpenWebUi => "open_webui",
            Self::Anythingllm => "anythingllm",
            Self::CherryStudio => "cherry_studio",
            Self::Jan => "jan",
            Self::Chatbox => "chatbox",
            Self::Cursor => "cursor",
            Self::LocalLlm => "local_llm",
        }
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceType {
    WebExtension,
    DesktopWatcher,
    BulkImport,
    LocalApi,
}

impl SourceType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WebExtension => "web_extension",
            Self::DesktopWatcher => "desktop_watcher",
            Self::BulkImport => "bulk_import",
            Self::LocalApi => "local_api",
        }
    }
}

impl fmt::Display for SourceType {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    System,
    User,
    Assistant,
    Tool,
}

impl MessageRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }
}

impl fmt::Display for MessageRole {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetType {
    Image,
    Audio,
    Video,
    Document,
    CodeArtifact,
}

impl AssetType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Document => "document",
            Self::CodeArtifact => "code_artifact",
        }
    }

    /// Best-effort classification for uploads that only provide a MIME type.
    pub fn from_mime(mime_type: &str) -> Self {
        let essence = mime_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();

        if essence.starts_with("image/") {
            Self::Image
        } else if essence.starts_with("audio/") {
            Self::Audio
        } else if essence.starts_with("video/") {
            Self::Video
        } else if matches!(
            essence.as_str(),
            "application/pdf"
                | "application/json"
                | "application/zip"
                | "text/csv"
                | "text/markdown"
                | "text/plain"
                | "text/html"
        ) {
            Self::Document
        } else {
            Self::CodeArtifact
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        let normalized = value.trim().to_ascii_lowercase();
        Some(match normalized.as_str() {
            "image" => Self::Image,
            "audio" => Self::Audio,
            "video" => Self::Video,
            "document" => Self::Document,
            "code_artifact" => Self::CodeArtifact,
            _ => return None,
        })
    }
}

impl fmt::Display for AssetType {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Mirrors `IngestAssetRef`. Phase 1 preserves these references on the payload
/// and reports them as pending; the Phase 2 downloader writes `assets/` rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IngestAssetRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_asset_id: Option<String>,
    pub asset_type: AssetType,
    pub mime_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_filename: Option<String>,
    /// Temporary/signed provider URL; downloaded immediately in Phase 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    /// Inline text for code artifacts / canvas documents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_text_content: Option<String>,
    /// Present when the bytes were already uploaded via the local API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IngestMessage {
    pub external_message_id: String,
    /// Provider-native parent ID for branching tree reconstruction.
    #[serde(default)]
    pub external_parent_id: Option<String>,
    pub role: MessageRole,
    pub content_markdown: String,
    #[serde(default)]
    pub thinking_markdown: Option<String>,
    #[serde(default)]
    pub model_slug: Option<String>,
    /// Unix epoch milliseconds.
    pub created_at: i64,
    #[serde(default)]
    pub assets: Vec<IngestAssetRef>,
    #[serde(default)]
    pub raw_payload_json: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IngestConversationPayload {
    /// Contract literal `1`. Older/newer adapters are rejected explicitly.
    pub schema_version: u32,
    pub platform: Platform,
    pub source_type: SourceType,
    pub external_id: String,
    pub title: String,
    #[serde(default)]
    pub model_slug: Option<String>,
    #[serde(default)]
    pub workspace_path: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub metadata: serde_json::Map<String, serde_json::Value>,
    /// Complete authoritative snapshot: prune stored messages not in `messages`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replace_messages: bool,
    pub messages: Vec<IngestMessage>,
}

/// Result of a single idempotent ingestion pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IngestOutcome {
    pub conversation_id: String,
    pub created_conversation: bool,
    pub inserted_messages: usize,
    pub updated_messages: usize,
    pub unchanged_messages: usize,
    /// Asset refs handed to the Phase 2 media downloader.
    pub pending_assets: usize,
    /// Parents that were not part of this payload or the vault yet.
    pub unresolved_parents: usize,
}

impl IngestConversationPayload {
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != 1 {
            return Err(ChatistoryError::InvalidPayload(format!(
                "unsupported schema_version {}; expected 1",
                self.schema_version
            )));
        }

        if self.external_id.trim().is_empty() {
            return Err(ChatistoryError::InvalidPayload(
                "external_id must not be empty".to_string(),
            ));
        }
        if self.external_id.len() > 1024 {
            return Err(ChatistoryError::InvalidPayload(
                "external_id is too long".to_string(),
            ));
        }
        if self.created_at < 0 || self.updated_at < 0 {
            return Err(ChatistoryError::InvalidPayload(
                "timestamps must be non-negative Unix epoch milliseconds".to_string(),
            ));
        }

        let mut message_ids = HashSet::with_capacity(self.messages.len());
        let mut parent_links: HashMap<&str, &str> = HashMap::new();

        for message in &self.messages {
            if message.external_message_id.trim().is_empty() {
                return Err(ChatistoryError::InvalidPayload(
                    "message external_message_id must not be empty".to_string(),
                ));
            }
            if message.external_message_id.len() > 1024 {
                return Err(ChatistoryError::InvalidPayload(format!(
                    "message id {} is too long",
                    message.external_message_id
                )));
            }
            if message.created_at < 0 {
                return Err(ChatistoryError::InvalidPayload(format!(
                    "message {} has a negative timestamp",
                    message.external_message_id
                )));
            }
            if !message_ids.insert(message.external_message_id.as_str()) {
                return Err(ChatistoryError::InvalidPayload(format!(
                    "duplicate message external_message_id: {}",
                    message.external_message_id
                )));
            }

            if let Some(parent) = message.external_parent_id.as_deref() {
                if parent.trim().is_empty() {
                    return Err(ChatistoryError::InvalidPayload(format!(
                        "message {} has an empty parent id",
                        message.external_message_id
                    )));
                }
                if parent == message.external_message_id {
                    return Err(ChatistoryError::InvalidPayload(format!(
                        "message {} cannot be its own parent",
                        message.external_message_id
                    )));
                }
                parent_links.insert(message.external_message_id.as_str(), parent);
            }
        }

        // Detect cycles among parent links that are present in this payload.
        // Links to pre-existing vault messages are resolved during upsert.
        for start in parent_links.keys() {
            let mut visited = HashSet::new();
            let mut cursor = Some(*start);

            while let Some(node) = cursor {
                if !visited.insert(node) {
                    return Err(ChatistoryError::InvalidPayload(format!(
                        "cycle detected in message tree at {node}"
                    )));
                }
                cursor = parent_links.get(node).copied();
            }
        }

        Ok(())
    }

    pub fn metadata_json(&self) -> Result<String> {
        let value = serde_json::Value::Object(self.metadata.clone());
        serde_json::to_string(&value).map_err(ChatistoryError::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn payload_with(messages: Vec<IngestMessage>) -> IngestConversationPayload {
        IngestConversationPayload {
            schema_version: 1,
            platform: Platform::Chatgpt,
            source_type: SourceType::WebExtension,
            external_id: "conv-1".to_string(),
            title: "Test".to_string(),
            model_slug: None,
            workspace_path: None,
            created_at: 1,
            updated_at: 2,
            metadata: serde_json::Map::new(),
            replace_messages: false,
            messages,
        }
    }

    fn message(id: &str, parent: Option<&str>) -> IngestMessage {
        IngestMessage {
            external_message_id: id.to_string(),
            external_parent_id: parent.map(str::to_string),
            role: MessageRole::User,
            content_markdown: "hello".to_string(),
            thinking_markdown: None,
            model_slug: None,
            created_at: 1,
            assets: Vec::new(),
            raw_payload_json: None,
        }
    }

    #[test]
    fn deserializes_the_shared_contract_shape() {
        let raw = json!({
            "schema_version": 1,
            "platform": "claude_code",
            "source_type": "desktop_watcher",
            "external_id": "session-1",
            "title": "Refactor",
            "model_slug": "claude-sonnet-4",
            "workspace_path": "/code/app",
            "created_at": 1700000000000_i64,
            "updated_at": 1700000001000_i64,
            "metadata": { "project": "app" },
            "messages": [
                {
                    "external_message_id": "u1",
                    "role": "user",
                    "content_markdown": "Fix it",
                    "created_at": 1700000000000_i64
                },
                {
                    "external_message_id": "a1",
                    "external_parent_id": "u1",
                    "role": "assistant",
                    "content_markdown": "Done",
                    "thinking_markdown": "reasoning",
                    "created_at": 1700000001000_i64,
                    "assets": [{
                        "asset_type": "image",
                        "mime_type": "image/png",
                        "source_url": "https://example.test/signed.png"
                    }]
                }
            ]
        });

        let payload: IngestConversationPayload = serde_json::from_value(raw).unwrap();
        payload.validate().unwrap();
        assert_eq!(payload.platform, Platform::ClaudeCode);
        assert_eq!(payload.source_type, SourceType::DesktopWatcher);
        assert_eq!(payload.messages.len(), 2);
        assert_eq!(
            payload.messages[1].external_parent_id.as_deref(),
            Some("u1")
        );
        assert_eq!(payload.messages[1].assets.len(), 1);
        assert_eq!(payload.messages[1].role, MessageRole::Assistant);
    }

    #[test]
    fn rejects_self_parents_and_cycles() {
        let self_parent = payload_with(vec![message("a", Some("a"))]);
        assert!(self_parent.validate().is_err());

        let cycle = payload_with(vec![message("a", Some("b")), message("b", Some("a"))]);
        assert!(cycle.validate().is_err());
    }

    #[test]
    fn rejects_duplicate_ids() {
        let payload = payload_with(vec![message("a", None), message("a", None)]);
        assert!(payload.validate().is_err());
    }

    #[test]
    fn rejects_unknown_schema_version() {
        let mut payload = payload_with(Vec::new());
        payload.schema_version = 2;
        assert!(payload.validate().is_err());
    }
}
