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

## 13. LM Studio (`<home>/conversations/**/*.conversation.json`)
- Home: `~/.lmstudio-home-pointer` (file containing the path), `LMSTUDIO_HOME`, else `~/.cache/lm-studio` or `~/.lmstudio`.
- Document: `{ name, createdAt, userLastMessagedAt, lastUsedModel, messages[] }`. Each `messages[]` entry is `{ currentlySelected, versions[] }`; versions are assistant regenerations / user edits and must become sibling branches under the same parent, with the selected version continuing the chain.
- Assistant `versions[]` may be `{ role, type: "multiStep", steps[] }`, where each step is `{ type: "contentBlock", style: { type: "thinking" }, content[] }`; step blocks include `text`, `toolCallRequest` (`name`, `parameters`), `toolCallResult` (`content`). Non-selected versions are retained as branches. Chat-template channel markers (`<|channel|>…<|message|>`) are stripped from text.
- User uploads: `{ type: "file", fileType: "image", fileIdentifier, name }` resolve to `<home>/user-files/<fileIdentifier>`.

## 14. Jan (`<data dir>/threads/<thread_id>/`)
- Data dir: macOS `~/Library/Application Support/Jan/data`, Windows `%APPDATA%/Jan/data`, Linux `$XDG_DATA_HOME/Jan/data` (legacy `~/jan/data`), override `JAN_DATA_DIR`.
- `thread.json`: `{ id, title, created, updated, model: { id } }` (epoch ms).
- `messages.jsonl`: one object per line — `{ id, role, created_at, content[] }`, optionally `metadata`, `status`. Older builds store a `messages.json` array instead. Text blocks nest the value: `{ "type": "text", "text": { "value": "…" } }` (not a plain string).

## 15. Open WebUI (`<data dir>/webui.db`)
- Data dir: `$DATA_DIR` in Docker (often `/app/backend/data`), `OPEN_WEBUI_DATA_DIR`, `~/.open-webui` or `~/open-webui`.
- `chat` table: `id`, `user_id`, `title`, `chat` (JSON), `created_at`, `updated_at` (epoch seconds), `meta`, `current_message_id`.
- Recent releases also normalize messages into `chat_message`: `chat_id`, `id`, `parent_id`, `role`, `content` (JSON), `model_id`, `files`, `created_at`. Prefer it when present; otherwise read `chat.chat.history.messages` (map or array) with `parentId` / `currentId`.
- Message `content` is JSON (string or block array). File references resolve through the `file` table (`id`, `path`, `filename`) under `uploads/`.
- Open the database read-only; if WAL recovery is needed, snapshot the DB with its `-wal`/`-shm` sidecars.

## 16. AnythingLLM (`<storage dir>/anythingllm.db`)
- Storage: macOS `~/Library/Application Support/anythingllm-desktop/storage`, Windows `%APPDATA%/anythingllm-desktop/storage`, Linux `$XDG_CONFIG_HOME/anythingllm-desktop/storage`; override `ANYTHINGLLM_STORAGE_DIR`.
- `workspace_chats`: `id`, `workspaceId`, `prompt`, `response` (JSON string), `include`, `user_id`, `thread_id`, `api_session_id`, `createdAt`, `lastUpdatedAt`.
- Group by `thread_id` (named conversation via `workspace_threads.name`) or, when `thread_id` is `NULL`, by workspace (default conversation, title from `workspaces.name`).
- `response` JSON: `{ text, sources[], metrics: { model }, attachments[] }`; sources render as a **Sources** list. Prisma datetime strings (`YYYY-MM-DD HH:MM:SS.fff +00:00`) are accepted.

## 17. Cherry Studio (backup ZIP / `data.json` / `cherrystudio.sqlite`)
- v1–v5 backup: ZIP with root `data.json` containing `{ version, localStorage, indexedDB }`. `indexedDB` holds `topics[]` (topic metadata and often `messages[]`), plus `message_blocks[]` (`messageId`, `type` = `main_text` / `code` / `thinking` / `error` / `image` / `citation`, `content`, `language`, `file`, `url`) and `files[]` (`id`, `name`, `origin_name`, `type`, `base64` or `content`).
- Topic metadata (name/timestamps/assistantId) also lives in Redux (`assistants[].topics[]`, `defaultAssistant.topics[]`); when only IndexedDB is exported, use `topics[].name`.
- v2 desktop SQLite: `Data/cherrystudio.sqlite` / `cherry.db` with `topic` and `message` tables. Messages have `parentId`, `topicId`, `role`, `createdAt` and `data` (AI SDK UI parts under `parts[]` or legacy `blocks[]`); a placeholder `root` message is skipped. v3 backups put the database under `database/cherry.db` inside the ZIP.
- Import-only: Cherry Studio has no bounded live store across versions.

