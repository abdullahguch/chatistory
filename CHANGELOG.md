# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.2.5] - 2026-12-21

### Added

- **Local desktop AI app capture:** isolated watcher adapters for Claude Desktop
  (`local-agent-mode-sessions/` and `claude-code-sessions/` JSONL task
  transcripts, namespaced subagents and ignored `audit.jsonl`), ChatGPT Desktop
  (`conversations-*` profiles, plaintext v1 `.json`/`.data` plus AES-256-GCM
  decryption for v2/v3 via `CHATGPT_ENCRYPTION_KEY` or `0600` key files, with
  an actionable warning when a key is missing), Antigravity (`brain/*` transcript
  JSONL with rewind-safe branching, `conversation_summaries.db` metadata,
  thinking/tool rendering and local `file://` media assets) and Gemini Desktop
  encrypted-cache detection with a clear warning instead of a Keychain ACL
  bypass. Adapters run an initial scan when a vault opens and follow new or
  changed sessions live through the existing watcher manager.
- **Light and dark themes:** semantic theme tokens, system-aware default,
  persisted theme choice and a Sun/Moon toggle while preserving the existing
  dark palette.
- **Desktop source status:** watcher labels and guidance for Cursor, Claude
  Desktop, ChatGPT Desktop, Gemini Desktop and Antigravity, including
  actionable tooltips for encrypted-cache and missing-key warnings.

### Fixed

- Open and Create vault buttons now keep proper button padding in shared
  primary/ghost button styles.
- Visual and contrast polish across the sidebar, chat reader, search results,
  media preview, archive and vault panels in both themes.
- ChatGPT Desktop native parsing shares the bulk importer parser for `mapping`
  DAGs and flat `messages[]` files while preserving branches, and the
  ChatGPT importer now exposes native payload building for watcher reuse.
- Documented desktop watcher roots, environment overrides, ChatGPT Desktop key
  handling and the Gemini Desktop encryption limitation in `README.md` and
  `docs/local-sources.md`.

## [0.2.4] - 2026-12-20

### Added

- **Live Cursor watcher:** watches `state.vscdb` across `globalStorage/` and
  `workspaceStorage/*/` with `fullConversationHeadersOnly` ordering, ISO
  timestamps, object `thinking`, `toolFormerData` and `richText` extraction.
- **OpenCode v1.2+ SQLite support:** watches and ingests `opencode.db`
  alongside legacy `storage/{session,message,part}/*.json` stores.
- **Authenticated browser media upload:** extension fetches provider-protected
  media (including ChatGPT `file-service://` / `sediment://`) in page context
  and uploads bytes directly to `POST /v1/ingest/asset`.
- **SQLite schema migration v2:** rowid-keyed FTS5 triggers, asset lookup
  indexes (`idx_assets_conv_sha256`, `idx_assets_message`), and private-use
  snippet highlight markers (`\u{E000}` / `\u{E001}`).
- **Desktop reader polish:** `"chatistory:vault-updated"` live refresh, silent
  last-vault auto-open, branch-aware search highlight selection, conversation
  pagination (`Load more`), GFM Markdown table rendering and `frame-src blob:`
  CSP support for PDF previews.

### Fixed

- Non-destructive ingest updates preserve richer existing conversation/message
  fields and guard against cross-payload parent cycles; identical media bytes
  now attach cleanly to multiple messages and branches.
- Hardened HTTP bridge media downloader with manual redirect validation, SSRF
  IP range blocking, retries and concurrency limits; commits text before remote
  downloads.
- Fixed browser extension network hooks (`Request`/`FormData`/`Blob`/
  `ArrayBuffer` bodies, `EventSource`, `WebSocket`, aborted stream flush) and
  improved all tier-1 and long-tail web adapters (ChatGPT, Claude, Gemini,
  Grok, DeepSeek, Mistral, Perplexity, Copilot, Character.AI, Meta AI, Poe,
  Kimi, Pi, Z.ai, You.com, Qwen).
- Fixed Codex primary/fallback dedup collision, Aider turn role markers,
  `ReadOnlyDb::open_copy` WAL recovery, Gemini Takeout HTML/attachments,
  ChatGPT/Claude ZIP exports, LM Studio sibling branching, Open WebUI
  plain-string content, Cherry Studio v1/v2 imports and streaming/ZIP-bomb-safe
  `.aivault` export & deterministic merge.
- Fixed underscore italicization of `snake_case_identifiers` and preserved
  already-loaded conversations on transient refresh errors.
- Resolved `rustfmt` and `clippy --all-targets -- -D warnings` CI checks.

## [0.2.3] - 2026-12-19

### Added

- **One-click Gemini full history sync:** the extension lists every Gemini
  conversation through the `MaZiqc` RPC and fetches each complete conversation
  tree through the `hNvQHb` history API using the open tab's session, without
  opening background tabs. The popup button is now **Sync all conversations**.
