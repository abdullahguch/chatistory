# Browser Extension Bridge

The Chatistory browser extension captures ChatGPT, Claude, Gemini, Grok,
DeepSeek, Mistral Le Chat, Qwen, Kimi, Z.ai, Poe and Meta AI conversations and
writes them to the local vault through the loopback-only ingest bridge. It never
contacts any server other than `127.0.0.1`.

## Build and load

```bash
npm install
npm run typecheck:extension
npm run test:extension
npm run build:extension     # outputs extension/dist
```

Load the built extension as an unpacked extension:

1. Open `chrome://extensions` (or `brave://extensions` / `edge://extensions`).
2. Enable **Developer mode**.
3. Choose **Load unpacked** and select `extension/dist`.
   - The source manifest lives at `extension/manifest.json`; the build copies it
     into `extension/dist` with bundle-relative script paths.

After changing sources, rebuild and press **Reload** on the extension card,
then reload any open AI conversation tab so the content scripts re-inject.

## Configure

1. Start the Chatistory desktop app, open or create a vault, and expand the
   **Vault & bridge** panel in the sidebar.
2. Copy the generated 64-character bearer token.
3. Open the Chatistory extension popup, paste the token, keep the port at
   `47821` unless the bridge shows a different loopback port, enable automatic
   capture, and press **Save**.
4. Press **Test connection**. A reachable bridge with an open vault reports the
   conversation/message counters.
5. Use **Capture conversation** to capture the currently visible conversation.
   On Gemini the extension fetches the complete conversation history through the
   web history API; other platforms use their network response or DOM fallback.

If a port is already occupied, the desktop app shows the bind error in the
bridge panel; set the popup's port to the bridge's actual listening port.

## Capture layers

### 1. Page-world network hook (`content/<platform>-main.js`)

Runs at `document_start` in the page's `MAIN` world and wraps `fetch` and
`XMLHttpRequest` non-destructively. For URLs matching the platform's API
patterns it clones the response (and keeps the request body for streaming
prompts) and posts it to the isolated world via `window.postMessage`. The page's
own response stream is never consumed or altered.

### 2. Isolated relay and adapter (`content/<platform>.js`)

Runs in the extension's isolated world, validates message origin/shape, asks the
platform adapter to match and normalize the response into canonical
`IngestConversationPayload` objects, and forwards them to the service worker.

Adapters live in `extension/src/content/adapters/`:

