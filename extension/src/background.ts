/**
 * Chatistory extension service worker.
 *
 * The desktop app is the only destination: payloads are POSTed to the
 * loopback-only ingest bridge with the locally generated bearer token. The
 * worker deduplicates repeated captures, updates the action badge and stores
 * the last capture result for the popup.
 */
import type { IngestConversationPayload } from "@chatistory/shared";
import { installBulkCapture } from "./background-bulk";
import {
  isSupportedPlatform,
  loadSettings,
  platformDisplayName,
  type HealthResult,
  type IngestDetails,
  type IngestResult,
  type LastStatus,
} from "./shared";

const RECENT_TTL_MS = 5 * 60 * 1000;
const MAX_RECENT_ENTRIES = 100;
const RECENT_KEY = "recentCaptures";
const STATUS_KEY = "lastStatus";
const BADGE_CLEAR_MS = 5000;

interface RecentEntry {
  hash: string;
  at: number;
}

type RecentMap = Record<string, RecentEntry>;

function fingerprint(payload: IngestConversationPayload): string {
  const canonical = JSON.stringify({
    platform: payload.platform,
    external_id: payload.external_id,
    title: payload.title,
    replace_messages: payload.replace_messages === true,
    messages: payload.messages.map((message) => ({
      id: message.external_message_id,
      parent: message.external_parent_id ?? null,
      role: message.role,
      content: message.content_markdown,
      thinking: message.thinking_markdown ?? null,
      assets: (message.assets ?? []).map(
        (asset) =>
          asset.source_url ??
          asset.external_asset_id ??
          asset.inline_text_content?.length ??
          asset.original_filename ??
          asset.mime_type,
      ),
    })),
  });
  let hash = 0x811c9dc5;
  for (let index = 0; index < canonical.length; index += 1) {
    hash ^= canonical.charCodeAt(index);
    hash = Math.imul(hash, 0x01000193);
  }
  return (hash >>> 0).toString(16).padStart(8, "0");
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function numberOrUndefined(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) ? value : undefined;
}

function extractError(body: unknown, fallbackText: string): string {
  const record = asRecord(body);
  if (record) {
    if (typeof record.message === "string" && record.message.trim()) {
      return record.message.trim();
    }
    if (typeof record.error === "string" && record.error.trim()) {
      return record.error.trim();
    }
    const nested = asRecord(record.error);
    if (nested && typeof nested.message === "string" && nested.message.trim()) {
      return nested.message.trim();
    }
  }
  const trimmed = fallbackText.trim();
  return trimmed ? trimmed.slice(0, 300) : "Unknown bridge error";
}

function extractDetails(body: unknown): IngestDetails {
  const root = asRecord(body);
  const ingest = asRecord(root?.ingest);
  const assets = asRecord(root?.assets);
  const details: IngestDetails = {};
  if (ingest) {
    const conversationId = ingest.conversationId;
    if (typeof conversationId === "string") details.conversationId = conversationId;
    if (typeof ingest.createdConversation === "boolean") {
      details.createdConversation = ingest.createdConversation;
    }
    details.insertedMessages = numberOrUndefined(ingest.insertedMessages);
    details.updatedMessages = numberOrUndefined(ingest.updatedMessages);
    details.unchangedMessages = numberOrUndefined(ingest.unchangedMessages);
    details.pendingAssets = numberOrUndefined(ingest.pendingAssets);
    details.unresolvedParents = numberOrUndefined(ingest.unresolvedParents);
  }
  if (assets) {
    details.assetsStored = numberOrUndefined(assets.stored);
    details.assetsDeduplicated = numberOrUndefined(assets.deduplicated);
    details.assetsFailed = numberOrUndefined(assets.failed);
    if (Array.isArray(assets.errors)) {
      details.assetsErrors = assets.errors.filter(
        (entry): entry is string => typeof entry === "string",
      );
    }
  }
  return details;
}

function isValidPayload(value: unknown): value is IngestConversationPayload {
  const record = asRecord(value);
  if (!record) return false;
  if (record.schema_version !== 1) return false;
  if (!isSupportedPlatform(record.platform)) return false;
  if (typeof record.external_id !== "string" || !record.external_id.trim()) {
    return false;
  }
  if (!Array.isArray(record.messages) || record.messages.length === 0) return false;
  return record.messages.every((entry) => {
    const message = asRecord(entry);
    return (
      message !== null &&
      typeof message.external_message_id === "string" &&
      typeof message.role === "string" &&
      typeof message.content_markdown === "string"
    );
  });
}

async function loadRecent(): Promise<RecentMap> {
  try {
    const stored = await chrome.storage.local.get(RECENT_KEY);
    const raw = stored[RECENT_KEY];
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return {};
    const result: RecentMap = {};
    for (const [key, value] of Object.entries(raw as Record<string, unknown>)) {
      const entry = asRecord(value);
      if (
        entry &&
        typeof entry.hash === "string" &&
        typeof entry.at === "number" &&
        Number.isFinite(entry.at)
      ) {
        result[key] = { hash: entry.hash, at: entry.at };
      }
    }
    return result;
  } catch {
    return {};
  }
}