- **`replace_messages` authoritative re-capture:** the shared contract and Rust
  ingest pipeline accept a top-level `replace_messages` boolean. When true, the
  backend prunes stored messages missing from the new snapshot, detaches stale
  parent links/assets and keeps FTS5 search triggers consistent. Complete Gemini
  history captures use it to clean up older fragmented captures.
- Gemini captures keep regeneration branches as sibling messages under the
  same user prompt, preserve user attachments and generated images, and use the
  full-size `lh3` image URL when no size suffix is present.
- Gemini URLs with an account prefix (`/u/<n>/app/<id>`) are recognized for link
  discovery and conversation IDs.

### Fixed

- Gemini capture no longer emits many spurious Assistant messages: streamed
  `StreamGenerate` frames are merged cumulatively per reply candidate instead of
  being stored as separate partial turns, and `hNvQHb` history turns are parsed
  structurally (prompt, candidates, selected branch, timestamps, model).
- Gemini RPC requests now send the session token, build label and `f.sid`,
  monotonic `_reqid` values (incremented by `100000`), XSRF headers and the
  required extension headers, with one retry on empty/throttled responses.

## [0.2.2] - 2026-12-19

### Added

- **Bulk capture in the browser extension:** the popup's **Capture all in this
  tab** button collects conversations from the active platform tab's history
  sidebar (auto-scrolling lazy-loaded lists, plus the ChatGPT/Claude list APIs)
  and captures them one by one in inactive background tabs with live progress
  and cancel support. Captures are idempotent, so re-running is safe.
- Background tabs that already ingested a conversation through the page-world
  network hook skip the DOM fallback, avoiding duplicate synthetic message IDs.

## [0.2.1] - 2026-12-19

- macOS releases are now Developer ID signed and notarized when the
  `APPLE_SIGNING_ENABLED` repository variable is `true` and the `APPLE_*`
  secrets are configured, so the DMG opens without a Gatekeeper prompt.
- Parser references and extension host docs cover the full 16-platform web
  capture set.

## [0.2.0] - 2026-12-16

Expands capture coverage from the Tier 1 sources to the rest of Tier 2 and the
first Tier 3 wave, and makes every platform id part of the shared contract.

### Added

- **Browser extension web chats (16 platforms):** ChatGPT, Claude, Gemini,
  Grok, DeepSeek, Mistral Le Chat, Qwen, Kimi, Z.ai/GLM, Poe, Meta AI, Microsoft
  Copilot, Perplexity, Pi, Character.AI and You.com, each with network parsing
  plus a DOM fallback.
  - Mistral keeps `versions[]` regenerations as sibling branches.
  - Qwen and Z.ai normalize id→message maps with native `parentId` trees.
  - Kimi reverses newest-first `ListMessages` and renders `blocks[]`.
  - Poe reads GraphQL Relay connections with microsecond timestamps.
  - Meta AI reads typed `UserMessage`/`AssistantMessage` edges and
    `sendMessageStream` envelopes.
  - Copilot, Perplexity, Pi, Character.AI and You.com merge streamed deltas
    into prompt/answer pairs.
- **Coding agent watchers and importers:** Aider, Continue.dev,
  Cline/Roo Code/Kilo Code and Codex CLI.
- **Local AI app watchers and importers:** LM Studio, Jan, Open WebUI,
  AnythingLLM and Cherry Studio (ZIP `data.json` v1–v5 or SQLite backups).
- **Chatbox importer** for session exports and `sessions/<id>.json` folders.
- **Cursor importer** for `state.vscdb` (`cursorDiskKV` composers/bubbles and
  the legacy `ItemTable` chat blob), opened read-only with WAL-safe snapshots.
- Platform ids `copilot`, `perplexity`, `pi`, `character_ai`, `you_com` and
  `chatbox` across the shared contract, Rust enum, labels and schema docs.
- Parser references for every new platform in `docs/platform-parsers.md` and
  the extension host table in `docs/browser-extension.md`.

### Changed

- macOS DMG docs now explain the Gatekeeper bypass for unsigned builds, and
  the release workflow passes optional `APPLE_*` signing/notarization secrets.
- Extension tests grew from 13 to 34 fixtures covering trees, regenerations,
  streaming merges, host mapping and malformed-payload isolation.

### Fixed

- Generic import prompt extraction recognizes Perplexity's `query_str` key.

## [0.1.0] - 2026-12-15

First tagged release: local-first vault, loopback ingest bridge, browser
extension for ChatGPT/Claude/Gemini/Grok, DeepSeek web capture, OpenCode and
Claude Code watchers, Codex CLI sessions, the ChatGPT/Claude/Gemini/Aider/
Continue bulk importers and the generic Markdown/JSON/JSONL/HTML importer.
