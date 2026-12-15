# Platform Native Data Format Reference

## 1. OpenCode (`~/.local/share/opencode/`)
- Storage layout: Session metadata JSON files under `storage/session/<project_hash>/<session_id>.json` and message files under `storage/message/<session_id>/<msg_id>.json` (or SQLite `opencode.db` in newer versions).
- Extract: `session.id` -> `external_id`, `session.title` -> `title`, `session.directory` -> `workspace_path`, message parts (`text`, `tool-invocation`, `reasoning`) -> `content_markdown` and `thinking_markdown`.

## 2. Claude Code (`~/.claude/projects/**/*.jsonl`)
- Storage layout: Append-only JSONL files per session. Each line is a JSON object with `type` (`"user"`, `"assistant"`, `"summary"`), `uuid`, `parentUuid`, `timestamp`, and `message: { role, content, model }`.
- Map `uuid` -> `external_message_id` and `parentUuid` -> `external_parent_id`.

## 3. Codex CLI (`~/.codex/sessions/**/rollout-*.jsonl`)
- Storage layout: append-only JSONL per rollout under `sessions/YYYY/MM/DD/`. Each line is `{ timestamp, type, payload }` with `type` in `session_meta`, `turn_context`, `response_item`, `event_msg`.
- `session_meta.payload` carries `id`, `timestamp`, `cwd`, `originator`, `cli_version`; `turn_context.payload` carries `cwd` and `model`.
- `response_item.payload` is a Responses-API item: `message` (`role`, `content[]` of `input_text` / `output_text` / `input_image` / `input_audio`), `reasoning` (`summary[]` of `summary_text`, `content[]` of `reasoning_text`), `function_call` (`name`, `arguments`, `call_id`), `function_call_output` (`call_id`, `output`), `local_shell_call`, and `image_generation_call` (`result` base64).
- `event_msg.payload` duplicates user/agent messages (`user_message`, `agent_message`, `agent_reasoning`) and is used only when a rollout has no `response_item` messages.

## 4. DeepSeek Web (`chat.deepseek.com`)
- Network: `GET /api/v0/chat/history_messages?chat_session_id=<id>` returns `{ code, msg, data: { biz_data: { chat_session, chat_messages[] } } }`.
- `chat_session` yields `id`, `title`, `inserted_at`, `updated_at`, `current_message_id`; each `chat_messages[]` entry has numeric `id`, `parent_id`, `role` (`USER` / `ASSISTANT`), `inserted_at`, and `fragments[]`.
- Fragments: `REQUEST` / `RESPONSE` / `TEMPLATE_RESPONSE` (text), `THINK` (reasoning), `FILE` (`files[]` with `file_name`, `is_image`, optional URL), `SEARCH` (`results[]` with title/url). `parent_id` preserves regenerated sibling answers.
- DOM fallback: assistant Markdown lives in `.ds-markdown`; the preceding non-Markdown sibling element is treated as the user prompt.

## 5. ChatGPT Web / Export (`conversations.json` & `/backend-api/conversation/<id>`)
- Tree structure: Uses a `mapping` dictionary (`Record<node_id, Node>`). Each node has `id`, `parent`, `children`, and `message` (`author.role`, `content.parts[]`, `create_time`, `metadata.model_slug`).
- Handle multimodal parts: `image_asset_pointer` (`file-service://...`) and `audio_asset_pointer` must emit `IngestAssetRef` items.

## 6. Claude Web / Export (`conversations.json` & `/api/organizations/.../chat_conversations/<id>`)
- Contains `uuid`, `name` (title), `chat_messages[]` where each item has `uuid`, `parent_message_uuid`, `sender` (`"human"` -> `"user"`, `"assistant"` -> `"assistant"`), `text`, `content[]` (including `thinking` blocks and `tool_use` / `artifacts`), and `attachments[]` / `files[]`.

