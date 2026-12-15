import type { Platform } from "@chatistory/shared";
import { PAGE_MESSAGE_SOURCE } from "./adapters/types";

const MAX_BODY_CHARS = 6_000_000;
const MAX_REQUEST_CHARS = 1_000_000;

const PLATFORM_PATTERNS: Partial<Record<Platform, RegExp[]>> = {
  chatgpt: [/^\/backend-api\/conversation\/[^/?#]+/],
  claude: [/^\/api\/organizations\/[^/]+\/chat_conversations\/[^/?#]+/],
  gemini: [/batchexecute|BardChatUi\/data/i],
  grok: [
    /^\/rest\/app-chat\/conversations/,
    /\/grok\/add_response\.json/i,
    /\/grok\/conversation/i,
  ],
  deepseek: [/^\/api\/v0\/chat\/history_messages/],
  mistral: [/^\/api\/conversations\/[^/?#]+/],
  qwen: [
    /^\/api\/v[12]\/chats\/[^/?#]+/,
    /^\/api\/v[12]\/chat\/completions/,
  ],
  kimi: [
    /^\/apiv2\/kimi\.gateway\.chat\.v1\.ChatService\/(?:ListMessages|GetChat)/,
    /^\/api\/chat\/[^/?#]+\/messages/,
  ],
  zai: [
    /^\/api\/v[12]\/chats\/[^/?#]+/,
    /^\/api\/v[12]\/chat\/completions/,
  ],
  poe: [/^\/api\/gql(?:_POST|_GET)?/],
  meta_ai: [/^\/api\/graphql/],
  copilot: [
    /^\/c\/api\/chat/,
    /^\/c\/api\/conversations\/[^/?#]+/,
  ],
  perplexity: [
    /^\/api\/thread\/[^/?#]+/,
    /^\/rest\/sse\/perplexity_ask/,
  ],
  pi: [/^\/api\/chat/, /^\/api\/(?:v1\/)?conversations\/[^/?#]+/],
  character_ai: [
    /^\/chat\/history\/msgs\/user/,
    /^\/chat\/streaming/,
    /^\/turns/,
  ],
  you_com: [/^\/api\/streamingSearch/, /^\/api\/chat/],
};

interface HookState {
  __chatistoryNetworkHookInstalled?: boolean;
}

/**
 * Runs in the page's MAIN world at `document_start`. Hooks `fetch` and
 * `XMLHttpRequest` non-destructively and posts matching response bodies to the
 * isolated relay, which owns all parsing and validation.
 */
export function installNetworkHook(platform: Platform): void {
  const patterns = PLATFORM_PATTERNS[platform] ?? [];
  if (patterns.length === 0) return;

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
      const promise = originalFetch.call(this as Window, input, init);
      try {
        let rawUrl = "";
        let method = "GET";
        if (typeof input === "string") {
          rawUrl = input;
        } else if (input instanceof URL) {
          rawUrl = input.href;
        } else if (input && typeof input === "object" && "url" in input) {
          rawUrl = input.url;
          method = input.method || "GET";
        }
        if (init?.method) method = init.method;
        method = method.toUpperCase();

        let requestBody: string | null = null;
        if (typeof init?.body === "string") {
          requestBody = init.body;
        } else if (init?.body instanceof URLSearchParams) {
          requestBody = init.body.toString();
        }

        if (rawUrl && matches(rawUrl)) {
          const absoluteUrl = new URL(rawUrl, window.location.href).href;
          promise
            .then((response) => {
              try {
                if (!response || !response.ok) return;
                const contentType = response.headers.get("content-type") ?? "";
                void response
                  .clone()
                  .text()
                  .then((text) => {
                    postResponse({
                      url: absoluteUrl,
                      method,
                      status: response.status,
                      contentType,
                      body: text,
                      requestBody,
                    });
                  })
                  .catch(() => undefined);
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
          if (typeof body === "string") {
            meta.requestBody = body;
          } else if (body instanceof URLSearchParams) {
            meta.requestBody = body.toString();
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
                } else if (this.responseType === "arraybuffer" && this.response instanceof ArrayBuffer) {
                  // Only decode small text-like buffers.
                  if (this.response.byteLength <= 512_000) {
                    text = new TextDecoder().decode(this.response);
                  }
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
}
