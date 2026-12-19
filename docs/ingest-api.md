# Local Ingest API (Phase 2)

The Chatistory ingest bridge is a single-process HTTP server inside the desktop app.
It **binds only to `127.0.0.1`**, defaults to port **47821**, and rejects every request
without the locally generated bearer token. No telemetry, no remote sync.

## Authentication

Every `/v1/*` request must include:

```http
Authorization: Bearer <64-character-hex-token>
```

The token is generated from OS randomness on first launch and persisted with owner-only
permissions (`0600` on Unix systems) at:

| Platform | Path |
| --- | --- |
| macOS | `~/Library/Application Support/app.chatistory.desktop/ingest.token` |
| Linux | `~/.config/app.chatistory.desktop/ingest.token` |
| Windows | `%APPDATA%\app.chatistory.desktop\ingest.token` |

The desktop UI shows the token (reveal/copy) in the **Local ingest bridge** card. The token
is stored outside the vault so copying a vault to another machine never copies the secret.

Requests without a valid token receive:

```json
{ "error": "unauthorized", "message": "missing or invalid bearer token; ..." }
```

CORS preflight requests (`OPTIONS`) are answered without a token because browsers do not
send `Authorization` on preflight. Only browser-extension origins and loopback development
origins are allowed; the actual request still needs the bearer token.

## Endpoints

### `GET /v1/health`

Returns bridge status and vault counters. `vaultOpen` is `false` when no vault is open.

```json
{
  "status": "ok",
  "version": "0.2.3",
  "vaultOpen": true,
  "vaultId": "0192f3a4-...",
  "conversations": 12,
  "messages": 345,
  "assets": 6,
  "uptimeMs": 48213
}
```

### `POST /v1/ingest`

Accepts the canonical JSON payload from
[`packages/shared/src/ingest-contract.ts`](../packages/shared/src/ingest-contract.ts).
Ingestion is idempotent: conversations are keyed by `(platform, external_id)` and messages
by `(conversation_id, external_message_id)`. Set the optional top-level
`replace_messages: true` when the payload is a complete authoritative snapshot of a
conversation (for example a browser extension's full Gemini history fetch): stored messages
not present in the payload are then pruned, stale parent links are cleared and detached
assets stay stored. Omit it or set it to `false` for partial/streaming captures so existing
messages are never removed.

```bash
curl -X POST http://127.0.0.1:47821/v1/ingest \
  -H "Authorization: Bearer $CHATISTORY_TOKEN" \
  -H "Content-Type: application/json" \
  --data @payload.json
```

Assets are processed in the same request:

- `inline_text_content` is written verbatim (code artifacts, canvas documents).
- `source_url` is downloaded immediately, before the signed URL can expire.
- `sha256` references an asset uploaded earlier through `/v1/ingest/asset`.
- An asset reference with none of these is reported in `assets.errors`.

Response:

```json
{
  "ingest": {
    "conversationId": "0192f3a4-...",
    "createdConversation": true,
    "insertedMessages": 2,
    "updatedMessages": 0,
    "unchangedMessages": 0,
    "pendingAssets": 0,
    "unresolvedParents": 0
  },
  "assets": {
    "stored": 1,
    "deduplicated": 0,
    "failed": 0,
    "errors": []
  }
}
```

`pendingAssets` is retained for compatibility and counts asset references in the payload.
Asset persistence failures do not roll back the conversation; they are reported in
`assets`.

If no vault is open the endpoint returns `409 Conflict`.

### `POST /v1/ingest/asset`

Uploads raw bytes. The request body is the file itself.

| Query parameter | Required | Description |
| --- | --- | --- |
| `conversation_id` | yes | Internal conversation UUID returned by `/v1/ingest` |
| `message_external_id` | no | Attach the asset to this message |
| `message_id` | no | Internal message UUID (alternative to the external ID) |
| `asset_type` | no | `image`, `audio`, `video`, `document`, `code_artifact` |
| `filename` | no | Original filename stored as metadata |
| `source_url` | no | Original provider URL stored as metadata |

`Content-Type` supplies the MIME type. Without an explicit `asset_type`, the type is
inferred from the MIME type.

```bash
curl -X POST "http://127.0.0.1:47821/v1/ingest/asset?conversation_id=$CONV&message_external_id=a1&asset_type=image" \
  -H "Authorization: Bearer $CHATISTORY_TOKEN" \
  -H "Content-Type: image/png" \
  --data-binary @answer.png
```

Response:

```json
{
  "assetId": "0192f3b1-...",
  "conversationId": "0192f3a4-...",
  "messageId": "0192f3a5-...",
  "assetType": "image",
  "mimeType": "image/png",
  "originalFilename": "answer.png",
  "relativePath": "assets/chatgpt/0192f3a4-.../<sha256>.png",
  "sourceUrl": null,
  "sha256": "9f86d081...",
  "byteSize": 18432,
  "createdAt": 1765000000000,
  "deduplicated": false
}
```

The second upload of identical bytes to the same conversation returns
`"deduplicated": true`, the existing `assetId`, and does not write another row or file.
Deduplication is scoped to a conversation because the relative path is grouped by
platform and conversation.

## Vault asset layout

```text
assets/
└── <platform>/
    └── <conversation-id>/
        └── <sha256>.<ext>
```

Only vault-relative paths are written to `assets.relative_path`. Absolute paths and `..`
segments are rejected by vault validation.

## Limits and errors

| Status | Meaning |
| --- | --- |
| `400` | Invalid JSON, invalid contract field, unsafe URL/path or MIME type |
| `401` | Missing/invalid bearer token |
| `404` | Unknown conversation or message, or an unknown asset hash |
| `409` | No vault is open |
| `413` | Body above the configured limit (32 MiB JSON, 128 MiB assets) |
| `500` | Database/file-system failure |

Every error is JSON: `{ "error": "<code>", "message": "<detail>" }`.