| Platform | Network sources | Normalization highlights |
| --- | --- | --- |
| ChatGPT | `GET /backend-api/conversation/<id>` | `mapping` DAG → native parent IDs, sibling regeneration branches, image/audio asset pointers, attachment metadata |
| Claude | `GET /api/organizations/.../chat_conversations/<id>` | `chat_messages[]`, `thinking` → `thinking_markdown`, `tool_use`/`tool_result` blocks, attachments with extracted text |
| Gemini | `POST .../batchexecute` (`MaZiqc` list, `hNvQHb` full history), `StreamGenerate` | Structured history turns with sibling regeneration branches, `c_...` conversation IDs, session tokens (`SNlM0e`/`bl`/`f.sid`), monotonic `_reqid`, cumulative stream frames merged per reply, user attachments and generated images, prompt extraction from `f.req` |
| Grok | `/rest/app-chat/conversations/**`, `add_response` | Full conversation trees and NDJSON streaming chunks, response ID merging, generated images, file attachments, prompt synthesis from request body |
| DeepSeek | `GET /api/v0/chat/history_messages?chat_session_id=...` | `biz_data` unwrapping, `REQUEST`/`RESPONSE`/`THINK`/`FILE`/`SEARCH` fragments, numeric `parent_id` branches, attachment references, `.ds-markdown` DOM fallback |
| Mistral Le Chat | `GET /api/conversations/<id>` | `versions[]` regenerations kept as sibling branches, selected-version detection, conversation model and timestamps |
| Qwen | `GET /api/v2/chats/<id>`, `POST /api/v2/chat/completions` | `history.messages` id→message map, native `parentId` branches, `content_list` image generation assets, SSE deltas with prompt synthesis |
| Kimi | `POST /apiv2/.../ListMessages`, `GET /api/chat/<id>/messages` | Newest-first reversal, `blocks[].text.content` Markdown, tool blocks, `create_time` timestamps, `kimiPlus` / `SCENARIO_*` model inference |
| Z.ai (GLM) | `GET /api/v1/chats/<id>`, `POST /api/v2/chat/completions` | Tree history with `parentId`, SSE deltas and `reasoning_content` thinking traces |
| Poe | `POST /api/gql_POST` | Relay `messagesConnection` / `chatOfMessage` edges, microsecond `creationTime`, `human` vs bot authors, `chat_break` filtering |
| Meta AI | `POST /api/graphql` | `conversation.messages.edges` typed `UserMessage`/`AssistantMessage` renderers, `branchPath` ordering, `sendMessageStream` `composed_text` accumulation |
| Microsoft Copilot | `GET /c/api/conversations/<id>`, `POST /c/api/chat` | `messages[]` with `author` user/bot, streamed `text` / `delta` / OpenAI deltas merged into one answer |
| Perplexity | `GET /api/thread/<id>`, `POST /rest/sse/perplexity_ask` | `parent_uuid` entry chains, `markdown_block.answer`, `media_block` images, growing `text` stream |
| Pi | `GET /api/conversations/<id>`, `POST /api/chat` | Plain `role`/`text` messages, cumulative stream `text`, conversation id from the closing event |
| Character.AI | `POST /chat/history/msgs/user/`, `POST /chat/streaming/` | `src__is_human` roles, `src_char` names, `parent_msg_id`/`origin_id` links, candidate `raw_content` merging |
| You.com | `GET /api/streamingSearch`, `POST /api/chat` | `youChatToken` chunk appending, conversation id from server messages or query string |

Malformed entries are skipped per payload; one bad record or a provider format
change never crashes the page or ingestion pipeline.

### 3. DOM fallback

Each adapter also implements `captureFromDom(document, location)` using the
platform's visible message structure (role attributes, message selectors,
`user-query`/`model-response` custom elements, etc.). It builds a linear branch
of messages with deterministic IDs and forwards it through the same path. DOM
capture timestamps use `<time datetime>` values when present and otherwise the
capture time.

### 4. Service worker (`background.js`)

- Validates the canonical payload shape (`schema_version = 1`, supported
  platform, non-empty message list).
- Deduplicates repeat captures by `(platform, external_id)` plus a fingerprint
  of ids/content for 5 minutes (stored in `chrome.storage.local`).
- POSTs to `http://127.0.0.1:<port>/v1/ingest` with `Authorization: Bearer
  <token>` and reports detailed results back to the relay/popup.
- Flashes the action badge (`✓` success, `=` duplicate, `!` failure) and stores
  the last capture status for the popup.
- `chatistory:health` proxies `GET /v1/health` for the popup's **Test connection**
  button.

## Popup

- Detects the active tab platform (ChatGPT, Claude, Gemini, Grok, DeepSeek, Mistral Le Chat,
  Qwen, Kimi, Z.ai, Poe, Meta AI, Microsoft Copilot, Perplexity, Pi, Character.AI and You.com;
  supports `grok.com`, `x.com/i/grok`, `chat.deepseek.com`, `chat.mistral.ai`, `chat.qwen.ai`,
  `kimi.com`, `chat.z.ai`, `poe.com`, `meta.ai`, `copilot.microsoft.com`, `perplexity.ai`,
  `pi.ai`, `character.ai` and `you.com`).
- Configures port (default `47821`), bearer token, and automatic-capture toggle.
- **Test connection** proves the loopback bridge and token work and reports
  whether a vault is open.
- **Capture conversation** asks the active tab's content script to capture the
  current conversation (Gemini full history API first, then network/DOM fallback).
