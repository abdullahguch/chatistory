import type { Platform } from "@chatistory/shared";
import { PAGE_MESSAGE_SOURCE } from "./adapters/types";

const MAX_BODY_CHARS = 6_000_000;
const MAX_REQUEST_CHARS = 1_000_000;
const STREAM_IDLE_FLUSH_MS = 1_500;

const PLATFORM_PATTERNS: Partial<Record<Platform, RegExp[]>> = {
  chatgpt: [
    /^\/backend-api\/(?:f\/)?conversation(?:\/[^/?#]+)?(?:[/?#]|$)/,
  ],
  claude: [
    /^\/api\/organizations\/[^/]+\/chat_conversations\/[^/?#]+/,
  ],
  gemini: [/batchexecute|BardChatUi\/data/i],
  grok: [
    /^\/rest\/app-chat\/conversations/,
    /\/grok\/add_response\.json/i,
    /\/grok\/conversation/i,
    /GrokConversation/i,
  ],
  deepseek: [
    /^\/api\/v0\/chat\/history_messages/,
    /^\/api\/v0\/chat\/completion/,
  ],
  mistral: [
    /^\/api\/conversations\/[^/?#]+/,
    /^\/api\/chat(?:[/?#]|$)/,
    /^\/api\/trpc\//,
    /[?&]_rsc=/,
  ],
  qwen: [
    /^\/api\/v[12]\/chats\/[^/?#]+/,
    /^\/api\/v[12]\/chat\/completions/,
  ],
  kimi: [
    /^\/apiv2\/kimi\.gateway\.chat\.v1\.ChatService\/(?:ListMessages|GetChat|Chat)/,
    /^\/api\/chat\/[^/?#]+\/(?:messages|completion)/,
  ],
  zai: [
    /^\/api\/v[12]\/chats\/[^/?#]+/,
    /^\/api\/v[12]\/chat\/completions/,
    /^\/chatglm\/backend-api\//,
  ],
  poe: [/^\/api\/gql(?:_POST|_GET)?/],
  meta_ai: [/^\/api\/graphql/],
  copilot: [
    /^\/c\/api\/chat/,
    /^\/c\/api\/conversations\/[^/?#]+/,
  ],
  perplexity: [
    /^\/(?:api|rest)\/thread\/[^/?#]+/,
    /^\/rest\/sse\/perplexity_ask/,
  ],
  pi: [/^\/api\/chat/, /^\/api\/(?:v1\/)?conversations\/[^/?#]+/],
  character_ai: [
    /^\/chat\/history\/msgs\/user/,
    /^\/chat\/streaming/,
    /^\/turns(?:\/|$)/,
  ],
  you_com: [/^\/api\/streamingSearch/, /^\/api\/chat/],
};

const WS_PATTERNS: Partial<Record<Platform, RegExp[]>> = {
  copilot: [/\/c\/api\/chat/i],
  character_ai: [/\/ws\/?/i],
  poe: [/tch\.poe\.com/i],
};

interface HookState {
  __chatistoryNetworkHookInstalled?: boolean;
}

function serializeBody(body: unknown): string | null {
  if (typeof body === "string") return body;
  if (body instanceof URLSearchParams) return body.toString();
  if (typeof FormData !== "undefined" && body instanceof FormData) {
    const params = new URLSearchParams();
    body.forEach((value, key) => {
      if (typeof value === "string") params.append(key, value);
    });
    const encoded = params.toString();
    return encoded || null;
  }
  if (body instanceof ArrayBuffer) {
    if (body.byteLength > MAX_REQUEST_CHARS) return null;
    try {
      return new TextDecoder().decode(body);
    } catch {
      return null;
    }
  }
  if (ArrayBuffer.isView(body)) {
    if (body.byteLength > MAX_REQUEST_CHARS) return null;
    try {
      return new TextDecoder().decode(body);
    } catch {
      return null;
    }
  }
  return null;
}

/**
 * Runs in the page's MAIN world at `document_start`. Hooks `fetch`,
 * `XMLHttpRequest`, `EventSource`, and `WebSocket` non-destructively and posts
 * matching response bodies to the isolated relay, which owns all parsing and
 * validation.
 */
export function installNetworkHook(platform: Platform): void {
  const patterns = PLATFORM_PATTERNS[platform] ?? [];
  const wsPatterns = WS_PATTERNS[platform] ?? [];
  if (patterns.length === 0 && wsPatterns.length === 0) return;

  const host = window as unknown as HookState;
  if (host.__chatistoryNetworkHookInstalled) return;
  host.__chatistoryNetworkHookInstalled = true;

  const matches = (rawUrl: string): boolean => {
    try {
      const url = new URL(rawUrl, window.location.href);
      if (url.protocol !== "https:" && url.protocol !== "http:") return false;
      const target = `${url.pathname}${url.search}`;
      return patterns.some((pattern) => pattern.test(target));
    } catch {
      return false;
    }
  };

  const matchesWs = (rawUrl: string): boolean => {
    if (wsPatterns.length === 0) return false;
    try {
      const url = new URL(rawUrl, window.location.href);
      if (url.protocol !== "wss:" && url.protocol !== "ws:") return false;
      const target = `${url.hostname}${url.pathname}${url.search}`;
      return wsPatterns.some((pattern) => pattern.test(target));
    } catch {
      return false;
    }
  };

  const postResponse = (input: {
    url: string;
    method: string;
    status: number;
    contentType: string;
    body: string;
    requestBody?: string | null;
  }): void => {
    if (!input.body) return;
    let body = input.body;
    if (body.length > MAX_BODY_CHARS) body = body.slice(0, MAX_BODY_CHARS);
    let requestBody: string | null = null;
    if (typeof input.requestBody === "string" && input.requestBody.length > 0) {
      requestBody =
        input.requestBody.length > MAX_REQUEST_CHARS
          ? input.requestBody.slice(0, MAX_REQUEST_CHARS)
          : input.requestBody;
    }
    try {
      window.postMessage(
        {
          source: PAGE_MESSAGE_SOURCE,
          type: "network",
          platform,
          url: input.url,
          method: input.method,
          status: input.status,
          contentType: input.contentType,
          body,
          requestBody,
        },
        window.location.origin && window.location.origin !== "null"
          ? window.location.origin
          : "*",
      );
    } catch {
      // postMessage can fail on pages with exotic CSP/origin setups.
    }
  };

  // ---- fetch -------------------------------------------------------------
  const originalFetch = window.fetch;
  if (typeof originalFetch === "function") {
    const wrappedFetch = function (
      this: unknown,
      input: RequestInfo | URL,
      init?: RequestInit,
    ): Promise<Response> {
      let rawUrl = "";
      let method = "GET";
      let requestBodyPromise: Promise<string | null> | null = null;
      let syncRequestBody: string | null = null;

      try {
        if (typeof input === "string") {
          rawUrl = input;
        } else if (input instanceof URL) {
          rawUrl = input.href;
        } else if (input && typeof input === "object" && "url" in input) {
          rawUrl = input.url;
          method = input.method || "GET";
          if (!init?.body && typeof Request !== "undefined" && input instanceof Request) {
            if (rawUrl && matches(rawUrl)) {
              requestBodyPromise = input
                .clone()
                .text()
                .then((text) => text || null)
                .catch(() => null);
            }
          }
        }
        if (init?.method) method = init.method;
        method = method.toUpperCase();

        if (init?.body !== undefined && init.body !== null) {
          syncRequestBody = serializeBody(init.body);
          if (syncRequestBody === null && typeof Blob !== "undefined" && init.body instanceof Blob) {
            if (rawUrl && matches(rawUrl) && init.body.size <= MAX_REQUEST_CHARS) {
              requestBodyPromise = init.body
                .text()
                .then((text) => text || null)
                .catch(() => null);
            }
          }
        }
      } catch {
        // Never interfere with the page's request.
      }

      const promise = originalFetch.call(this as Window, input, init);

      try {
        if (rawUrl && matches(rawUrl)) {
          const absoluteUrl = new URL(rawUrl, window.location.href).href;
          promise
            .then(async (response) => {
              try {
                if (!response || !response.ok) return;
                const contentType = response.headers.get("content-type") ?? "";
                const requestBody =
                  syncRequestBody ?? (requestBodyPromise ? await requestBodyPromise : null);
                const clone = response.clone();
                const isStream =
                  /event-stream|ndjson|stream/i.test(contentType) &&
                  clone.body &&
                  typeof clone.body.getReader === "function";

                if (isStream && clone.body) {
                  const reader = clone.body.getReader();
                  const decoder = new TextDecoder();
                  let collected = "";
                  try {
                    while (collected.length < MAX_BODY_CHARS) {
                      const { done, value } = await reader.read();
                      if (done) break;
                      if (value) collected += decoder.decode(value, { stream: true });
                    }
                    collected += decoder.decode();
                  } catch {
                    // User pressed "Stop generating" or network dropped; still
                    // forward whatever partial text was accumulated.
                  }
                  if (collected) {
                    postResponse({
                      url: absoluteUrl,
                      method,
                      status: response.status,
                      contentType,
                      body: collected,
                      requestBody,
                    });
                  }
                } else {
                  const text = await clone.text();
                  postResponse({
                    url: absoluteUrl,
                    method,
                    status: response.status,
                    contentType,
                    body: text,
                    requestBody,
                  });
                }
              } catch {
                // Ignore opaque or already-consumed responses.
              }
            })
            .catch(() => undefined);
        }
      } catch {
        // Never interfere with the page's request.
      }
      return promise;
    };
    window.fetch = wrappedFetch as typeof window.fetch;
  }

  // ---- XMLHttpRequest ----------------------------------------------------
  if (typeof XMLHttpRequest !== "undefined") {
    const prototype = XMLHttpRequest.prototype;
    const originalOpen = prototype.open;
    const originalSend = prototype.send;
    const requestMeta = new WeakMap<
      XMLHttpRequest,
      { method: string; url: string; requestBody: string | null }
    >();

    prototype.open = function (
      this: XMLHttpRequest,
      method: string,
      url: string | URL,
      ...rest: unknown[]
    ): void {
      try {
        requestMeta.set(this, {
          method: String(method || "GET").toUpperCase(),
          url: String(url),
          requestBody: null,
        });
      } catch {
        // Ignore malformed calls.
      }
      (
        originalOpen as unknown as (
          this: XMLHttpRequest,
          ...args: unknown[]
        ) => void
      ).apply(this, [method, url, ...rest]);
    } as typeof prototype.open;

    prototype.send = function (
      this: XMLHttpRequest,
      body?: Document | XMLHttpRequestBodyInit | null,
    ): void {
      try {
        const meta = requestMeta.get(this);
        if (meta) {
          if (body !== undefined && body !== null) {
            meta.requestBody = serializeBody(body);
          }
          if (matches(meta.url)) {
            this.addEventListener("loadend", () => {
              try {
                if (this.status < 200 || this.status >= 300) return;
                let text = "";
                if (this.responseType === "" || this.responseType === "text") {
                  text = this.responseText;
                } else if (this.responseType === "json" && this.response !== null) {
                  text = JSON.stringify(this.response);
                } else if (
                  this.responseType === "arraybuffer" &&
                  this.response instanceof ArrayBuffer &&
                  this.response.byteLength <= 4_000_000
                ) {
                  text = new TextDecoder().decode(this.response);
                }
                postResponse({
                  url: new URL(meta.url, window.location.href).href,
                  method: meta.method,
                  status: this.status,
                  contentType: this.getResponseHeader("content-type") ?? "",
                  body: text,
                  requestBody: meta.requestBody,
                });
              } catch {
                // Ignore individual XHR capture failures.
              }
            });
          }
        }
      } catch {
        // Never interfere with the page's request.
      }
      (
        originalSend as unknown as (this: XMLHttpRequest, body?: unknown) => void
      ).call(this, body);
    } as typeof prototype.send;
  }

  // ---- EventSource -------------------------------------------------------
  if (typeof EventSource !== "undefined") {
    const OriginalEventSource = window.EventSource;
    const WrappedEventSource = function (
      this: EventSource,
      url: string | URL,
      eventSourceInitDict?: EventSourceInit,
    ): EventSource {
      const es = new OriginalEventSource(url, eventSourceInitDict);
      const rawUrl = typeof url === "string" ? url : url.href;
      if (matches(rawUrl)) {
        const absoluteUrl = new URL(rawUrl, window.location.href).href;
        const lines: string[] = [];
        let timer: ReturnType<typeof setTimeout> | null = null;
        const flush = (): void => {
          if (timer !== null) {
            clearTimeout(timer);
            timer = null;
          }
          if (lines.length === 0) return;
          const body = lines.join("\n");
          lines.length = 0;
          postResponse({
            url: absoluteUrl,
            method: "GET",
            status: 200,
            contentType: "text/event-stream",
            body,
            requestBody: null,
          });
        };
        es.addEventListener("message", (event: MessageEvent<unknown>) => {
          if (typeof event.data === "string" && lines.length < 5000) {
            lines.push(`data: ${event.data}`);
            if (timer !== null) clearTimeout(timer);
            timer = setTimeout(flush, STREAM_IDLE_FLUSH_MS);
          }
        });
        es.addEventListener("error", flush);
      }
      return es;
    } as unknown as typeof EventSource;
    WrappedEventSource.prototype = OriginalEventSource.prototype;
    (WrappedEventSource as unknown as { CONNECTING: number }).CONNECTING =
      OriginalEventSource.CONNECTING;
    (WrappedEventSource as unknown as { OPEN: number }).OPEN =
      OriginalEventSource.OPEN;
    (WrappedEventSource as unknown as { CLOSED: number }).CLOSED =
      OriginalEventSource.CLOSED;
    window.EventSource = WrappedEventSource;
  }

  // ---- WebSocket ---------------------------------------------------------
  if (typeof WebSocket !== "undefined" && wsPatterns.length > 0) {
    const OriginalWebSocket = window.WebSocket;
    const WrappedWebSocket = function (
      this: WebSocket,
      url: string | URL,
      protocols?: string | string[],
    ): WebSocket {
      const ws =
        protocols !== undefined
          ? new OriginalWebSocket(url, protocols)
          : new OriginalWebSocket(url);
      const rawUrl = typeof url === "string" ? url : url.href;
      if (matchesWs(rawUrl)) {
        const frames: string[] = [];
        let lastSent: string | null = null;
        let timer: ReturnType<typeof setTimeout> | null = null;
        const originalWsSend = ws.send.bind(ws);
        ws.send = (data: string | ArrayBufferLike | Blob | ArrayBufferView): void => {
          if (typeof data === "string") {
            lastSent = data.length > MAX_REQUEST_CHARS ? data.slice(0, MAX_REQUEST_CHARS) : data;
          }
          originalWsSend(data);
        };
        const flush = (): void => {
          if (timer !== null) {
            clearTimeout(timer);
            timer = null;
          }
          if (frames.length === 0) return;
          const body = frames.join("\n");
          frames.length = 0;
          postResponse({
            url: rawUrl,
            method: "WS",
            status: 200,
            contentType: "application/x-ndjson",
            body,
            requestBody: lastSent,
          });
        };
        ws.addEventListener("message", (event: MessageEvent<unknown>) => {
          if (typeof event.data === "string" && frames.length < 5000) {
            frames.push(event.data);
            if (timer !== null) clearTimeout(timer);
            timer = setTimeout(flush, STREAM_IDLE_FLUSH_MS);
          }
        });
        ws.addEventListener("close", flush);
      }
      return ws;
    } as unknown as typeof WebSocket;
    WrappedWebSocket.prototype = OriginalWebSocket.prototype;
    (WrappedWebSocket as unknown as { CONNECTING: number }).CONNECTING =
      OriginalWebSocket.CONNECTING;
    (WrappedWebSocket as unknown as { OPEN: number }).OPEN =
      OriginalWebSocket.OPEN;
    (WrappedWebSocket as unknown as { CLOSING: number }).CLOSING =
      OriginalWebSocket.CLOSING;
    (WrappedWebSocket as unknown as { CLOSED: number }).CLOSED =
      OriginalWebSocket.CLOSED;
    window.WebSocket = WrappedWebSocket;
  }
}
