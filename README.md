<p align="center">
  <img src="app-icon.svg" alt="Chatistory logo" width="128" height="128" />
</p>

<h1 align="center">Chatistory</h1>

<p align="center"><strong>Local-first, privacy-preserving archive for your AI conversations.</strong></p>

<p align="center">
  <a href="https://github.com/abdullahguch/chatistory/actions/workflows/ci.yml">
    <img alt="CI" src="https://github.com/abdullahguch/chatistory/actions/workflows/ci.yml/badge.svg?branch=main" />
  </a>
  <a href="https://github.com/abdullahguch/chatistory/releases">
    <img alt="Release" src="https://img.shields.io/github/v/tag/abdullahguch/chatistory?label=release&color=e07a3a" />
  </a>
  <a href="LICENSE">
    <img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg" />
  </a>
  <a href="https://github.com/sponsors/abdullahguch">
    <img alt="Sponsor" src="https://img.shields.io/badge/Sponsor-%E2%9D%A4-ea4aaa?logo=githubsponsors&logoColor=white" />
  </a>
</p>

<p align="center">
  Chatistory captures conversations from <strong>ChatGPT, Claude, Gemini, Grok, DeepSeek,
  Mistral Le Chat, Qwen, Kimi, Z.ai, Poe, Meta AI, Microsoft Copilot, Perplexity, Pi,
  Character.AI, You.com, OpenCode, Claude Code, Codex CLI, Continue.dev, Cline/Roo Code/Kilo
  Code, Aider, LM Studio, Jan, Open WebUI, AnythingLLM, Cherry Studio, Chatbox and Cursor</strong>
  — including local **Claude Desktop**, **ChatGPT Desktop** and **Antigravity** sessions — plus
  any generic Markdown/JSON transcript into a single portable SQLite vault on your machine,
  with branch-aware reading, full-text search, media preservation and zero cloud telemetry.
</p>

- **100% local** — no cloud sync, no telemetry; listeners bind to `127.0.0.1` only.
- **Tree-aware** — edits and regenerations stay as branches (DAG), never flattened.
- **Portable** — one self-contained vault folder, with `.aivault` export and deterministic merge.
- **Media-safe** — ephemeral provider URLs are downloaded immediately into the vault's `assets/`.

---

## Quick start

