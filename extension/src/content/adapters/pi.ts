import type { IngestConversationPayload } from "@chatistory/shared";
import type { Adapter } from "./types";
import { asString, hashString, isRecord } from "./util";
import {
  buildTurnPayload,
  captureDomConversation,
  extractPromptText,
  mergeCumulativeText,
  normalizeTreeChat,
  parseJsonLines,
  requestRecord,
  tryParseJson,
} from "./web";

/**
 * Pi's conversation endpoints return `{ messages: [...] }` with plain
 * `role`/`text` entries; the shared tree normalizer unwraps `data`/`chat`.
 */
export function normalizeConversation(
  raw: unknown,
  fallbackId?: string,
): IngestConversationPayload | null {
  return normalizeTreeChat(raw, { platform: "pi", fallbackId });
}

/**
 * `POST /api/chat` streams Server-Sent Events where `text` holds the full
 * answer so far, and the closing event repeats it with the conversation id.
 */
export function normalizeChatStream(
  bodyText: string,
  url: URL,
  requestBody?: string | null,
): IngestConversationPayload | null {
  let answer = "";
  let conversationId = "";

  for (const value of parseJsonLines(bodyText)) {
    if (!isRecord(value)) continue;
    if (typeof value.text === "string") answer = mergeCumulativeText(answer, value.text);
    const conversation = isRecord(value.conversation) ? value.conversation : null;
    if (conversation) conversationId = asString(conversation.id) || conversationId;
    conversationId = asString(value.conversation_id) || conversationId;
  }
  if (!answer) return null;

  const request = requestRecord(requestBody);
  const externalId =
    conversationId ||
    asString(request.conversation_id) ||
    asString(request.conversationId) ||
    `web-pi-${hashString(`${url.pathname}:${bodyText.slice(0, 256)}`)}`;

  return buildTurnPayload({
    platform: "pi",
    externalId,
    prompt: extractPromptText(requestBody),
    answer,
    modelSlug: asString(request.model) || null,
    metadata: { source: "pi" },
  });
}

function captureFromDom(
  doc: Document,
  location: Location,
): IngestConversationPayload | null {
  return captureDomConversation(doc, location, {
    platform: "pi",
    idPattern: /\/(?:talk|chat|conversation)\/([0-9a-zA-Z-]{8,})/,
    titleSuffixes: [/\s*[-|·]\s*(Pi|Inflection)\s*$/i],
    seed: "pi",
  });
}

export const piAdapter: Adapter = {
  platform: "pi",
  matchesNetwork(url, method) {
    const upper = method.toUpperCase();
    if (upper === "GET") {
      return (
        /^\/api\/(?:v1\/)?conversations\/[^/?#]+\/?$/.test(url.pathname) ||
        /^\/api\/chat\/history\/?$/.test(url.pathname)
      );
    }
    if (upper === "POST") {
      return /^\/api\/chat\/?$/.test(url.pathname);
    }
    return false;
  },
  parseNetwork(url, bodyText, _contentType, requestBody) {
    try {
      if (/\/api\/chat\/?$/.test(url.pathname)) {
        const payload = normalizeChatStream(bodyText, url, requestBody);
        return payload ? [payload] : [];
      }
      const parsed = tryParseJson(bodyText.trim());
      if (parsed === undefined) return [];
      const match = url.pathname.match(/\/conversations\/([^/?#]+)/);
      const fallbackId =
        match?.[1] ?? (url.searchParams.get("conversation") || url.searchParams.get("id") || "pi-history");
      const payload = normalizeConversation(parsed, fallbackId);
      return payload ? [payload] : [];
    } catch {
      return [];
    }
  },
  captureFromDom,
};