function pruneRecent(map: RecentMap, now: number): RecentMap {
  const entries = Object.entries(map)
    .filter(([, entry]) => now - entry.at < RECENT_TTL_MS)
    .sort((left, right) => right[1].at - left[1].at)
    .slice(0, MAX_RECENT_ENTRIES);
  const result: RecentMap = {};
  for (const [key, entry] of entries) result[key] = entry;
  return result;
}

async function writeStatus(status: LastStatus): Promise<void> {
  try {
    await chrome.storage.local.set({ [STATUS_KEY]: status });
  } catch {
    // Status persistence is best effort.
  }
}

let badgeTimer: ReturnType<typeof setTimeout> | null = null;

async function flashBadge(text: string, color: string): Promise<void> {
  try {
    await chrome.action.setBadgeBackgroundColor({ color });
    await chrome.action.setBadgeText({ text });
    if (badgeTimer !== null) clearTimeout(badgeTimer);
    badgeTimer = setTimeout(() => {
      void chrome.action.setBadgeText({ text: "" }).catch(() => undefined);
    }, BADGE_CLEAR_MS);
  } catch {
    // Badge APIs are optional in non-browser test harnesses.
  }
}

function displayTitle(payload: IngestConversationPayload): string {
  const title =
    payload.title?.trim() ||
    payload.messages.find((message) => message.role === "user")?.content_markdown.trim() ||
    payload.external_id;
  return title.length > 80 ? `${title.slice(0, 79)}…` : title;
}

/** Send a canonical payload to the local desktop ingest bridge. */
export async function forwardToVault(
  payload: IngestConversationPayload,
): Promise<IngestResult> {
  const settings = await loadSettings();
  const platformLabel = platformDisplayName(payload.platform);
  const title = displayTitle(payload);
  const now = Date.now();

  if (!settings.enabled) {
    const error = "The Chatistory bridge is disabled. Enable it and save a token in the popup.";
    await writeStatus({
      at: now,
      ok: false,
      platform: payload.platform,
      title,
      message: error,
    });
    return { ok: false, error };
  }
  if (!settings.token) {
    const error = "No bearer token configured. Copy the token from Chatistory's Vault & bridge panel.";
    await writeStatus({
      at: now,
      ok: false,
      platform: payload.platform,
      title,
      message: error,
    });
    return { ok: false, error };
  }

  const key = `${payload.platform}:${payload.external_id}`;
  const hash = fingerprint(payload);
  const recent = pruneRecent(await loadRecent(), now);
  const previous = recent[key];
  if (previous && previous.hash === hash && now - previous.at < RECENT_TTL_MS) {
    const message = `Already captured “${title}” from ${platformLabel} moments ago.`;
    await writeStatus({
      at: now,
      ok: true,
      duplicate: true,
      platform: payload.platform,
      title,
      message,
    });
    await flashBadge("=", "#64748b");
    return { ok: true, duplicate: true, platform: payload.platform };
  }

  let response: Response;
  try {
    response = await fetch(`http://127.0.0.1:${settings.port}/v1/ingest`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        authorization: `Bearer ${settings.token}`,
      },
      body: JSON.stringify(payload),
    });
  } catch {
    const error = `Could not reach the Chatistory bridge on 127.0.0.1:${settings.port}. Is the desktop app open and the bridge running?`;
    await writeStatus({
      at: now,
      ok: false,
      platform: payload.platform,
      title,
      message: error,
    });
    await flashBadge("!", "#ef4444");
    return { ok: false, error };
  }

  const text = await response.text();
  let body: unknown = null;
  try {
    body = JSON.parse(text);
  } catch {
    body = null;
  }

  if (!response.ok) {
    const error = extractError(body, text);
    await writeStatus({
      at: now,
      ok: false,
      platform: payload.platform,
      title,
      message: `HTTP ${response.status}: ${error}`,
    });
    await flashBadge("!", "#ef4444");
    return { ok: false, status: response.status, error };
  }

  const details = extractDetails(body);
  recent[key] = { hash, at: now };
  try {
    await chrome.storage.local.set({ [RECENT_KEY]: pruneRecent(recent, now) });
  } catch {
    // Dedup cache is best effort.
  }

  const created = details.createdConversation === true;
  const changed =
    (details.insertedMessages ?? 0) > 0 || (details.updatedMessages ?? 0) > 0;
  const verb = created
    ? "Imported"
    : details.updatedMessages && details.updatedMessages > 0
      ? "Updated"
      : changed
        ? "Synced"
        : "Synced";
  const message = `${verb} “${title}” from ${platformLabel}.`;
  await writeStatus({
    at: now,
    ok: true,
    platform: payload.platform,
    title,
    message,
  });
  await flashBadge("✓", "#22c55e");

  return {
    ok: true,
    status: response.status,
    details,
    conversationTitle: title,
    platform: payload.platform,
    messages: payload.messages.length,
  };
}

