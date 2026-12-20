import type { IngestAssetRef, IngestConversationPayload, Platform } from "@chatistory/shared";

const MAX_UPLOAD_BYTES = 24 * 1024 * 1024;
const MAX_CONCURRENCY = 2;

const AUTH_MEDIA_HOST_SUFFIXES = [
  "chatgpt.com",
  "chat.openai.com",
  "oaiusercontent.com",
  "openai.com",
  "claude.ai",
  "anthropic.com",
  "googleusercontent.com",
  "ggpht.com",
  "grok.com",
  "x.com",
  "twitter.com",
  "deepseek.com",
  "mistral.ai",
  "qwen.ai",
  "qwenlm.ai",
  "tongyi.aliyun.com",
  "z.ai",
  "zhipuai.cn",
  "kimi.com",
  "moonshot.cn",
  "poe.com",
  "poecdn.net",
  "meta.ai",
  "fbcdn.net",
  "perplexity.ai",
  "character.ai",
  "copilot.microsoft.com",
];

let cachedChatGptToken: { token: string; at: number } | null = null;

function needsBrowserFetch(platform: Platform, asset: IngestAssetRef): boolean {
  if (asset.inline_text_content || asset.sha256) return false;
  const externalId = asset.external_asset_id ?? "";
  if (
    platform === "chatgpt" &&
    (externalId.startsWith("file-service://") || externalId.startsWith("sediment://"))
  ) {
    return true;
  }
  const url = asset.source_url;
  if (!url) return false;
  if (url.startsWith("blob:") || url.startsWith("data:")) return true;
  try {
    const parsed = new URL(url, window.location.href);
    if (parsed.hostname === window.location.hostname) return true;
    const host = parsed.hostname.toLowerCase();
    return AUTH_MEDIA_HOST_SUFFIXES.some(
      (suffix) => host === suffix || host.endsWith(`.${suffix}`),
    );
  } catch {
    return false;
  }
}

async function getChatGptAccessToken(): Promise<string> {
  if (cachedChatGptToken && Date.now() - cachedChatGptToken.at < 5 * 60 * 1000) {
    return cachedChatGptToken.token;
  }
  try {
    const res = await fetch(`${window.location.origin}/api/auth/session`, {
      credentials: "include",
      headers: { accept: "application/json" },
    });
    if (!res.ok) return "";
    const json: unknown = await res.json();
    const token =
      json && typeof json === "object" && "accessToken" in json
        ? String((json as Record<string, unknown>).accessToken ?? "")
        : "";
    if (token) cachedChatGptToken = { token, at: Date.now() };
    return token;
  } catch {
    return "";
  }
}

