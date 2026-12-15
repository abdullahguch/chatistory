# Local Sources (Phase 3)

Phase 3 adds two local-only ingestion paths on top of the canonical pipeline. Both write
directly to the open vault, emit only vault-relative asset paths, and are idempotent through
`process_payload()`.

## 1. File watchers

Watchers are started by `AppState::ensure_watchers()` when a vault is created or opened and
stopped by `vault_close` / the Tauri `RunEvent::Exit` hook.

| Adapter | Default root | Override | Source type |
| --- | --- | --- | --- |
| `opencode` | macOS: `~/Library/Application Support/opencode` (if present), else `$XDG_DATA_HOME/opencode` / `~/.local/share/opencode` | `OPENCODE_DATA_DIR`, `XDG_DATA_HOME` | `desktop_watcher` |
| `claude_code` | `~/.claude/projects` | `CLAUDE_CONFIG_DIR` (root or its parent) | `desktop_watcher` |
| `codex` | `~/.codex/sessions` | `CODEX_HOME` (root or its `sessions` directory) | `desktop_watcher` |
| `continue_dev` | `~/.continue/sessions` | `CONTINUE_CONFIG_DIR` / `CONTINUE_GLOBAL_DIR` (root or its `sessions` directory) | `desktop_watcher` |
| `vscode_agents` | macOS: `~/Library/Application Support/{Code,Code - Insiders,VSCodium,Cursor}/User/globalStorage`; Linux: `$XDG_CONFIG_HOME` equivalents; Windows: `%APPDATA%` equivalents | `CHATISTORY_VSCODE_GLOBAL_STORAGE` (path list) | `desktop_watcher` |
| `lm_studio` | `~/.lmstudio-home-pointer` → that home, else `~/.cache/lm-studio`, else `~/.lmstudio` | `LMSTUDIO_HOME` | `desktop_watcher` |
| `jan` | macOS: `~/Library/Application Support/Jan/data`; Linux: `$XDG_DATA_HOME/Jan/data` or `~/jan/data`; Windows: `%APPDATA%/Jan/data` | `JAN_DATA_DIR` | `desktop_watcher` |
| `open_webui` | `~/.open-webui` / `~/open-webui` when it holds `webui.db` | `CHATISTORY_OPEN_WEBUI_DATA_DIR`, `OPEN_WEBUI_DATA_DIR` | `desktop_watcher` |
| `anythingllm` | macOS: `~/Library/Application Support/anythingllm-desktop/storage`; Linux: `$XDG_CONFIG_HOME/anythingllm-desktop/storage`; Windows: `%APPDATA%/anythingllm-desktop/storage` | `ANYTHINGLLM_STORAGE_DIR` | `desktop_watcher` |

Behaviour:

- Each adapter owns one `notify::RecommendedWatcher` and one worker thread. Events are
  filtered to relevant files (`storage/{session,message,part}/**/*.json` for OpenCode,
  `**/*.jsonl` for Claude Code and Codex, `sessions/*.json` for Continue.dev,
  `<extension>/tasks/<task>/api_conversation_history.json` / `ui_messages.json` for the
  VS Code agents, `conversations/**/*.conversation.json` for LM Studio,
  `threads/<id>/{thread.json,messages.jsonl}` for Jan, and `webui.db*` /
  `anythingllm.db*` for the SQLite sources).
- An adapter may resolve several roots: `vscode_agents` watches every installed editor at once
  and reports the joined list, while the other adapters currently resolve a single root.
- Changes are debounced (~350 ms) and collapsed to one re-ingest per affected session/file,
  so editing an OpenCode part file re-reads the complete session tree.
- On attach, the worker performs a full initial scan of the root, then processes live events.
  SQLite adapters keep a per-conversation `updated_at` watermark in memory so a WAL write that
  touches one chat does not re-ingest the entire library; a full scan still reads every row.
- Open WebUI and AnythingLLM databases are opened **read-only** with a busy timeout. If the live
  file is locked or needs WAL recovery, a snapshot of the database plus its `-wal`/`-shm`
  sidecars is copied to a temp directory and opened instead, so Chatistory never writes to
  another application's data.
- Missing roots are reported as `running: false` with a waiting message and retried until the
  directory appears. If a watched root disappears the watcher detaches and retries.
