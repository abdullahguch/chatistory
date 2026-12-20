import type { BulkStartResponse, ExtensionPlatform } from "../shared";
import {
  conversationUrlFromHref,
  isWebPlatform,
  platformDisplayName,
} from "../shared";
import { listGeminiConversationUrls } from "./adapters/gemini";
import type { Adapter } from "./adapters/types";
import { isRecord } from "./adapters/util";

export const MAX_BULK_URLS = 1000;
const SCAN_TIMEOUT_MS = 25_000;
const SCROLL_ROUNDS = 30;
const SCROLL_DELAY_MS = 500;
const KEEPALIVE_INTERVAL_MS = 15_000;

type FetchLike = (input: string, init?: RequestInit) => Promise<Response>;

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function fetchJson(
  fetchImpl: FetchLike,
  url: string,
  init: RequestInit,
  timeoutMs = 8000,
): Promise<unknown> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const response = await fetchImpl(url, {
      ...init,
      credentials: "include",
      cache: "no-store",
      signal: controller.signal,
    });
    if (!response.ok) return null;
    return (await response.json()) as unknown;
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

/**
 * Enumerate ChatGPT conversations through the same backend endpoints the web
 * app uses. Returns an empty list when the session is unavailable so callers
 * can fall back to scanning the visible history sidebar.
 */
export async function listChatGptConversationUrls(
  baseHref: string,
  fetchImpl?: FetchLike,
): Promise<string[]> {
  let base: URL;
  try {
    base = new URL(baseHref);
  } catch {
    return [];
  }
  const doFetch: FetchLike = fetchImpl ?? ((input, init) => fetch(input, init));
  const session = await fetchJson(doFetch, `${base.origin}/api/auth/session`, {
    headers: { accept: "application/json" },
  });
  const accessToken =
    isRecord(session) && typeof session.accessToken === "string"
      ? session.accessToken
      : "";
  if (!accessToken) return [];
  const accountId =
    isRecord(session) && isRecord(session.account) && typeof session.account.id === "string"
      ? session.account.id
      : "";

  const headers: Record<string, string> = {
    accept: "application/json",
    authorization: `Bearer ${accessToken}`,
  };
  if (accountId) headers["ChatGPT-Account-Id"] = accountId;

  const urls: string[] = [];
  const seen = new Set<string>();
  for (const archived of [false, true]) {
    let offset = 0;
    for (let page = 0; page < 100 && urls.length < MAX_BULK_URLS; page += 1) {
      const query = archived
        ? `offset=${offset}&limit=100&order=updated&is_archived=true`
        : `offset=${offset}&limit=100&order=updated`;
      const data = await fetchJson(
        doFetch,
        `${base.origin}/backend-api/conversations?${query}`,
        { headers },
      );
      if (!isRecord(data)) break;
      const items = Array.isArray(data.items) ? data.items : [];
      if (items.length === 0) break;

      let added = 0;
      for (const item of items) {
        if (!isRecord(item) || typeof item.id !== "string") continue;
        const canonical = conversationUrlFromHref(
          "chatgpt",
          `${base.origin}/c/${item.id}`,
          baseHref,
        );
        if (canonical && !seen.has(canonical)) {
          seen.add(canonical);
          urls.push(canonical);
          added += 1;
        }
      }
      offset += items.length;
      const total = typeof data.total === "number" ? data.total : null;
      if (total !== null && offset >= total) break;
      if (added === 0) break;
    }
  }
  return urls;
}

/**
 * Enumerate Claude conversations for every organization the browser session
 * belongs to. Falls back to an empty list on any error.
 */