**Prerequisites:** Node.js 20+, Rust stable (1.77.2+) with Cargo, and the
[Tauri v2 platform dependencies](https://v2.tauri.app/start/prerequisites/) for your OS.

```bash
npm install
npm run tauri:dev          # desktop app with Vite hot reload
npm run tauri:build        # packaged desktop app for the current platform
```

Build and verify the browser extension:

```bash
npm run typecheck:extension
npm run test:extension
npm run build:extension    # outputs extension/dist
```

> `cargo test` and `tauri build` embed `dist/` at compile time. Run `npm run build` once before
> your first Rust build.

---

## Feature overview

| Area | What it does |
| --- | --- |
| **Reader UI** | Three-pane layout: sidebar, conversation list + FTS5 search, branch-aware conversation reader |
| **Search** | SQLite FTS5 with `bm25` ranking, highlighted snippets, platform and conversation filters |
| **Media** | Image lightbox, audio/video players, PDF preview, code/text preview; SHA-256 deduplicated assets |
| **Vault** | Portable folder (`vault.db`, `vault.meta.json`, `assets/`), `.aivault` ZIP export & merge |
| **Ingestion** | Loopback HTTP bridge, browser extension, native file watchers, bulk archive importers |
| **Privacy** | Loopback-only server with bearer-token auth, constant-time comparison, no external sync |

### Capture sources

- **Browser extension** — ChatGPT, Claude, Gemini, Grok, DeepSeek, Mistral Le Chat, Qwen, Kimi,
  Z.ai, Poe, Meta AI, Microsoft Copilot, Perplexity, Pi, Character.AI and You.com (network
  interception + DOM fallback).
- **Native file watchers** — OpenCode, Claude Code, Codex CLI, Continue.dev, Cline/Roo/Kilo
  tasks, LM Studio chats, Jan threads, Open WebUI, AnythingLLM and Cursor databases, plus local
  Claude Desktop (JSONL task sessions), ChatGPT Desktop (plaintext profiles and encrypted
  v2/v3 profiles when a local key is supplied), Antigravity transcripts/summaries and plaintext
  Gemini-family sessions, updated live. Gemini Desktop's encrypted cache is detected and
  reported with guidance.
- **Bulk importers** — ChatGPT, Claude, Gemini Takeout, Aider, Continue.dev, Cline/Roo/Kilo,
  LM Studio, Jan, Open WebUI, AnythingLLM, Cherry Studio, Chatbox and Cursor history plus
  generic Markdown/JSON/JSONL/HTML logs.

---

## Architecture

```text
/
├── src/                      # React 19 + TypeScript + Vite + Tailwind CSS frontend
│   ├── components/
│   │   ├── layout/           # Sidebar, platform filters, vault tools
│   │   ├── chat/             # Conversation list, reader, branch switcher, Markdown renderer
│   │   ├── media/            # Image/audio/video/PDF/code previews
│   │   └── vault/            # Vault panel, ingest bridge, local sources, archive export/merge
│   ├── hooks/                # Vault state, asset blob loading
│   ├── lib/                  # Tauri IPC wrappers and formatting helpers
│   └── pages/                # Main vault page
├── src-tauri/                # Tauri v2 Rust backend
│   └── src/
│       ├── vault/            # Vault lifecycle, `.aivault` archive export/merge
│       ├── db/               # SQLite migrations, FTS5 search, reader queries
│       ├── ingest/           # Canonical ingestion pipeline, validation, asset downloader
│       ├── server/           # Loopback-only HTTP ingest bridge (axum)
│       ├── watchers/         # Native file watchers (coding tools + local AI apps)
│       └── importers/        # Bulk archive importers (provider exports + AI app backups)
├── extension/                # Manifest V3 browser extension (TypeScript + esbuild)
│   ├── src/
│   │   ├── background.ts     # Service worker: validation, dedup, loopback forwarding, badge
│   │   ├── content/          # MAIN-world network hooks, relays, per-platform adapters
│   │   └── popup/            # Connection config, status, manual DOM capture
│   ├── test/                 # Adapter normalization tests
│   └── build.mjs             # Bundles into extension/dist
├── packages/shared/          # Canonical ingest contract shared by Rust and TypeScript
├── docs/                     # API, parser, local-source and extension documentation
└── .github/workflows/        # Cross-platform release workflow
```

**Stack:** Tauri v2 (Rust) · React 19 · TypeScript · Vite · Tailwind CSS v4 · SQLite/FTS5
(`rusqlite` bundled) · `axum` · `notify` · `esbuild`.

---

## Vault layout

```text
MyVault/
├── vault.db
├── vault.meta.json
└── assets/
    └── <platform>/<conversation-id>/<sha256>.<ext>
```

- `vault.db` — SQLite in WAL mode with UUIDv7 primary keys and FTS5 search tables.
- `vault.meta.json` — vault identity, format/schema versions and timestamps.
- `assets/` — content-addressed media; only vault-relative paths are accepted (absolute and `..`
  paths fail validation).
- `Vault::create` refuses to overwrite an existing vault or orphaned `vault.db`.
- `Vault::validate` performs a non-destructive `PRAGMA quick_check`, version compatibility check
  and asset-path portability audit. `Vault::open` applies pending migrations and repairs a missing
  `assets/` directory.

---

## Core vault and ingestion pipeline

- **Canonical schema** — migrations execute [`docs/schema.sql`](docs/schema.sql), embedded at
  compile time, including the FTS5 virtual table and its four synchronization triggers.
- **Shared contract** — payload types mirror
  [`packages/shared/src/ingest-contract.ts`](packages/shared/src/ingest-contract.ts) in Rust `serde`
  structs.
- **Idempotent ingestion** — `process_payload()` upserts on `UNIQUE(platform, external_id)` and
  `UNIQUE(conversation_id, external_message_id)`, resolves parents in two passes and preserves
  branch structure via `parent_message_id`.
- **Malformed entries are isolated** — one broken record never crashes the pipeline or affects
  other conversations.
- **FTS5** — safe query tokenization, `bm25` ranking, snippets and filters. Bundled SQLite is
  compiled with `SQLITE_ENABLE_FTS5`; `PRAGMA recursive_triggers = ON` ensures conversation
  deletes cascade into messages and remove the matching FTS rows.

## Loopback bridge, assets and tray

- **Loopback HTTP bridge** (`src-tauri/src/server/`) — `axum` server bound strictly to `127.0.0.1`
  (default port `47821`). `ServerConfig::validate` refuses non-loopback addresses including
  `0.0.0.0` and `::`.
- **Bearer-token auth** — a 256-bit token from OS randomness is persisted with `0600` permissions
  in the app config directory. Every `/v1/*` route requires `Authorization: Bearer <token>`;
  comparison is constant-time. Preflight requests are answered without a token because browsers
  never send `Authorization` on preflight.
- **Endpoints**:
  - `GET /v1/health` — bridge status plus vault counters.
  - `POST /v1/ingest` — canonical conversation payload; ingests idempotently and persists inline,
    downloaded or pre-uploaded assets.
  - `POST /v1/ingest/asset` — raw media upload with SHA-256 deduplication.
- **Asset pipeline** (`src-tauri/src/ingest/assets.rs`) — downloads ephemeral provider URLs
  immediately, writes content-addressed files inside the vault, records vault-relative paths in
  SQLite and deduplicates identical bytes per conversation.
- **System tray** — closing the main window hides it so the ingest bridge keeps running;
  left-click restores, right-click offers **Show** / **Quit**, and macOS dock reopen restores the
  window.

Full request/response reference: [`docs/ingest-api.md`](docs/ingest-api.md).

## Local sources and bulk importers

- **Native file watchers** (`src-tauri/src/watchers/`) — `notify`-based recursive watchers start
  automatically when a vault opens and stop when it closes or the app exits. Events are debounced
  per path and re-read the whole affected session so branching trees and tool parts stay
  consistent. Malformed files are recorded in watcher status without stopping the watcher; missing
  session directories are retried until they appear.
  - **OpenCode** — reads `$OPENCODE_DATA_DIR` (or `~/Library/Application Support/opencode` on
    macOS, `~/.local/share/opencode` elsewhere): `storage/session`, `storage/message` and
    `storage/part` JSON files. Preserves reasoning as `thinking_markdown`, renders tool parts,
    resolves `parentID` links and stores inline `data:` file parts immediately.
  - **Claude Code** — tails `~/.claude/projects` (or `$CLAUDE_CONFIG_DIR`) `**/*.jsonl` logs, maps
    `uuid`/`parentUuid` branches, lifts `thinking` blocks into `thinking_markdown`, renders
    `tool_use`/`tool_result` blocks, resolves `summary` titles and stores base64 images in the
    vault.
  - **Codex CLI** — tails `~/.codex/sessions` (or `$CODEX_HOME/sessions`) `**/rollout-*.jsonl`
    logs: `response_item` messages, reasoning summaries (`summary_text` /
    `reasoning_text`), `function_call`/`function_call_output` tool blocks, inline data-URL
    screenshots and the session `cwd`/model. Injected environment context is stored as a system
    message, and older event-only rollouts are read from `event_msg` lines.
  - **Continue.dev** — watches `~/.continue/sessions` (or `$CONTINUE_CONFIG_DIR` /
    `$CONTINUE_GLOBAL_DIR`), reads `sessionId`, `title`, `workspaceDirectory` and `history[]`,
    renders `toolCalls`, and stores `data:` images. Sessions have no per-message timestamps, so
    the file mtime anchors the conversation.
  - **Cline / Roo Code / Kilo Code** — watches every installed editor's
    `User/globalStorage` (VS Code, Insiders, VSCodium, Cursor; override with
    `CHATISTORY_VSCODE_GLOBAL_STORAGE`). The extension folder selects the platform
    (`saoudrizwan.claude-dev`, `rooveterinaryinc.roo-cline`, `kilocode.kilo-code`), task
    folders are keyed by their id so running tasks update in place, `task_metadata.json`
    supplies model/workspace, and older `ui_messages.json`-only tasks are supported.
  - **LM Studio** — watches `conversations/**/*.conversation.json` under the home directory from
    `~/.lmstudio-home-pointer` / `$LMSTUDIO_HOME` (`~/.cache/lm-studio` or `~/.lmstudio` as
    fallbacks). Every regenerated `versions[]` entry becomes a sibling branch, `multiStep` steps
    split thinking/tool calls, and uploads in `user-files/` become vault assets.
  - **Jan** — reads `threads/<id>/thread.json` plus `messages.jsonl` under `$JAN_DATA_DIR`
    (macOS `~/Library/Application Support/Jan/data`, Windows `%APPDATA%/Jan/data`, Linux
    `$XDG_DATA_HOME/Jan/data`), unwrapping Jan's nested `{ text: { value } }` blocks.
  - **Open WebUI** — watches `webui.db` and reads both the normalized `chat_message` table and
    the legacy `chat` JSON tree (`history.messages` + `parentId`). The database is opened
    read-only, with a WAL-safe snapshot fallback, and a per-conversation watermark avoids
    re-ingesting the whole library on every write.
  - **AnythingLLM** — watches `anythingllm.db`, groups `workspace_chats` rows into the
    workspace's default conversation or a named `workspace_threads` thread, and renders
    `response` text, sources and model metadata.
  - **Cursor** — watches `User/globalStorage/state.vscdb` (and configured workspace DBs),
    reading `cursorDiskKV` composer/bubble rows with a legacy `ItemTable` fallback through a
    WAL-safe read-only snapshot.
  - **Claude Desktop** — scans `local-agent-mode-sessions/` and `claude-code-sessions/` under
    `~/Library/Application Support/Claude` (override `CHATISTORY_CLAUDE_DESKTOP_DIR`) for JSONL
    task transcripts, ignoring `audit.jsonl`, namespacing subagent ids and preserving branches
    and inline assets with the shared Claude Code parser.
  - **ChatGPT Desktop** — scans `conversations-*` profiles under
    `~/Library/Application Support/com.openai.chat` (override
    `CHATISTORY_CHATGPT_DESKTOP_DIR`). v1 `.json`/`.data` files are plaintext; v2/v3 profiles
    are AES-256-GCM encrypted and unlock only with a user-supplied key via
    `CHATGPT_ENCRYPTION_KEY` (base64 32 bytes) or a `0600` key file such as
    `~/.config/cass/chatgpt_key.bin`. Supports both `mapping` DAGs and flat `messages[]`, with an
    actionable warning when an encrypted profile has no key.
  - **Antigravity** — reads `~/.gemini/antigravity/brain/*/.system_generated/logs/transcript.jsonl`
    enriched by `conversation_summaries.db` (read via a WAL-safe snapshot). Preserves rewind
    branches from duplicate step indices, maps all transcript step types, renders thinking and
    tool calls, and attaches local `file://` media as vault assets.
  - **Gemini Desktop** — detects encrypted `ChatInfo2.store` caches under
    `~/Library/Caches/com.google.GeminiMacOS` and reports an actionable watcher warning instead
    of bypassing the macOS Keychain ACL restricted to `/Applications/Gemini.app`. Plaintext
    Gemini-family transcripts are captured through the Antigravity watcher, and Gemini Takeout
    exports via the bulk importer.
- **Bulk importers** (`src-tauri/src/importers/`) — every archive passes through the idempotent
  `process_payload` pipeline and records a per-run `ImportReport` (conversation, message, asset and
  skip counters plus a capped error list). Malformed entries are isolated.
  - **ChatGPT** `conversations.json` — preserves the `mapping` DAG including regenerated sibling
    answers, maps `image_asset_pointer`/`audio_asset_pointer` parts to asset references and
    extracts `metadata.thoughts` into `thinking_markdown`.
  - **Claude Web** `conversations.json` — maps `human`/`assistant` senders and `content[]` blocks
    (`thinking`, `tool_use`, `tool_result`, `text`), and stores attachment `extracted_content`
    inline or copies local archive files into the vault.
  - **Gemini Takeout** `MyActivity.json` — groups entries by conversation ID from `titleUrl`,
    strips the `Prompted ` prefix, converts HTML response bodies to Markdown and resolves locally
    attached media files.
  - **Aider** `.aider.chat.history.md` — parses `# aider chat started at …`, `> ` prompts and
    `#### ` answers (code-fence aware), keeps blockquotes inside answers, and derives a stable
    external id from the project folder so re-importing updates the same conversation.
  - **Continue.dev / Cline / Roo Code / Kilo Code** — reuse the watcher normalization for copied
    session stores, extension folders or single task folders; the VS Code agent importer filters
    to the selected platform.
  - **LM Studio / Jan / Open WebUI / AnythingLLM** — reuse the watcher parsers for copied
    conversation folders or database files; the SQLite importers read a read-only snapshot.
  - **Cherry Studio** — imports a v1–v5 backup ZIP (`data.json` with `indexedDB.topics`,
    `message_blocks` and inline/base64 `files`) or a v2 `cherrystudio.sqlite` / `cherry.db`
    (`topic` + `message` tables, including `database/cherry.db` inside v3 backups).
  - **Generic logs** (`local_llm`) — Markdown transcripts with role headings/labels, JSONL event
    logs, `{ messages: [...] }` / OpenAI `request`+`response` JSON, and HTML transcripts. Metadata
    records `format` and a best-effort `app` (Open WebUI, LM Studio, AnythingLLM, Cherry Studio,
    Chatbox, Jan).
- **Desktop UI** — the **Local sources** panel shows live watcher health/counters and imports an
  archive from an absolute path with a full report.

Details and environment overrides: [`docs/local-sources.md`](docs/local-sources.md). Platform
payload references: [`docs/platform-parsers.md`](docs/platform-parsers.md).

## Reader UI and portable archives

- **Three-pane layout** — sidebar with vault counters, platform filters and vault tools; middle
  pane with FTS5 search results and platform-filtered conversation list; right pane with the
  conversation reader.
- **Tree-aware reader** (`src/components/chat/ChatThread.tsx`) — reconstructs root-to-leaf paths
  from `parent_message_id`, renders sibling branch switchers (*Branch 1 of N*), reasoning traces,
  Markdown and copyable code blocks. Reader queries live in `src-tauri/src/db/reader.rs`
  (`get_conversation` Tauri command returns messages + assets).
- **Media viewers** (`src/components/media/MediaPreview.tsx`) — image lightbox, audio/video
  players, PDF/document previews and code/text previews. Bytes are read through the path-validated
  `read_asset` command (vault-relative `assets/**` only) and exposed as revocable object URLs.
- **Search** — FTS5 search with highlighted snippets and optional `platform` / `conversation_id`
  filters; clicking a hit opens the conversation and scrolls to the message.
- **Portable `.aivault` archive** (`src-tauri/src/vault/archive.rs`) — standard ZIP containing
  `manifest.json`, `vault.meta.json`, a checkpointed `vault.db` and `assets/**`.
  - `export_aivault(destination)` writes atomically via temp file + rename and appends `.aivault`
    when no extension is given.
  - `merge_aivault(source)` accepts an `.aivault` ZIP or another vault folder, verifies integrity
    and safe asset paths, matches conversations by `(platform, external_id)` and messages by
    external ID, preserves parent links, remaps colliding internal UUIDs, and deduplicates assets
    by `(conversation_id, sha256)` after SHA-256 verification. Re-merging the same archive is a
    no-op apart from asset dedup counters.
- **Vault tools** — the sidebar overlay exposes *Local sources*, *Export / merge archives* and
  *Vault & ingest bridge*.

## Browser extension bridge

Source lives in [`extension/`](extension) and builds into `extension/dist`. Full install and capture
details: [`docs/browser-extension.md`](docs/browser-extension.md).

- **Manifest V3** — page-world hooks (`content/<platform>-main.js`, `world: "MAIN"`) wrap `fetch`
  and `XMLHttpRequest` non-destructively at `document_start`; isolated relays
  (`content/<platform>.js`) validate network responses, normalize them and forward canonical
  ingestion payloads.
- **Per-platform adapters** (`extension/src/content/adapters/`):
  - **ChatGPT** — `/backend-api/conversation/<id>` mapping DAG, branches, image/audio asset
    pointers and attachment metadata.
  - **Claude** — `/api/organizations/.../chat_conversations/<id>` with `thinking` blocks,
    `tool_use`/`tool_result` and attachments/extracted content.
  - **Gemini** — `batchexecute` XSSI response decoding, `c_...`/`r_...` IDs, generated image URLs
    and prompt extraction from `f.req`.
  - **Grok** — full conversation JSON plus NDJSON/streaming chunks, response merging, generated
    images, file attachments and synthesized request prompts.
  - **DeepSeek** — `history_messages` responses: `REQUEST`/`RESPONSE` fragments, `THINK`
    reasoning, `SEARCH` result links, `FILE` attachments and native `parent_id` branch links;
    DOM fallback pairs each `.ds-markdown` answer with its prompt.
  - **Mistral Le Chat** — `/api/conversations/<id>` with `versions[]` regenerations kept as
    sibling branches under one parent, selected-version detection and model metadata.
  - **Qwen** — `/api/v2/chats/<id>` id→message map with native `parentId`, `content_list`
    image generation assets and SSE `/chat/completions` deltas for new chats.
  - **Kimi** — `ListMessages` newest-first reversal, `blocks[].text.content` Markdown, tool
    blocks, `create_time` timestamps and model inference from `kimiPlus` / `SCENARIO_*`.
  - **Z.ai (GLM)** — `chats/<id>` tree history plus `chat/completions` SSE deltas and
    `reasoning_content` thinking traces.
  - **Poe** — GraphQL Relay connections (`messagesConnection` / `chatOfMessage`), microsecond
    `creationTime`, `human` vs bot authors and `chat_break` filtering.
  - **Meta AI** — `conversation.messages.edges` with `UserMessage`/`AssistantMessage`
    renderers, `branchPath` ordering and `sendMessageStream` `composed_text` accumulation.
  - **Microsoft Copilot** — `/c/api/conversations/<id>` messages plus `/c/api/chat` NDJSON/SSE
    text events merged into one answer.
  - **Perplexity** — `/api/thread/<id>` `parent_uuid` entry chains with `markdown_block`
    answers and media, plus the growing `text` of `/rest/sse/perplexity_ask`.
  - **Pi** — `/api/conversations/<id>` history and cumulative `text` stream events with the
    conversation id from the closing event.
  - **Character.AI** — `/chat/history/msgs/user/` with `src__is_human` roles and
    `parent_msg_id`/`origin_id` links, plus `/chat/streaming/` candidate merging.
  - **You.com** — `streamingSearch` SSE `youChatToken` chunks appended into one answer.
  - Every adapter also exposes a **DOM fallback** used by the popup's *Capture conversation*
    button; malformed payloads are ignored and never crash the pipeline.
- **Service worker** (`extension/src/background.ts`) — validates payloads, deduplicates repeat
  captures for 5 minutes, POSTs only to `http://127.0.0.1:<port>/v1/ingest` with the configured
  bearer token, flashes the action badge and stores the last capture result.
- **Popup** — port (default `47821`), bearer token, automatic-capture toggle, *Test connection*
  (`/v1/health`), *Capture conversation* and last capture status.

**Load the unpacked extension:** open `chrome://extensions`, enable **Developer mode**, choose
**Load unpacked** and select `extension/dist`. Paste the token from the **Vault & ingest bridge**
panel, save, and press **Test connection**.

---

## Commands

| Command | Purpose |
| --- | --- |
| `npm run dev` | Vite dev server only |
| `npm run build` | TypeScript check + production frontend build (`dist/`) |
| `npm run tauri:dev` | Desktop app against the Vite dev server |
| `npm run tauri:build` | Packaged desktop app for the current platform |
| `npm run typecheck:extension` | Typecheck extension TypeScript |
| `npm run test:extension` | Extension adapter tests (`node --test` + esbuild) |
| `npm run build:extension` | Bundle extension into `extension/dist` |
| `npm test` | Full Rust test suite + extension adapter tests |
| `cargo fmt --manifest-path src-tauri/Cargo.toml --check` | Rust formatting check |
| `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings` | Rust lints |

## Installers and releases

`npm run tauri:build` produces native bundles for the current platform under
`src-tauri/target/release/bundle/` (on macOS: `.dmg` / `.app`; on Windows: `.msi` / `.exe`; on
Linux: `.deb` / `.AppImage`).

Cross-platform installers are built by
[`.github/workflows/release.yml`](.github/workflows/release.yml):

- Pushing a version tag (for example `git tag v0.2.5 && git push origin v0.2.5`) or running the
  workflow manually builds:
  - **macOS** — universal `.dmg` (Apple Silicon + Intel) on `macos-latest`.
  - **Linux** — `.deb` and `.AppImage` on `ubuntu-22.04`.
  - **Windows** — `.msi` (WiX) and `.exe` (NSIS) on `windows-latest`.
  - **Browser extension** — typechecked, tested and packaged as `chatistory-extension.zip`
    (`extension/dist`).

macOS signing and notarization are opt-in: set the `APPLE_SIGNING_ENABLED` repository variable to
`true` once the `APPLE_*` secrets hold a valid Developer ID `.p12` certificate, its password,
`APPLE_ID`, `APPLE_PASSWORD` (app-specific password) and `APPLE_TEAM_ID`. Without it the DMG is
unsigned and needs the Gatekeeper bypass described in [Install](#install).
- Tag builds create a **draft GitHub Release** with all installers and the extension zip attached.
  Manual runs upload the same files as workflow artifacts.
- macOS builds are unsigned unless signing secrets are configured. Add
  `APPLE_CERTIFICATE` (base64 `.p12`), `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`
  (`Developer ID Application: …`), `APPLE_ID`, `APPLE_PASSWORD` (app-specific password) and
  `APPLE_TEAM_ID` to the repository secrets to enable Developer ID signing and notarization;
  `KEYCHAIN_PASSWORD` may be any random string. Without them the DMG is still usable after the
  one-time Gatekeeper bypass below.

### macOS: “Apple could not verify …” when opening an unsigned build

Released DMGs are not notarized yet, so macOS quarantines the app after download. The app is
safe to run; macOS is only asking you to confirm the first launch manually.

1. Open the DMG and drag **Chatistory** into **Applications**.
2. Try to open Chatistory once and dismiss the warning (**Done**).
3. Open **System Settings → Privacy & Security**, scroll to the **Security** section and click
   **Open Anyway** next to the Chatistory message, then confirm with Touch ID / your password.
4. Launch Chatistory again and choose **Open** in the final confirmation.

On macOS 14 and earlier you can instead right-click (Control-click) the app and choose **Open**.
From a terminal, removing the quarantine flag works as well:

```bash
xattr -dr com.apple.quarantine /Applications/Chatistory.app
open /Applications/Chatistory.app
```

Future releases that are signed with a Developer ID and notarized will open without this step.

### Local builds and local signing

- **Signing is already off by default.** The release workflow only exports the Apple
  variables when the `APPLE_SIGNING_ENABLED` repository variable is `true`, so nothing has to be
  disabled to get an unsigned build.
- **Locally built apps are not quarantined.** `npm run tauri:build` writes the bundle to
  `src-tauri/target/release/bundle/`; because it never passed through a browser download, macOS
  opens it without the Gatekeeper prompt.
- **Ad-hoc signing** works for local use: `codesign --force --deep --sign - Chatistory.app`.
- **Self-signed certificate** (Keychain Access → Certificate Assistant → Create a Certificate,
  type *Code Signing*): sign with `codesign --force --deep --sign "Chatistory Dev" Chatistory.app`
  and mark it *Always Trust* in Keychain Access. It only satisfies your own machine — other Macs
  still see an untrusted developer, and a quarantined download still needs *Open Anyway* or the
  `xattr` removal above.
- **Notarization cannot be done for free.** It requires a paid Apple Developer Program
  membership and a Developer ID certificate; a free Apple ID can only produce development
  certificates that Gatekeeper rejects on other machines.

---

## Ingest bridge quick start

```bash
# The token is shown in the app's "Local ingest bridge" card (Vault & ingest bridge panel).
export CHATISTORY_TOKEN="<64 hex characters>"

curl http://127.0.0.1:47821/v1/health \
  -H "Authorization: Bearer $CHATISTORY_TOKEN"

curl -X POST http://127.0.0.1:47821/v1/ingest \
  -H "Authorization: Bearer $CHATISTORY_TOKEN" \
  -H "Content-Type: application/json" \
  --data @payload.json
```

The bridge stays up while the window is hidden in the tray. Quit from the tray menu to stop the
listener. If the port is already occupied, the app records the bind error and shows it in the
bridge card instead of crashing.

---

## Tests

| Test suite | Coverage |
| --- | --- |
| `src-tauri/tests/schema_migration.rs` | Schema/FTS5 migration and foreign-key cascades |
| `src-tauri/tests/fts_sync.rs` | FTS insert/update/delete/title synchronization and search |
| `src-tauri/tests/ingest_pipeline.rs` | Idempotency, branching trees and forward parents |
| `src-tauri/tests/vault_lifecycle.rs` | Vault creation, validation and portability guards |
| `src-tauri/tests/ingest_server.rs` | Loopback HTTP auth, CORS preflight, no-vault handling, idempotent ingestion, inline assets, source-URL downloads and SHA-256 upload deduplication |
| `src-tauri/tests/local_sources.rs` | OpenCode/Claude Code/Codex/Continue/VS Code agent adapters, real multi-root `notify` watcher pickup, LM Studio/Jan/Open WebUI/AnythingLLM/Cherry Studio imports, ChatGPT/Claude/Gemini/Aider/Continue/generic importer tests and malformed-entry isolation |
| `src-tauri/tests/reader_archive.rs` | Reader branching/assets queries, conversation-scoped search, `.aivault` export/merge, asset verification, raw-directory merge and idempotent re-merge |
| `extension/test/adapters.test.mjs` | Network normalization fixtures for all sixteen web platform adapters, streaming merges, host mapping and malformed-payload isolation |

Test fixtures live under `src-tauri/tests/fixtures/` and `extension/test/`.

---

## Documentation

- [`docs/ingest-api.md`](docs/ingest-api.md) — HTTP bridge endpoints and payload examples.
- [`docs/platform-parsers.md`](docs/platform-parsers.md) — platform payload references.
- [`docs/local-sources.md`](docs/local-sources.md) — watchers, importers and environment overrides.
- [`docs/browser-extension.md`](docs/browser-extension.md) — extension build, install, capture layers and troubleshooting.
- [`docs/schema.sql`](docs/schema.sql) — canonical SQLite schema.
