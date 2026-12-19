export type Platform =
  | 'chatgpt'
  | 'claude'
  | 'gemini'
  | 'grok'
  | 'deepseek'
  | 'mistral'
  | 'qwen'
  | 'kimi'
  | 'zai'
  | 'poe'
  | 'meta_ai'
  | 'copilot'
  | 'perplexity'
  | 'pi'
  | 'character_ai'
  | 'you_com'
  | 'opencode'
  | 'codex'
  | 'claude_code'
  | 'aider'
  | 'continue_dev'
  | 'cline'
  | 'roo_code'
  | 'kilo_code'
  | 'lm_studio'
  | 'open_webui'
  | 'anythingllm'
  | 'cherry_studio'
  | 'jan'
  | 'chatbox'
  | 'cursor'
  | 'local_llm';

export type SourceType =
  | 'web_extension'
  | 'desktop_watcher'
  | 'bulk_import'
  | 'local_api';

export type MessageRole = 'system' | 'user' | 'assistant' | 'tool';

export type AssetType =
  | 'image'
  | 'audio'
  | 'video'
  | 'document'
  | 'code_artifact';

export interface IngestAssetRef {
  external_asset_id?: string;
  asset_type: AssetType;
  mime_type: string;
  original_filename?: string;
  /** Temporary/signed URL to download immediately on backend, or omitted if uploaded via /v1/ingest/asset */
  source_url?: string;
  /** Optional inline text content for code artifacts / canvas documents */
  inline_text_content?: string;
  /** Pre-computed SHA-256 if already uploaded via multipart endpoint */
  sha256?: string;
}

export interface IngestMessage {
  external_message_id: string;
  /** Provider's native parent message ID for branching tree reconstruction */
  external_parent_id?: string | null;
  role: MessageRole;
  content_markdown: string;
  thinking_markdown?: string | null;
  model_slug?: string | null;
  created_at: number; // Unix epoch ms
  assets?: IngestAssetRef[];
  raw_payload_json?: string;
}

export interface IngestConversationPayload {
  schema_version: 1;
  platform: Platform;
  source_type: SourceType;
  external_id: string;
  title: string;
  model_slug?: string | null;
  workspace_path?: string | null;
  created_at: number; // Unix epoch ms
  updated_at: number; // Unix epoch ms
  metadata?: Record<string, unknown>;
  /**
   * When true, the payload is a complete authoritative snapshot of the
   * conversation and the backend prunes stored messages missing from it.
   * Used when a browser extension re-captures a conversation via its history
   * API to remove stale fragmented messages from earlier captures.
   */
  replace_messages?: boolean;
  messages: IngestMessage[];
}