- **Sync all conversations** starts a full-history sync of every conversation
  found for the active platform tab (see below).
- **Last capture** shows the most recent result and survives popup close.

## Full history sync

Opening every conversation one by one is slow once a history has dozens or
hundreds of chats. With a supported platform tab open:

1. Open the platform tab (for Gemini, any `gemini.google.com` page works; for
   ChatGPT and Claude a logged-in page is enough).
2. Open the extension popup and press **Sync all conversations**.
3. The content script enumerates conversations through the platform list API
   when available (ChatGPT, Claude and Gemini) and otherwise scans the history
   sidebar, scrolling lazy-loaded containers to reveal more entries. It shows a
   progress card with **Cancel sync**.
4. For Gemini, the content script fetches each conversation's complete history
   directly from the open tab's session (`hNvQHb`) and sends it to the local
   bridge without opening extra tabs. A complete history response is marked
   `replace_messages: true`, so stale fragmented messages from earlier captures
   are pruned and the stored tree matches Gemini's turns and branches.
5. For other platforms, or when a Gemini direct fetch is unavailable, the
   service worker visits each URL sequentially in an inactive background tab. It
   waits for the page to load, lets the network hook ingest the conversation,
   and closes the tab again. If no network payload was recognized, it falls back
   to the adapter's DOM capture. Conversations are ingested through the same
   loopback bridge and are idempotent, so re-running a sync is safe.

Notes:

- The tab you started from stays open. Progress is stored in
  `chrome.storage.local`, so closing and reopening the popup shows the latest
  sync status.
- If a Gemini API call cannot use the page session, the extension falls back to
  the background-tab capture for that URL. If the whole listing fails, it falls
  back to scanning links in the sidebar.
- Depending on the provider, the sidebar may only load recent chats. For a
  complete archive when no listing API is available, use the desktop app's
  **Local sources → Bulk import archive** (ChatGPT/Claude `conversations.json`,
  Google Takeout `MyActivity.json` for Gemini).
- If the popup reports that no conversation links were found, expand the
  history sidebar, let it finish loading, reload the tab after installing or
  reloading the extension, and try again.
- Gemini direct history fetch uses the active tab's session tokens
  (`SNlM0e`, `bl`, `f.sid`). Reload open Gemini tabs after updating the
  extension so the content script can read the current session.

## Assets

Provider media URLs are ephemeral. The extension emits canonical
`IngestAssetRef` entries (`source_url`, `external_asset_id`, `inline_text_content`);
the desktop backend downloads signed URLs or stores inline content immediately
into the vault's `assets/` directory and deduplicates by SHA-256. Provider
`file-service://` pointers without downloadable bytes are still recorded as
asset references so the vault keeps the association.

## Privacy

- `host_permissions` is limited to `http://127.0.0.1/*`; no remote origin is
  requested.
- Content scripts only run on the supported AI platforms listed in
  `manifest.json`. Bulk capture links are validated against the platform's own
  origin and path pattern before any background tab is opened.
- Captured payloads and the bearer token stay in `chrome.storage.local` on the
  local browser profile; payloads are sent only to the loopback ingest bridge.
- Nothing is uploaded to any cloud service or telemetry endpoint.

## Troubleshooting

- **"Could not reach the page script"** — reload the conversation tab after
  installing/reloading the unpacked extension. Chrome does not inject content
  scripts into already-open tabs.
- **`HTTP 401`** — the bearer token in the popup does not match the token in
  Chatistory's bridge panel.
- **"no vault is open"** — open or create a vault in the desktop app; the
  bridge keeps running even when the window is hidden in the tray.
- **Network capture missing** — use **Capture conversation** for DOM capture,
  and check that the page finished loading the conversation. Streaming
  responses are processed once completed.
- **Typecheck/build** — run `npm run typecheck:extension` and
  `npm run build:extension`; `npm run test:extension` exercises adapter
  fixtures with `node --test` and esbuild.