## 7. Gemini Web & Google Takeout
- Web (`gemini.google.com` batchexecute RPC responses): Extract conversation ID (`c_...`), response ID (`r_...`), candidate text, generated image URLs (`lh3.googleusercontent.com/...`), and thinking traces.
- Takeout (`MyActivity.json`): Normalize prompt text, HTML/Markdown response body, and attached local media filenames.

## 8. Grok Web (`grok.com` / `x.com/i/grok`)
- Intercept `/rest/app-chat/conversations/<id>` and streaming `add_response` JSON chunks. Extract `responseId`, `parentResponseId`, `sender`, `message`, and `generatedImageUrls` / `fileAttachments`.
## 9. Aider (`.aider.chat.history.md`, one per repository)
- Storage layout: Aider appends a Markdown transcript next to each repository. There is no global bounded directory, so this is import-only (no watcher).
- Structure: `# aider chat started at YYYY-MM-DD HH:MM:SS` opens a session (local wall-clock, parsed as UTC), `> ` prefixed blocks at a paragraph boundary are user prompts, `#### ` headings open assistant answers, and everything else (including fenced code and Markdown blockquotes inside an answer) belongs to the current turn.
- Map the project folder + history file name to a stable `external_id` so re-importing an updated history updates the same conversation; `workspace_path` points at the repository directory.

## 10. Continue.dev (`~/.continue/sessions/*.json`)
- Storage layout: one JSON document per chat plus an index file (`sessions.json`) that is not a session.
- Fields: `sessionId`, `title`, `workspaceDirectory`, `history[]` where each entry wraps a `message` (`role`, `content` as a string or block array of `text` / `image`, optional `toolCalls`, `model` / `modelTitle`).
- No per-message timestamps exist; the file modification time anchors `created_at` / `updated_at` and the history order defines the parent chain. Placeholder titles (`New Session`, `Untitled`, `New Chat`) fall back to the first prompt.

## 11. Cline / Roo Code / Kilo Code (`<editor>/User/globalStorage/<extension-id>/tasks/`)
- Storage layout: `<globalStorage>/<extension-id>/tasks/<task-id>/` containing `api_conversation_history.json`, `ui_messages.json` (older tasks) and `task_metadata.json`.
- Extension ids: `saoudrizwan.claude-dev` -> `cline`, `rooveterinaryinc.roo-cline` -> `roo_code`, `kilocode.kilo-code` -> `kilo_code` (`-nightly` style suffixes are accepted). Editors: VS Code, Insiders, VSCodium, Cursor.
- `api_conversation_history.json` is an Anthropic-style message array: `role` (`user` / `assistant`), `content[]` of `text`, `image` (`source.type` = `base64` or `url`), `tool_use`, `tool_result`.
- `task_metadata.json` provides `model_usage` (first key -> `model_slug`) and `environment_history[].cwd` (last value -> `workspace_path`). `ui_messages.json` (`say` / `ask` events: `text`, `completion_result`, `user_feedback`, `tool`) is the fallback when no API history exists.
- Numeric task ids are epoch milliseconds and double as `external_id`, so a task that keeps growing updates in place.

## 12. Generic logs (`local_llm`)
- Accepted shapes: `{ "messages": [...] }`, a bare array of role messages, an array of conversations, `{ request, response }` OpenAI pairs (including `choices[].message`), nested `conversation` / `chat` / `data` wrappers, JSONL event logs, Markdown transcripts with role headings or labels, and HTML transcripts converted to Markdown.
- Block arrays follow the OpenAI/Anthropic conventions: `text` / `input_text` / `output_text` / `markdown`, `thinking` / `reasoning`, `image_url` / `image` / `input_image`, `input_audio` / `audio`, `tool_use` / `tool_call` / `function_call`, `tool_result` / `function_call_output`.
- Provenance is stored in conversation metadata as `origin: generic_import`, `format` (`json` / `jsonl` / `markdown` / `html`) and an optional `app` guessed from the archive path (Open WebUI, LM Studio, AnythingLLM, Cherry Studio, Chatbox, Jan). This is the intended bucket for local AI apps whose export format changes often.