async function resolveAssetDownloadUrl(
  platform: Platform,
  asset: IngestAssetRef,
): Promise<{ url: string; headers: Record<string, string> } | null> {
  const externalId = asset.external_asset_id ?? "";
  if (
    platform === "chatgpt" &&
    (externalId.startsWith("file-service://") || externalId.startsWith("sediment://"))
  ) {
    const fileId = externalId
      .replace(/^file-service:\/\//, "")
      .replace(/^sediment:\/\//, "")
      .split(/[/?#]/)[0];
    if (!fileId) return null;
    const token = await getChatGptAccessToken();
    const headers: Record<string, string> = { accept: "application/json" };
    if (token) headers.authorization = `Bearer ${token}`;
    try {
      const metaRes = await fetch(
        `${window.location.origin}/backend-api/files/${encodeURIComponent(fileId)}/download`,
        { credentials: "include", headers },
      );
      if (!metaRes.ok) return null;
      const meta: unknown = await metaRes.json();
      const downloadUrl =
        meta && typeof meta === "object" && "download_url" in meta
          ? (meta as Record<string, unknown>).download_url
          : null;
      if (typeof downloadUrl === "string" && /^https?:\/\//i.test(downloadUrl)) {
        return { url: downloadUrl, headers: {} };
      }
    } catch {
      return null;
    }
    return null;
  }

  if (!asset.source_url) return null;
  try {
    const absolute = new URL(asset.source_url, window.location.href).href;
    const headers: Record<string, string> = {};
    if (platform === "chatgpt" && absolute.includes("/backend-api/")) {
      const token = await getChatGptAccessToken();
      if (token) headers.authorization = `Bearer ${token}`;
    }
    return { url: absolute, headers };
  } catch {
    return null;
  }
}

function bytesToBase64(bytes: Uint8Array): string {
  const chunkSize = 0x8000;
  let binary = "";
  for (let i = 0; i < bytes.length; i += chunkSize) {
    const slice = bytes.subarray(i, Math.min(i + chunkSize, bytes.length));
    binary += String.fromCharCode(...slice);
  }
  return btoa(binary);
}

async function fetchAndUploadOne(
  platform: Platform,
  conversationId: string,
  messageExternalId: string,
  asset: IngestAssetRef,
): Promise<void> {
  const resolved = await resolveAssetDownloadUrl(platform, asset);
  if (!resolved) return;

  const isDataUrl = resolved.url.startsWith("data:");
  let bytes: Uint8Array;
  let mimeType = asset.mime_type || "application/octet-stream";

  if (isDataUrl) {
    const comma = resolved.url.indexOf(",");
    if (comma < 0) return;
    const header = resolved.url.slice(5, comma);
    const data = resolved.url.slice(comma + 1);
    const parsedMime = header.split(";")[0]?.trim();
    if (parsedMime && parsedMime.includes("/")) mimeType = parsedMime;
    if (/;base64/i.test(header)) {
      const binary = atob(data);
      bytes = new Uint8Array(binary.length);
      for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
    } else {
      bytes = new TextEncoder().encode(decodeURIComponent(data));
    }
  } else {
    const response = await fetch(resolved.url, {
      credentials: "include",
      headers: resolved.headers,
    });
    if (!response.ok) return;
    const contentType = response.headers.get("content-type")?.split(";")[0]?.trim().toLowerCase();
    if (contentType) {
      if (
        (asset.asset_type === "image" ||
          asset.asset_type === "audio" ||
          asset.asset_type === "video") &&
        (contentType === "text/html" || contentType === "application/xhtml+xml")
      ) {
        // Login redirect or error page; never store HTML as media.
        return;
      }
      mimeType = contentType;
    }
    const contentLength = Number(response.headers.get("content-length") ?? "0");
    if (contentLength > MAX_UPLOAD_BYTES) return;
    const buffer = await response.arrayBuffer();
    if (buffer.byteLength === 0 || buffer.byteLength > MAX_UPLOAD_BYTES) return;
    bytes = new Uint8Array(buffer);
  }

  if (bytes.byteLength === 0 || bytes.byteLength > MAX_UPLOAD_BYTES) return;

  await chrome.runtime.sendMessage({
    type: "chatistory:upload-asset",
    conversationId,
    messageExternalId,
    assetType: asset.asset_type,
    mimeType,
    filename: asset.original_filename ?? undefined,
    sourceUrl: isDataUrl ? undefined : resolved.url,
    dataBase64: bytesToBase64(bytes),
  });
}

/**
 * Best-effort upload of authenticated/ephemeral provider media from the page's
 * logged-in browser context directly to the desktop vault's `/v1/ingest/asset`.
 */
export async function uploadAuthenticatedAssets(
  platform: Platform,
  payload: IngestConversationPayload,
  conversationId: string,
): Promise<void> {
  const tasks: Array<{ messageExternalId: string; asset: IngestAssetRef }> = [];
  for (const message of payload.messages) {
    for (const asset of message.assets ?? []) {
      if (needsBrowserFetch(platform, asset)) {
        tasks.push({ messageExternalId: message.external_message_id, asset });
      }
    }
  }
  if (tasks.length === 0) return;

  let cursor = 0;
  const worker = async (): Promise<void> => {
    while (cursor < tasks.length) {
      const current = tasks[cursor];
      cursor += 1;
      try {
        await fetchAndUploadOne(
          platform,
          conversationId,
          current.messageExternalId,
          current.asset,
        );
      } catch {
        // Individual media upload errors must never break conversation capture.
      }
    }
  };

  const workers = Array.from(
    { length: Math.min(MAX_CONCURRENCY, tasks.length) },
    () => worker(),
  );
  await Promise.all(workers);
}
