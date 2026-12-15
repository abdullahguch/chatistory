import type { Adapter } from "./adapters/types";
import { PAGE_MESSAGE_SOURCE } from "./adapters/types";
import { sendIngestDetailed } from "./bridge";
import type { IngestResult } from "../shared";

const MAX_BODY_CHARS = 8_000_000;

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

/**
 * Installed in the isolated content-script world. Receives raw network
 * responses posted by the page-world hook, normalizes them with the isolated
 * adapter and forwards canonical payloads to the background worker.
 */
export function installContentRelay(adapter: Adapter): void {
  window.addEventListener("message", (event: MessageEvent<unknown>) => {
    if (event.source !== window) return;
    const data = event.data;
    if (!isNetworkMessage(data)) return;
    if (data.platform !== adapter.platform) return;
    if (!data.body || data.body.length > MAX_BODY_CHARS) return;

    let url: URL;
    try {
      url = new URL(data.url, window.location.href);
    } catch {
      return;
    }
    if (url.protocol !== "https:" && url.protocol !== "http:") return;
    if (url.hostname !== window.location.hostname) return;

    try {
      if (!adapter.matchesNetwork(url, data.method)) return;
      const contentType = typeof data.contentType === "string" ? data.contentType : "";
      const requestBody =
        typeof data.requestBody === "string" ? data.requestBody : null;
      const payloads = adapter.parseNetwork(url, data.body, contentType, requestBody);
      for (const payload of payloads) {
        void sendIngestDetailed(payload).catch(() => undefined);
      }
    } catch {
      // Malformed payloads or provider changes must never break the page.
    }
  });

  chrome.runtime.onMessage.addListener(
    (
      message: unknown,
      _sender: chrome.runtime.MessageSender,
      sendResponse: (response: IngestResult) => void,
    ) => {
      if (!message || typeof message !== "object") return false;
      const type = (message as { type?: unknown }).type;
      if (type === "chatistory:ping") {
        sendResponse({ ok: true, platform: adapter.platform, messages: 0 });
        return false;
      }
      if (type === "chatistory:capture") {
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
  let payload;
  try {
    payload = adapter.captureFromDom(document, window.location);
  } catch (error: unknown) {
    return {
      ok: false,
      error: `DOM capture failed: ${error instanceof Error ? error.message : String(error)}`,
    };
  }
  if (!payload) {
    return {
      ok: false,
      error:
        "No visible conversation could be captured on this page. Open a conversation with messages and try again.",
    };
  }
  const result = await sendIngestDetailed(payload);
  return {
    ...result,
    platform: adapter.platform,
    conversationTitle: payload.title,
    messages: payload.messages.length,
  };
}
