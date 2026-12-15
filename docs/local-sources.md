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

Behaviour:

- Each adapter owns one `notify::RecommendedWatcher` and one worker thread. Events are
  filtered to relevant files (`storage/{session,message,part}/**/*.json` for OpenCode,
  `**/*.jsonl` for Claude Code and Codex, `sessions/*.json` for Continue.dev, and
  `<extension>/tasks/<task>/api_conversation_history.json` / `ui_messages.json` for the
  VS Code agents).
- An adapter may resolve several roots: `vscode_agents` watches every installed editor at once
  and reports the joined list, while the other adapters currently resolve a single root.
- Changes are debounced (~350 ms) and collapsed to one re-ingest per affected session/file,
  so editing an OpenCode part file re-reads the complete session tree.
- On attach, the worker performs a full initial scan of the root, then processes live events.
- Missing roots are reported as `running: false` with a waiting message and retried until the
  directory appears. If a watched root disappears the watcher detaches and retries.
- Watcher status (`watcher_status` command / `api.watcherStatus()`) reports per-adapter root,
  running flag, processed files, conversations/messages ingested, last event time and last error.
- Errors are isolated per session/file; a malformed JSONL line or part file never stops the
  watcher or affects other sessions.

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

## 2. Bulk importers

Entry point: `importers::import_export(platform, path, vault)` (Tauri command `bulk_import` /
`api.bulkImport(platform, path)`). `path` may be the extracted archive directory or the primary
JSON file itself. Supported platforms: `chatgpt`, `claude`, `gemini`, `aider`, `continue`,
`cline`, `roo_code`, `kilo_code` and `local_llm` (aliases `openai`, `anthropic`, `google`,
`takeout`, `continue_dev`, `roo`, `kilo`, `generic`). Imports use source type `bulk_import`.

Each run returns `ImportReport`:

- `conversationsSeen`, `conversationsImported`, `createdConversations`
- `messagesInserted`, `messagesUpdated`, `messagesUnchanged`
- `assetsStored`, `assetsDeduplicated`, `pendingAssets`
- `skipped`, `errors` (capped at 50 entries)

Safety limits: 512 MiB per JSON export file, 128 MiB per local asset file. JSON parse failure of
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