async function uploadAssetToVault(input: {
  conversationId: string;
  messageExternalId?: string;
  assetType?: string;
  mimeType: string;
  filename?: string;
  sourceUrl?: string;
  dataBase64: string;
}): Promise<IngestResult> {
  const settings = await loadSettings();
  if (!settings.enabled || !settings.token) {
    return { ok: false, error: "Bridge disabled or missing token." };
  }

  let bytes: Uint8Array;
  try {
    const binary = atob(input.dataBase64);
    bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
  } catch {
    return { ok: false, error: "Invalid base64 asset data." };
  }

  const params = new URLSearchParams({ conversation_id: input.conversationId });
  if (input.messageExternalId) params.set("message_external_id", input.messageExternalId);
  if (input.assetType) params.set("asset_type", input.assetType);
  if (input.filename) params.set("filename", input.filename);
  if (input.sourceUrl) params.set("source_url", input.sourceUrl);

  const response = await fetch(
    `http://127.0.0.1:${settings.port}/v1/ingest/asset?${params.toString()}`,
    {
      method: "POST",
      headers: {
        "content-type": input.mimeType,
        authorization: `Bearer ${settings.token}`,
      },
      body: bytes as unknown as BodyInit,
    },
  );

  if (!response.ok) {
    const text = await response.text().catch(() => "");
    return {
      ok: false,
      status: response.status,
      error: text.slice(0, 200) || `HTTP ${response.status}`,
    };
  }
  return { ok: true, status: response.status };
}

async function checkHealth(): Promise<HealthResult> {
  const settings = await loadSettings();
  if (!settings.token) {
    return {
      ok: false,
      error: "Add and save your bearer token before testing the connection.",
    };
  }

  let response: Response;
  try {
    response = await fetch(`http://127.0.0.1:${settings.port}/v1/health`, {
      headers: { authorization: `Bearer ${settings.token}` },
      cache: "no-store",
    });
  } catch {
    return {
      ok: false,
      error: `Could not reach http://127.0.0.1:${settings.port}. Is Chatistory running?`,
    };
  }

  const text = await response.text();
  let body: unknown = null;
  try {
    body = JSON.parse(text);
  } catch {
    body = null;
  }

  if (!response.ok) {
    return {
      ok: false,
      status: response.status,
      error: extractError(body, text),
    };
  }

  const record = asRecord(body);
  return {
    ok: true,
    status: response.status,
    vaultOpen: record?.vaultOpen === true,
    vaultId: typeof record?.vaultId === "string" ? record.vaultId : null,
    conversations: numberOrUndefined(record?.conversations) ?? 0,
    messages: numberOrUndefined(record?.messages) ?? 0,
    assets: numberOrUndefined(record?.assets) ?? 0,
    version: typeof record?.version === "string" ? record.version : undefined,
  };
}

chrome.runtime.onMessage.addListener(
  (
    message: unknown,
    _sender: chrome.runtime.MessageSender,
    sendResponse: (response: IngestResult | HealthResult) => void,
  ) => {
    if (!message || typeof message !== "object") return false;
    const type = (message as { type?: unknown }).type;

    if (type === "chatistory:ingest") {
      const payload = (message as { payload?: unknown }).payload;
      if (!isValidPayload(payload)) {
        sendResponse({ ok: false, error: "Invalid ingest payload." });
        return false;
      }
      forwardToVault(payload)
        .then(sendResponse)
        .catch((error: unknown) =>
          sendResponse({
            ok: false,
            error: error instanceof Error ? error.message : String(error),
          }),
        );
      return true;
    }

    if (type === "chatistory:upload-asset") {
      const record = message as {
        conversationId?: unknown;
        messageExternalId?: unknown;
        assetType?: unknown;
        mimeType?: unknown;
        filename?: unknown;
        sourceUrl?: unknown;
        dataBase64?: unknown;
      };
      if (
        typeof record.conversationId !== "string" ||
        !record.conversationId ||
        typeof record.dataBase64 !== "string" ||
        !record.dataBase64
      ) {
        sendResponse({ ok: false, error: "Invalid asset upload request." });
        return false;
      }
      uploadAssetToVault({
        conversationId: record.conversationId,
        messageExternalId:
          typeof record.messageExternalId === "string" ? record.messageExternalId : undefined,
        assetType: typeof record.assetType === "string" ? record.assetType : undefined,
        mimeType:
          typeof record.mimeType === "string" && record.mimeType.trim()
            ? record.mimeType.trim()
            : "application/octet-stream",
        filename: typeof record.filename === "string" ? record.filename : undefined,
        sourceUrl: typeof record.sourceUrl === "string" ? record.sourceUrl : undefined,
        dataBase64: record.dataBase64,
      })
        .then(sendResponse)
        .catch((error: unknown) =>
          sendResponse({
            ok: false,
            error: error instanceof Error ? error.message : String(error),
          }),
        );
      return true;
    }

    if (type === "chatistory:health") {
      checkHealth()
        .then(sendResponse)
        .catch((error: unknown) =>
          sendResponse({
            ok: false,
            error: error instanceof Error ? error.message : String(error),
          }),
        );
      return true;
    }

    return false;
  },
);

installBulkCapture();