export async function listClaudeConversationUrls(
  baseHref: string,
  fetchImpl?: FetchLike,
): Promise<string[]> {
  let base: URL;
  try {
    base = new URL(baseHref);
  } catch {
    return [];
  }
  const doFetch: FetchLike = fetchImpl ?? ((input, init) => fetch(input, init));
  const organizations = await fetchJson(doFetch, `${base.origin}/api/organizations`, {
    headers: { accept: "application/json" },
  });
  if (!Array.isArray(organizations)) return [];

  const urls: string[] = [];
  const seen = new Set<string>();
  for (const organization of organizations) {
    if (!isRecord(organization)) continue;
    const orgId =
      typeof organization.uuid === "string"
        ? organization.uuid
        : typeof organization.id === "string"
          ? organization.id
          : "";
    if (!orgId) continue;

    let offset = 0;
    for (let page = 0; page < 100 && urls.length < MAX_BULK_URLS; page += 1) {
      const data = await fetchJson(
        doFetch,
        `${base.origin}/api/organizations/${orgId}/chat_conversations?limit=100&offset=${offset}`,
        { headers: { accept: "application/json" } },
      );
      const items = Array.isArray(data)
        ? data
        : isRecord(data) && Array.isArray(data.data)
          ? data.data
          : [];
      if (items.length === 0) break;

      let added = 0;
      for (const item of items) {
        if (!isRecord(item)) continue;
        const id =
          typeof item.uuid === "string"
            ? item.uuid
            : typeof item.id === "string"
              ? item.id
              : "";
        if (!id) continue;
        const canonical = conversationUrlFromHref(
          "claude",
          `${base.origin}/chat/${id}`,
          baseHref,
        );
        if (canonical && !seen.has(canonical)) {
          seen.add(canonical);
          urls.push(canonical);
          added += 1;
        }
      }
      offset += items.length;
      if (added === 0) break;
    }
  }
  return urls;
}

export async function listGrokConversationUrls(
  baseHref: string,
  fetchImpl?: FetchLike,
): Promise<string[]> {
  let base: URL;
  try {
    base = new URL(baseHref);
  } catch {
    return [];
  }
  if (base.hostname.includes("x.com") || base.hostname.includes("twitter.com")) {
    return [];
  }
  const doFetch: FetchLike = fetchImpl ?? ((input, init) => fetch(input, init));
  const urls: string[] = [];
  const seen = new Set<string>();
  let nextPageToken = "";
  for (let page = 0; page < 50 && urls.length < MAX_BULK_URLS; page += 1) {
    const query = nextPageToken
      ? `?pageSize=100&pageToken=${encodeURIComponent(nextPageToken)}`
      : "?pageSize=100";
    const data = await fetchJson(
      doFetch,
      `${base.origin}/rest/app-chat/conversations${query}`,
      { headers: { accept: "application/json" } },
    );
    if (!isRecord(data)) break;
    const items = Array.isArray(data.conversations) ? data.conversations : [];
    if (items.length === 0) break;
    for (const item of items) {
      if (!isRecord(item)) continue;
      const id =
        typeof item.conversationId === "string"
          ? item.conversationId
          : typeof item.id === "string"
            ? item.id
            : "";
      if (!id) continue;
      const canonical = conversationUrlFromHref("grok", `${base.origin}/c/${id}`, baseHref);
      if (canonical && !seen.has(canonical)) {
        seen.add(canonical);
        urls.push(canonical);
      }
    }
    nextPageToken = typeof data.nextPageToken === "string" ? data.nextPageToken : "";
    if (!nextPageToken) break;
  }
  return urls;
}

export async function listDeepSeekConversationUrls(
  baseHref: string,
  fetchImpl?: FetchLike,
): Promise<string[]> {
  let base: URL;
  try {
    base = new URL(baseHref);
  } catch {
    return [];
  }
  const doFetch: FetchLike = fetchImpl ?? ((input, init) => fetch(input, init));
  const urls: string[] = [];
  const seen = new Set<string>();
  let cursor = "";
  for (let page = 0; page < 50 && urls.length < MAX_BULK_URLS; page += 1) {
    const query = cursor ? `?cursor=${encodeURIComponent(cursor)}&lte_cursor.pinned=false` : "?lte_cursor.pinned=false";
    const data = await fetchJson(
      doFetch,
      `${base.origin}/api/v0/chat_session/fetch_page${query}`,
      { headers: { accept: "application/json" } },
    );
    if (!isRecord(data)) break;
    const biz =
      isRecord(data.data) && isRecord(data.data.biz_data)
        ? data.data.biz_data
        : isRecord(data.biz_data)
          ? data.biz_data
          : data;
    const items = Array.isArray(biz.chat_sessions) ? biz.chat_sessions : [];
    if (items.length === 0) break;
    let lastId = "";
    for (const item of items) {
      if (!isRecord(item) || typeof item.id !== "string") continue;
      lastId = item.id;
      const canonical = conversationUrlFromHref(
        "deepseek",
        `${base.origin}/a/chat/s/${item.id}`,
        baseHref,
      );
      if (canonical && !seen.has(canonical)) {
        seen.add(canonical);
        urls.push(canonical);
      }
    }
    const hasMore = biz.has_more === true;
    if (!hasMore || !lastId || lastId === cursor) break;
    cursor = lastId;
  }
  return urls;
}

