/**
 * Canonical ingestion contract shared by the browser extension, the Tauri
 * frontend and the Rust backend (mirrored by `src-tauri/src/ingest/types.rs`).
 */
export * from "./ingest-contract";

import type { Platform, SourceType } from "./ingest-contract";

/** Only schema version currently accepted by the backend. */
export const INGEST_SCHEMA_VERSION = 1 as const;

export const PLATFORMS: readonly Platform[] = [
  "chatgpt",
  "claude",
  "gemini",
  "grok",
  "deepseek",
  "mistral",
  "qwen",
  "kimi",
  "zai",
  "poe",
  "meta_ai",
  "copilot",
  "perplexity",
  "pi",
  "character_ai",
  "you_com",
  "opencode",
  "claude_code",
  "codex",
  "aider",
  "continue_dev",
  "cline",
  "roo_code",
  "kilo_code",
  "lm_studio",
  "open_webui",
  "anythingllm",
  "cherry_studio",
  "jan",
  "chatbox",
  "cursor",
  "local_llm",
] as const;

export const SOURCE_TYPES: readonly SourceType[] = [
  "web_extension",
  "desktop_watcher",
  "bulk_import",
  "local_api",
] as const;
