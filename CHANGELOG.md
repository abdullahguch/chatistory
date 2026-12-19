# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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