## 18. Mistral Le Chat (`chat.mistral.ai`)
- Network: `GET /api/conversations/<id>` returns the conversation with `messages[]`. Assistant entries carry `versions[]` holding every regeneration; `selectedVersion` / `currentVersionIndex` (or a `selected` flag) marks the version shown in the UI.
- Each version continues the chain from the same parent, so regenerations are stored as sibling branches instead of being flattened. `id`, `createdAt`, `updatedAt` and `model` / `modelId` map directly onto the canonical conversation fields.
- DOM fallback keeps the rendered Markdown under the conversation id from `/chat/<id>`.

## 19. Qwen Chat (`chat.qwen.ai`)
- Network: `GET /api/v2/chats/<id>` returns `{ success, data: { chat: { id, title, history: { messages } } } }`. `messages` is an **id→message map**; each entry has `id`, `parentId`, `role`, `content` and epoch-**second** `timestamp`, so the native tree (including regenerated answers sharing one `parentId`) is preserved.
- Generated images appear in `content_list[]` as `{ phase: "image_gen", content: "<url>" }`; uploaded files keep `filename` / `content_type`.
- Streaming: `POST /api/v2/chat/completions?chat_id=<id>` returns OpenAI-style SSE deltas (`choices[].delta.content`) mixed with `{ data: { answer } }` snapshots; the request body supplies the prompt and `model`, producing a prompt/answer pair for new chats.
- DOM fallback mirrors the id from `/c/<id>`.

## 20. Kimi (`kimi.com`)
- Network: `POST /apiv2/kimi.gateway.chat.v1.ChatService/ListMessages` with `{ chat_id }` returns `{ messages[] }`, **newest-first**, so the adapter reverses it into chronological order. `GetChat` supplies `name` / `title` and timestamps.
- Message text lives in `blocks[].text.content` (type `TEXT`); tool blocks render as fenced JSON. `create_time` is epoch seconds. The model is inferred from `kimiPlus.name` or a `SCENARIO_*` value.
- DOM fallback covers `/chat/<id>` and `kimi.com/kimi/<id>`.

## 21. Z.ai / GLM (`chat.z.ai`)
- Network: `GET /api/v1/chats/<id>` (also `/api/v2/chats/<id>`) returns `{ data: { chat: { id, title, messages } } }`. `messages` may be an id→message map with `parentId`, matching the Qwen tree shape.
- Streaming: `POST /api/v2/chat/completions` emits SSE events such as `{ data: { delta: { content } } }` plus OpenAI-style `choices[].delta.content`; the request body gives `chat_id`, `model` and the prompt.
- Thinking deltas (`reasoning_content`) are stored in `thinking_markdown`; DOM fallback handles `/c/<id>`.

## 22. Poe (`poe.com`)
- Network: GraphQL only (`POST /api/gql_POST`). Conversation history arrives as a Relay connection: `data.chatOfBot.messagesConnection.edges[].node` or `data.chatOfMessage.chat`, with `messageId`, `author`, `text`, `state` and `creationTime` in **microseconds**.
- `author: "human"` maps to `user`; any other author (the bot display name) maps to `assistant`; `chat_break` nodes are dropped. `defaultBotObject.displayName` becomes `model_slug`. Poe has no native parent ids, so the adapter chains edges in order and preserves every branch the server returns.
- Answers stream over a WebSocket, which content scripts cannot observe; the DOM fallback (`/chat/<id>`) captures the rendered thread.

## 23. Meta AI (`meta.ai`)
- History: `POST /api/graphql` with `data.conversation.messages.edges[].node`, where `__typename` is `UserMessage` or `AssistantMessage` and `branchPath` orders the edges. User text is `userContent` / `originalUserPrompt`; assistant text is `contentRenderer.message.content` or `contentRenderer.unified_response.sections[].view_model.primitive.text`; timestamps are epoch ms (`createdAt` / `userCreatedAt`).
- Streaming: `sendMessageStream` replies are GraphQL envelopes per line — `{ data: { node: { user_message } } }` and `{ data: { node: { bot_response_message: { id, composed_text: { content[] }, streaming_state } } } }`. `composed_text.content[]` accumulates into the answer and the `id` prefix (`<conversationId>_<threadingId>_…`) yields the conversation id.
- DOM fallback uses `[data-message-type]` / `[data-message-id]` markers and the `/c|chat|prompt/<uuid>` path.