- Watcher status (`watcher_status` command / `api.watcherStatus()`) reports per-adapter root,
  running flag, processed files, conversations/messages ingested, last event time and last error.
- Errors are isolated per session/file; a malformed JSONL line, part file or database row never
  stops the watcher or affects other sessions.

### Normalization notes

- **OpenCode**: `session.id` → `external_id`, `session.title` → `title`,
  `session.directory` → `workspace_path`. Messages come from `storage/message/<session>/<id>.json`
  (or inline `parts[]`), parts from `storage/part/<message>/`. `text` parts become
  `content_markdown`, `reasoning`/`thinking` parts become `thinking_markdown`, `tool` parts are
  rendered as fenced JSON input/output blocks, and `file` parts with `data:` URLs or local paths
  are persisted as assets. Dangling `parentID` references are cleared.
- **Claude Code**: each JSONL object with `type: user | assistant | system` and a `message`
  object becomes a message; `uuid` → `external_message_id`, `parentUuid` → `external_parent_id`.
  `thinking` blocks become `thinking_markdown`, `tool_use`/`tool_result` become fenced Markdown,
  base64 image blocks are stored as assets, and `summary` lines choose the conversation title.
  Streaming lines sharing a `uuid` replace earlier snapshots.
- **Codex CLI**: rollout logs are read line by line. `session_meta` supplies `external_id`
  (`payload.id`), `workspace_path` (`cwd`), originator and CLI version; `turn_context` supplies
  `model_slug`. `response_item` lines become messages in log order: `message` (roles
  `user`/`assistant`/`system`/`developer`), `reasoning` summaries and content
  (`thinking_markdown` of the next assistant message), `function_call`/`local_shell_call` and
  their outputs (rendered as `tool` messages with fenced JSON/text), and
  `image_generation_call` results. Inline `data:` image/audio content is stored as vault assets;
  remote URLs are recorded for immediate download. Environment/user instruction context is kept
  as a `system` message, and rollouts that only contain `event_msg` user/agent messages are read
  as a fallback. Each message is linked to the previous line to preserve reading order.
- **Continue.dev**: one JSON document per session (`sessionId`, `title`,
  `workspaceDirectory`, `history[]`). `history[].message.content` accepts plain strings or
  block arrays (`text`, `image` with `data:` URLs or remote URLs); `toolCalls` render as
  fenced tool blocks. Sessions carry no per-message timestamps, so the file modification time
  anchors the conversation and `model`/`modelTitle` fills `model_slug`. Placeholder titles
  (`New Session`, `Untitled`…) fall back to the first prompt.
- **Cline / Roo Code / Kilo Code**: all three extensions share the
  `<globalStorage>/<extension-id>/tasks/<task>/` layout. The extension folder decides the
  platform (`saoudrizwan.claude-dev` → `cline`, `rooveterinaryinc.roo-cline` → `roo_code`,
  `kilocode.kilo-code` → `kilo_code`, including `-nightly`-style suffixes).
  `api_conversation_history.json` supplies Anthropic-style `text`/`image`/`tool_use`/
  `tool_result` blocks, `task_metadata.json` supplies `model_slug` (first `model_usage` key)
  and `workspace_path` (last `environment_history[].cwd`), and older tasks that only have
  `ui_messages.json` fall back to its `say`/`ask` events. Numeric task ids are used as
  `created_at` and as `external_id`, so appending to a running task updates in place.
- **LM Studio**: one `<home>/conversations/**/*.conversation.json` per chat. `name` → `title`,
  `createdAt`/`userLastMessagedAt` → timestamps, `lastUsedModel.identifier` → `model_slug`.
  Each `messages[]` entry is a turn with `versions[]` and `currentlySelected`; every version is
  ingested as a sibling branch under the same parent, while the selected version continues the
  main chain, so regenerations survive as a tree. Assistant answers of type `multiStep` are
  flattened from `steps[].contentBlock` (blocks styled `thinking` go to `thinking_markdown`,
  `toolCallRequest`/`toolCallResult` render as fenced blocks, chat-template channel markers are
  stripped). Uploaded images (`{ "type": "file", "fileType": "image", "fileIdentifier": … }`) are
  read from `<home>/user-files/` and stored as vault assets.
