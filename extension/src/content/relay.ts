import type { Platform } from "@chatistory/shared";
import type { Adapter } from "./adapters/types";
import { PAGE_MESSAGE_SOURCE } from "./adapters/types";
import { sendIngestDetailed } from "./bridge";
import { startBulkCapture, stopBulkKeepalive } from "./bulk";
import { uploadAuthenticatedAssets } from "./media";
import type { BulkStartResponse, IngestResult } from "../shared";

const MAX_BODY_CHARS = 8_000_000;

const ALLOWED_API_SUFFIXES: Partial<Record<Platform, string[]>> = {
  chatgpt: ["chatgpt.com", "chat.openai.com", "openai.com"],
  claude: ["claude.ai", "anthropic.com"],
  gemini: ["gemini.google.com", "google.com"],
  grok: ["grok.com", "x.com", "twitter.com"],
  deepseek: ["deepseek.com"],
  mistral: ["mistral.ai"],
  qwen: ["qwen.ai", "qwenlm.ai", "tongyi.aliyun.com"],
  kimi: ["kimi.com", "moonshot.cn"],
  zai: ["z.ai", "zhipuai.cn"],
  poe: ["poe.com"],
  meta_ai: ["meta.ai"],
  copilot: ["copilot.microsoft.com", "microsoft.com"],
  perplexity: ["perplexity.ai"],
  pi: ["pi.ai"],
  character_ai: ["character.ai"],
  you_com: ["you.com"],
};

function isAllowedApiHost(
  platform: Platform,
  requestHost: string,
  pageHost: string,
): boolean {
  const req = requestHost.toLowerCase();
  const page = pageHost.toLowerCase();
  if (req === page) return true;
  const suffixes = ALLOWED_API_SUFFIXES[platform] ?? [];
  return suffixes.some((suffix) => req === suffix || req.endsWith(`.${suffix}`));
}

interface NetworkMessage {
  source?: unknown;
  type?: unknown;
  platform?: unknown;
  url?: unknown;
  method?: unknown;
  status?: unknown;
  contentType?: unknown;
  body?: unknown;
  requestBody?: unknown;
}

function isNetworkMessage(value: unknown): value is NetworkMessage & {
  source: string;
  type: "network";
  platform: string;
  url: string;
  method: string;
  body: string;
} {
  if (!value || typeof value !== "object") return false;
  const data = value as NetworkMessage;
  return (
    data.source === PAGE_MESSAGE_SOURCE &&
    data.type === "network" &&
    typeof data.platform === "string" &&
    typeof data.url === "string" &&
    typeof data.method === "string" &&
    typeof data.body === "string"
  );
}

type CaptureResponse = IngestResult | BulkStartResponse;

/**
 * Installed in the isolated content-script world. Receives raw network
 * responses posted by the page-world hook, normalizes them with the isolated
 * adapter and forwards canonical payloads to the background worker.
 */