async function listPlatformConversationUrls(
  platform: ExtensionPlatform,
  baseHref: string,
  fetchImpl?: FetchLike,
): Promise<string[]> {
  if (platform === "chatgpt") return listChatGptConversationUrls(baseHref, fetchImpl);
  if (platform === "claude") return listClaudeConversationUrls(baseHref, fetchImpl);
  if (platform === "gemini") return listGeminiConversationUrls(baseHref, { fetchImpl });
  if (platform === "grok") return listGrokConversationUrls(baseHref, fetchImpl);
  if (platform === "deepseek") return listDeepSeekConversationUrls(baseHref, fetchImpl);
  return [];
}

function scanDomLinks(
  platform: ExtensionPlatform,
  doc: Document,
  baseHref: string,
  out: Map<string, true>,
): number {
  const anchors = doc.querySelectorAll<HTMLAnchorElement>("a[href]");
  const before = out.size;
  for (const anchor of Array.from(anchors)) {
    const href = anchor.getAttribute("href");
    const canonical = conversationUrlFromHref(platform, href, baseHref);
    if (canonical) out.set(canonical, true);
  }
  return out.size - before;
}

function findScrollContainers(
  platform: ExtensionPlatform,
  doc: Document,
  baseHref: string,
): HTMLElement[] {
  const view = doc.defaultView;
  if (!view) return [];
  const containers = new Set<HTMLElement>();
  const anchors = doc.querySelectorAll<HTMLAnchorElement>("a[href]");
  for (const anchor of Array.from(anchors)) {
    if (!conversationUrlFromHref(platform, anchor.getAttribute("href"), baseHref)) {
      continue;
    }
    let node: HTMLElement | null = anchor.parentElement;
    while (node && node !== doc.body && node !== doc.documentElement) {
      let style: CSSStyleDeclaration | null = null;
      try {
        style = view.getComputedStyle(node);
      } catch {
        style = null;
      }
      const overflowY = style?.overflowY ?? "";
      if (
        (overflowY === "auto" || overflowY === "scroll" || overflowY === "overlay") &&
        node.scrollHeight > node.clientHeight + 24
      ) {
        containers.add(node);
        break;
      }
      node = node.parentElement;
    }
  }
  return Array.from(containers).slice(0, 8);
}

export interface BulkDiscoveryOptions {
  maxScrollRounds?: number;
  scrollDelayMs?: number;
  timeoutMs?: number;
  fetchImpl?: FetchLike;
}

/**
 * Collect conversation URLs shown in the active tab. Scrolls lazy-loaded
 * history sidebars to reveal more entries, then merges API listings for
 * platforms that expose one.
 */