- **Jan**: `<data dir>/threads/<thread_id>/thread.json` plus `messages.jsonl` (older builds use
  `messages.json`). `id`/`title`/`created`/`updated`/`model.id` fill the conversation, each JSONL
  line is a message with `id`, `role`, `created_at` and `content[]` blocks; Jan nests text as
  `{ "type": "text", "text": { "value": … } }`, which is unwrapped into Markdown.
- **Open WebUI**: `webui.db` `chat` rows (`id`, `title`, `chat`, `created_at`, `updated_at`).
  Recent releases store one row per message in `chat_message` (`parent_id`, `role`, `content`,
  `model_id`, `created_at`, optional `files`); older releases keep the whole tree inside the
  `chat` JSON (`history.messages` + `parentId` / `currentId`). Both layouts are converted into
  the canonical tree, parents are emitted before children, and file references resolve through
  the `file` table (`path`) or `uploads/`. Titles like `New Chat` fall back to the first prompt.
- **AnythingLLM**: `anythingllm.db` `workspace_chats` rows (`prompt`, `response`, `thread_id`,
  `createdAt`). Rows without a `thread_id` form the workspace's default conversation; named
  `workspace_threads` are separate conversations and use their name as title (otherwise the
  workspace name). `response` is a JSON string with `text`, `sources[]` (rendered as a
  **Sources** list), `metrics.model` and optional `attachments`.
- **Cherry Studio**: import-only (no stable live store across versions). Accepts a v1–v5 backup
  ZIP/`data.json` (`indexedDB.topics`, `messages`/`message_blocks` of `main_text`, `code`,
  `thinking`, `error`, `image`, `citation`, and `files` with `base64`/`content`), or a v2 SQLite
  store (`cherrystudio.sqlite` / `cherry.db`, also inside a backup ZIP) with `topic` and
  `message` tables (`parentId`, `role`, `data` AI-SDK parts). Inline/base64 media is stored as a
  vault asset and the cherry placeholder `root` message is skipped.

## 2. Bulk importers

Entry point: `importers::import_export(platform, path, vault)` (Tauri command `bulk_import` /
`api.bulkImport(platform, path)`). `path` may be the extracted archive directory or the primary
JSON file itself. Supported platforms: `chatgpt`, `claude`, `gemini`, `aider`, `continue`,
`cline`, `roo_code`, `kilo_code`, `lm_studio`, `jan`, `open_webui`, `anythingllm`,
`cherry_studio`, `chatbox`, `cursor` and `local_llm` (aliases `openai`, `anthropic`, `google`,
`takeout`, `continue_dev`, `roo`, `kilo`, `lmstudio`, `open-webui`, `anything_llm`, `cherry`).
Imports use source type `bulk_import` for provider/AI-app archives; adapters that share a live
watcher parser (Continue.dev, Cline/Roo/Kilo, LM Studio, Jan, Open WebUI, AnythingLLM) keep the
`desktop_watcher` source type so provenance matches the watcher.

Each run returns `ImportReport`:

- `conversationsSeen`, `conversationsImported`, `createdConversations`
- `messagesInserted`, `messagesUpdated`, `messagesUnchanged`
- `assetsStored`, `assetsDeduplicated`, `pendingAssets`
- `skipped`, `errors` (capped at 50 entries)

Safety limits: 512 MiB per JSON export file (2 GiB per Cherry Studio ZIP and 512 MiB for its
`data.json`), 128 MiB per local asset file. JSON parse failure of
the primary file is returned as an error; per-conversation failures are recorded in `errors`
and counted in `skipped` while remaining entries still import.

### Archive formats

- **ChatGPT** (`conversations.json`): walks `mapping` nodes preserving `parent` links to the
  nearest ancestor with a message; handles `text`, `code`, `execution_output` and
  multimodal parts; `image_asset_pointer` / `audio_asset_pointer` / `video_asset_pointer` become
  asset references (`file-service://` pointers are reported as `pendingAssets` since bytes are
  not in the export); `metadata.thoughts` becomes `thinking_markdown`.
- **Claude Web** (`conversations.json`): `sender` `human` → `user`, `assistant` → `assistant`;
  `content[]` blocks `thinking`, `text`, `tool_use`, `tool_result`; attachments with
  `extracted_content` are stored inline as vault assets, otherwise local archive files matching
  `file_name` are copied if present.