export function installContentRelay(adapter: Adapter): void {
  let networkCaptureSeen = false;
  let networkCaptureOk = false;
  let pendingNetworkIngests = 0;
  let lastHref = window.location.href;

  const syncRouteState = (): void => {
    const current = window.location.href;
    if (current !== lastHref) {
      lastHref = current;
      networkCaptureSeen = false;
      networkCaptureOk = false;
    }
  };

  window.addEventListener("popstate", syncRouteState);
  window.addEventListener("hashchange", syncRouteState);

  const waitForNetworkIngest = async (timeoutMs = 1500): Promise<void> => {
    const deadline = Date.now() + timeoutMs;
    while (pendingNetworkIngests > 0 && Date.now() < deadline) {
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
  };

  window.addEventListener("message", (event: MessageEvent<unknown>) => {
    if (event.source !== window) return;
    const data = event.data;
    if (!isNetworkMessage(data)) return;
    if (data.platform !== adapter.platform) return;
    if (!data.body || data.body.length > MAX_BODY_CHARS) return;

    syncRouteState();

    let url: URL;
    try {
      url = new URL(data.url, window.location.href);
    } catch {
      return;
    }
    if (
      url.protocol !== "https:" &&
      url.protocol !== "http:" &&
      url.protocol !== "wss:" &&
      url.protocol !== "ws:"
    ) {
      return;
    }
    if (!isAllowedApiHost(adapter.platform, url.hostname, window.location.hostname)) {
      return;
    }

    try {
      if (!adapter.matchesNetwork(url, data.method)) return;
      const contentType = typeof data.contentType === "string" ? data.contentType : "";
      const requestBody =
        typeof data.requestBody === "string" ? data.requestBody : null;
      const payloads = adapter.parseNetwork(url, data.body, contentType, requestBody);
      if (payloads.length > 0) networkCaptureSeen = true;
      for (const payload of payloads) {
        pendingNetworkIngests += 1;
        void sendIngestDetailed(payload)
          .then((result) => {
            if (result.ok) {
              networkCaptureOk = true;
              const conversationId = result.details?.conversationId;
              if (conversationId) {
                void uploadAuthenticatedAssets(adapter.platform, payload, conversationId);
              }
            }
          })
          .catch(() => undefined)
          .finally(() => {
            pendingNetworkIngests -= 1;
          });
      }
    } catch {
      // Malformed payloads or provider changes must never break the page.
    }
  });

  chrome.runtime.onMessage.addListener(
    (
      message: unknown,
      _sender: chrome.runtime.MessageSender,
      sendResponse: (response: CaptureResponse) => void,
    ) => {
      if (!message || typeof message !== "object") return false;
      const record = message as {
        type?: unknown;
        skipIfNetworkCaptured?: unknown;
        platform?: unknown;
        url?: unknown;
      };
      const type = record.type;
      if (type === "chatistory:ping") {
        sendResponse({ ok: true, platform: adapter.platform, messages: 0 });
        return false;
      }
      if (type === "chatistory:bulk-done") {
        stopBulkKeepalive();
        return false;
      }
      if (type === "chatistory:bulk-capture") {
        startBulkCapture(adapter, document, window.location)
          .then(sendResponse)
          .catch((error: unknown) => {
            stopBulkKeepalive();
            sendResponse({
              ok: false,
              error: error instanceof Error ? error.message : String(error),
            });
          });
        return true;
      }
      if (type === "chatistory:capture-url") {
        if (
          typeof record.url !== "string" ||
          typeof adapter.fetchConversationByUrl !== "function"
        ) {
          sendResponse({ ok: false, unsupported: true });
          return false;
        }
        if (
          typeof record.platform === "string" &&
          record.platform !== adapter.platform
        ) {
          sendResponse({ ok: false, unsupported: true });
          return false;
        }
        adapter
          .fetchConversationByUrl(record.url)
          .then(async (payload) => {
            if (!payload) {
              sendResponse({ ok: false, unsupported: true });
              return;
            }
            const result = await sendIngestDetailed(payload);
            const conversationId = result.details?.conversationId;
            if (result.ok && conversationId) {
              void uploadAuthenticatedAssets(adapter.platform, payload, conversationId);
            }
            sendResponse({
              ...result,
              viaApi: true,
              platform: adapter.platform,
              conversationTitle: payload.title,
              messages: payload.messages.length,
            });
          })
          .catch((error: unknown) => {
            sendResponse({ ok: false, unsupported: true, error: String(error) });
          });
        return true;
      }
      if (type === "chatistory:capture") {
        syncRouteState();
        if (record.skipIfNetworkCaptured === true && networkCaptureSeen) {
          void waitForNetworkIngest().then(() => {
            if (networkCaptureOk) {
              sendResponse({
                ok: true,
                viaNetwork: true,
                platform: adapter.platform,
                messages: 0,
              });
              return;
            }
            captureFromCurrentPage(adapter)
              .then(sendResponse)
              .catch((error: unknown) => {
                sendResponse({
                  ok: false,
                  error: error instanceof Error ? error.message : String(error),
                });
              });
          });
          return true;
        }
        captureFromCurrentPage(adapter)
          .then(sendResponse)
          .catch((error: unknown) => {
            sendResponse({
              ok: false,
              error: error instanceof Error ? error.message : String(error),
            });
          });
        return true;
      }
      return false;
    },
  );
}

async function captureFromCurrentPage(adapter: Adapter): Promise<IngestResult> {
  let payload = null;
  let viaApi = false;
  if (typeof adapter.fetchConversationByUrl === "function") {
    try {
      payload = await adapter.fetchConversationByUrl(window.location.href);
      viaApi = payload !== null;
    } catch {
      payload = null;
    }
  }
  if (!payload) {
    try {
      payload = adapter.captureFromDom(document, window.location);
    } catch (error: unknown) {
      return {
        ok: false,
        error: `DOM capture failed: ${error instanceof Error ? error.message : String(error)}`,
      };
    }
  }
  if (!payload) {
    return {
      ok: false,
      error:
        "No visible conversation could be captured on this page. Open a conversation with messages and try again.",
    };
  }
  const metadataSource =
    payload.metadata && typeof payload.metadata === "object"
      ? (payload.metadata as Record<string, unknown>).source
      : undefined;
  const result = await sendIngestDetailed(payload);
  const conversationId = result.details?.conversationId;
  if (result.ok && conversationId) {
    void uploadAuthenticatedAssets(adapter.platform, payload, conversationId);
  }
  return {
    ...result,
    viaApi: viaApi || metadataSource === "history_api",
    platform: adapter.platform,
    conversationTitle: payload.title,
    messages: payload.messages.length,
  };
}