## 24. Chatbox (`chatboxai.app`)
- Import-only. Live sessions live in the renderer's IndexedDB, which no stable file layout exposes, so the importer reads Chatbox's own exports: a JSON array of sessions, a `{ "sessions": [...] }` wrapper, or a folder of `sessions/<id>.json` files.
- Session shape: `{ id, name, messages[], createdAt, updatedAt, model }`. Messages are `{ id, role, content, timestamp }`; `content` is either a Markdown string or a parts array (`image_url`, `text`), and images become vault assets.
- Chatbox stores no parent ids, so the importer chains messages in stored order and de-duplicates by message id.

## 25. Cursor (`state.vscdb`)
- Storage: `<User>/globalStorage/state.vscdb` (macOS `~/Library/Application Support/Cursor/`, Windows `%APPDATA%/Cursor/`, Linux `~/.config/Cursor/`).
- **0.45+**: table `cursorDiskKV` holds `composerData:<composerId>` (composer metadata and often an ordered `conversation[]`) and `bubbleId:<composerId>:<bubbleId>` (individual messages). Bubble `type` is `1` for the user and `2` for the assistant, `text` is Markdown, `createdAt` is epoch milliseconds and `timingInfo.clientStartTime` is the fallback.
- **Older**: table `ItemTable`, key `workbench.panel.aichat.view.aichat.chatdata` → `{ tabs: [{ id, chatTitle, bubbles: [{ type, text, timingInfo }] }] }`.
- Values may be TEXT or BLOB JSON. The database is opened read-only (and snapshotted with `-wal`/`-shm` when locked). Bubbles are ordered by `createdAt` because SQLite sorts the composite keys lexicographically.
- Cursor has no export flow, so this is import-only; no watcher is registered.

## 26. Microsoft Copilot (`copilot.microsoft.com`)
- Network: `GET /c/api/conversations/<id>` returns `{ conversationId, title, messages[] }` with `messageId`, `author` (`user` / `bot`), `text` and `createdAt`.
- Streaming: `POST /c/api/chat` emits NDJSON/SSE events. Text arrives in `text`, `delta` (string or `{ content }`), `message.text` or OpenAI-style `choices[].delta.content`; every shape is merged into one answer, and the request body (`conversationId`, `message`) supplies the id and prompt.
- DOM fallback covers `/chats/<id>`.

## 27. Perplexity (`perplexity.ai`)
- Network: `GET /api/thread/<id>` returns `{ thread_id, thread_title, entries[] }`. Entries form a `parent_uuid` chain: user turns carry `query_str`, answers carry `blocks[]` where `markdown_block.answer` is the Markdown and `media_block.media_items[]` holds generated images.
- Streaming: `POST /rest/sse/perplexity_ask` sends `{ backend_uuid, text, params }` events where `text` is the full answer so far, so the last value wins. The request body (`query_str`, `params.model_preference`) supplies the prompt and model.
- DOM fallback covers `/search/<id>`.

## 28. Pi (`pi.ai`)
- Network: `GET /api/conversations/<id>` returns `{ messages: [{ role, text }] }`; the closing stream event repeats the conversation id.
- Streaming: `POST /api/chat` SSE events carry cumulative `text` and finally `conversation.id`; the request body (`text`, `conversation_id`) supplies the prompt.
- DOM fallback covers `/talk/<id>`.

## 29. Character.AI (`character.ai`)
- Network: `POST /chat/history/msgs/user/?history_external_id=<id>` returns `messages[]` with `id`, `text`, `src__is_human` (user vs assistant), `src_char.name`, and optional `parent_msg_id` / `origin_id` links; the chat id comes from the query string.
- Streaming: `POST /chat/streaming/` sends SSE turns with `turn_key.chat_id`, `primary_candidate_id` and `candidates[].raw_content`; candidate text grows over the stream and the primary candidate wins.
- DOM fallback covers `/chat/<id>`. Hosts: `character.ai`, `plus.character.ai`, `neo.character.ai`.

## 30. You.com (`you.com`)
- Streaming: `GET /api/streamingSearch` (and `POST /api/chat`) send SSE events with `youChatToken` chunks; tokens are appended, while `youChatServerMessage.chatId` / `chatId` identify the conversation.
- The query string (`q`, `chatId`, `model`) or the request body supplies the prompt, id and model; there is no stable history endpoint, so the DOM fallback (`/chat/<id>`) covers reloaded conversations.