- **Gemini Takeout** (`MyActivity.json`, found recursively if not at the archive root): only
  Gemini activity entries are imported; entries sharing a `/app/<id>` `titleUrl` are grouped
  into one conversation ordered by `time`; `title` has entities decoded and the `Prompted `
  prefix stripped; HTML in `description`/`response`/`details` is converted to Markdown
  (headings, paragraphs, lists, emphasis, links, images, `<pre><code>` fences, entities);
  attachment/media filenames are resolved inside the Takeout folder and stored when present,
  otherwise reported as pending.
- **Aider** (`.aider.chat.history.md`, found recursively up to 6 levels): the
  `# aider chat started at <timestamp>` header becomes `created_at` (interpreted as UTC),
  `> ` lines at a paragraph boundary become user prompts, `#### ` headings start assistant
  answers, and fenced code is parsed verbatim so `#` comments and `>` quotes inside code never
  start a turn. The external id is derived from the project folder plus file name, so
  re-importing an updated history updates the same conversation.
- **Continue.dev / Cline / Roo Code / Kilo Code**: the bulk importers reuse the exact
  normalization of the watchers above. Continue accepts a single session file, the
  `sessions/` directory or its parent; the VS Code agent importer accepts a copied
  `globalStorage` directory, one extension folder, its `tasks/` directory or a single task
  folder, and filters to the selected platform so importing Cline never pulls in Roo Code.
- **LM Studio**: accepts a single `*.conversation.json`, the `conversations/` directory or the
  LM Studio home directory. Parsing is shared with the watcher, so every `versions[]` entry is
  kept as a sibling branch and images in `user-files/` become vault assets.
- **Jan**: accepts a single thread folder, the `threads/` directory or the whole Jan `data`
  directory; `thread.json` + `messages.jsonl` are read together.
- **Open WebUI**: accepts `webui.db` or the data directory containing it (searched up to three
  levels deep). Uses a read-only snapshot, so importing from a running instance is safe.
- **AnythingLLM**: accepts `anythingllm.db` or the desktop `storage` directory containing it.
- **Cherry Studio**: accepts a backup ZIP, an extracted `data.json`, a `cherrystudio.sqlite` /
  `cherry.db` file, or a data folder containing one. Both the v1 IndexedDB export and the v2
  SQLite schema are supported; inline/base64 attachments are written to `assets/`.
- **Chatbox**: accepts a Chatbox session export (`sessions.json`, an array of sessions or a
  `{ "sessions": [...] }` wrapper) plus a folder of `sessions/<id>.json` files. Message
  `content` may be a string or a parts array (`text`, `image_url`), and messages are chained in
  file order because Chatbox keeps no native parent ids.
- **Cursor**: accepts `state.vscdb` (or the `User`/`globalStorage` folder containing it). Reads
  `cursorDiskKV` `composerData:<id>` + `bubbleId:<id>:<bubbleId>` rows first, then the legacy
  `ItemTable` `workbench.panel.aichat.view.aichat.chatdata` blob. Bubble `type` `1` is the user
  and `2` the assistant; a running Cursor never blocks the import because the database is
  opened read-only and snapshotted with its `-wal`/`-shm` sidecars when needed.
- **Generic logs** (`local_llm`): `.json` (`{ "messages": [...] }`, an array of role messages,
  arrays of conversations, `{ request, response }` pairs, nested `conversation`/`chat`/`data`
  wrappers), `.jsonl`/`.ndjson` (one chat-completion record per line or a flat list of role
  messages), `.md`/`.markdown`/`.txt` (heading, bold or label role markers such as `## User`,
  `**Assistant:**`, `User:`) and `.html`/`.htm` (converted to Markdown first). OpenAI-style
  `content` block arrays (`text`, `input_text`, `thinking`, `image_url`, `input_audio`,
  `tool_use`, `tool_result`) and `tool_calls` are rendered, base64 media becomes vault assets,
  and the conversation metadata records `origin: generic_import`, the detected `format` and a
  best-effort `app` (Open WebUI, LM Studio, AnythingLLM, Cherry Studio, Chatbox, Jan) when the
  archive path names one.

### Adding another importer

Create a module under `src-tauri/src/importers/`, build an
`IngestConversationPayload` (`source_type: BulkImport`), call `ingest_payload(vault, &payload,
&prepared_assets, &mut report)` and add the platform arm to `import_export`. Watcher adapters
follow the same pattern with `process_payload` + `persist_payload_assets` and `SourceType::DesktopWatcher`.
