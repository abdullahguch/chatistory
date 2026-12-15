# Platform Native Data Format Reference

## 1. OpenCode (`~/.local/share/opencode/`)
- Storage layout: Session metadata JSON files under `storage/session/<project_hash>/<session_id>.json` and message files under `storage/message/<session_id>/<msg_id>.json` (or SQLite `opencode.db` in newer versions).
- Extract: `session.id` -> `external_id`, `session.title` -> `title`, `session.directory` -> `workspace_path`, message parts (`text`, `tool-invocation`, `reasoning`) -> `content_markdown` and `thinking_markdown`.

## 2. Claude Code (`~/.claude/projects/**/*.jsonl`)
- Storage layout: Append-only JSONL files per session. Each line is a JSON object with `type` (`"user"`, `"assistant"`, `"summary"`), `uuid`, `parentUuid`, `timestamp`, and `message: { role, content, model }`.
- Map `uuid` -> `external_message_id` and `parentUuid` -> `external_parent_id`.

## 3. ChatGPT Web / Export (`conversations.json` & `/backend-api/conversation/<id>`)
- Tree structure: Uses a `mapping` dictionary (`Record<node_id, Node>`). Each node has `id`, `parent`, `children`, and `message` (`author.role`, `content.parts[]`, `create_time`, `metadata.model_slug`).
- Handle multimodal parts: `image_asset_pointer` (`file-service://...`) and `audio_asset_pointer` must emit `IngestAssetRef` items.

## 4. Claude Web / Export (`conversations.json` & `/api/organizations/.../chat_conversations/<id>`)
- Contains `uuid`, `name` (title), `chat_messages[]` where each item has `uuid`, `parent_message_uuid`, `sender` (`"human"` -> `"user"`, `"assistant"` -> `"assistant"`), `text`, `content[]` (including `thinking` blocks and `tool_use` / `artifacts`), and `attachments[]` / `files[]`.

## 5. Gemini Web & Google Takeout
- Web (`gemini.google.com` batchexecute RPC responses): Extract conversation ID (`c_...`), response ID (`r_...`), candidate text, generated image URLs (`lh3.googleusercontent.com/...`), and thinking traces.
- Takeout (`MyActivity.json`): Normalize prompt text, HTML/Markdown response body, and attached local media filenames.

## 6. Grok Web (`grok.com` / `x.com/i/grok`)
- Intercept `/rest/app-chat/conversations/<id>` and streaming `add_response` JSON chunks. Extract `responseId`, `parentResponseId`, `sender`, `message`, and `generatedImageUrls` / `fileAttachments`.