export async function collectConversationUrls(
  platform: ExtensionPlatform,
  doc: Document,
  baseHref: string,
  options: BulkDiscoveryOptions = {},
): Promise<string[]> {
  const domUrls = new Map<string, true>();
  scanDomLinks(platform, doc, baseHref, domUrls);

  let apiUrls: string[] = [];
  try {
    apiUrls = await listPlatformConversationUrls(platform, baseHref, options.fetchImpl);
  } catch {
    apiUrls = [];
  }

  // API listings are complete; only spend time scrolling lazy sidebars when no
  // listing endpoint was usable.
  if (apiUrls.length === 0) {
    const containers = findScrollContainers(platform, doc, baseHref);
    const deadline = Date.now() + (options.timeoutMs ?? SCAN_TIMEOUT_MS);
    const maxRounds = options.maxScrollRounds ?? SCROLL_ROUNDS;
    const scrollDelay = options.scrollDelayMs ?? SCROLL_DELAY_MS;

    for (const container of containers) {
      if (domUrls.size >= MAX_BULK_URLS) break;
      const originalScrollTop = container.scrollTop;
      let stagnant = 0;
      try {
        for (let round = 0; round < maxRounds; round += 1) {
          if (Date.now() > deadline || domUrls.size >= MAX_BULK_URLS) break;
          container.scrollTop = container.scrollHeight;
          try {
            container.dispatchEvent(new Event("scroll", { bubbles: true }));
          } catch {
            // Synthetic scroll events are best effort.
          }
          await sleep(scrollDelay);
          const added = scanDomLinks(platform, doc, baseHref, domUrls);
          if (added === 0) {
            stagnant += 1;
            if (stagnant >= 2) break;
          } else {
            stagnant = 0;
          }
        }
      } finally {
        try {
          container.scrollTop = originalScrollTop;
        } catch {
          // Ignore detached containers.
        }
      }
    }
    scanDomLinks(platform, doc, baseHref, domUrls);
  }

  const merged = new Map<string, true>();
  for (const url of apiUrls) {
    if (merged.size >= MAX_BULK_URLS) break;
    merged.set(url, true);
  }
  for (const url of domUrls.keys()) {
    if (merged.size >= MAX_BULK_URLS) break;
    merged.set(url, true);
  }
  return Array.from(merged.keys());
}

// ---- Keepalive -------------------------------------------------------------

let keepalivePort: chrome.runtime.Port | null = null;
let keepaliveTimer: ReturnType<typeof setInterval> | null = null;

export function stopBulkKeepalive(): void {
  if (keepaliveTimer !== null) {
    clearInterval(keepaliveTimer);
    keepaliveTimer = null;
  }
  if (keepalivePort) {
    try {
      keepalivePort.disconnect();
    } catch {
      // Already disconnected.
    }
    keepalivePort = null;
  }
}

function startBulkKeepalive(): void {
  stopBulkKeepalive();
  const connect = (): void => {
    try {
      const port = chrome.runtime.connect({ name: "chatistory-bulk-keepalive" });
      keepalivePort = port;
      port.onDisconnect.addListener(() => {
        if (keepalivePort === port) keepalivePort = null;
      });
      port.postMessage({ type: "ping" });
    } catch {
      keepalivePort = null;
    }
  };
  connect();
  keepaliveTimer = setInterval(() => {
    try {
      if (!keepalivePort) {
        connect();
        return;
      }
      keepalivePort.postMessage({ type: "ping" });
    } catch {
      keepalivePort = null;
    }
  }, KEEPALIVE_INTERVAL_MS);
}

/** Kick off a background bulk capture job for the current platform tab. */
export async function startBulkCapture(
  adapter: Adapter,
  doc: Document,
  location: Location,
): Promise<BulkStartResponse> {
  const platform = adapter.platform;
  if (!isWebPlatform(platform)) {
    return { ok: false, error: "Bulk capture is only available for web chat platforms." };
  }
  const urls = await collectConversationUrls(platform, doc, location.href);
  if (urls.length === 0) {
    return {
      ok: false,
      error: `No conversation history links were found on this ${platformDisplayName(
        platform,
      )} page. Open the history sidebar (or the full chat list), let it load, then try again.`,
    };
  }

  startBulkKeepalive();
  try {
    const response: unknown = await chrome.runtime.sendMessage({
      type: "chatistory:bulk-start",
      platform,
      urls,
    });
    if (isRecord(response) && response.ok === true) {
      return response as unknown as BulkStartResponse;
    }
    stopBulkKeepalive();
    if (isRecord(response) && typeof response.error === "string") {
      return { ok: false, error: response.error };
    }
    return { ok: false, error: "The background worker did not accept the bulk capture job." };
  } catch (error: unknown) {
    stopBulkKeepalive();
    return {
      ok: false,
      error: error instanceof Error ? error.message : String(error),
    };
  }
}
