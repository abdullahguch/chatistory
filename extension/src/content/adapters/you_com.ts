import type { IngestConversationPayload } from "@chatistory/shared";
import type { Adapter } from "./types";
import { asString, hashString, isRecord } from "./util";
import {
  buildTurnPayload,
  captureDomConversation,
  extractPromptText,
  parseJsonLines,
  requestRecord,
} from "./web";

interface StreamResult {
  text: string;
  conversationId: string;
}

/**
 * You.com streams its answer as SSE events. The classic YouChat stream sends
 * `youChatToken` chunks; newer payloads wrap the same field in `data`.
 */
function readYouStream(bodyText: string): StreamResult {
  let text = "";
  let conversationId = "";

  for (const value of parseJsonLines(bodyText)) {
    if (!isRecord(value)) continue;
    const record = isRecord(value.data) ? value.data : value;
    const token = asString(record.youChatToken);
    if (token) text += token;
    const message = isRecord(record.youChatServerMessage)
      ? record.youChatServerMessage
      : null;
    if (message) {
      conversationId =
        asString(message.chatId) ||
        asString(message.conversationId) ||
        conversationId;
    }
    conversationId =
      asString(record.chatId) ||
      asString(record.conversationId) ||
      conversationId;
  }
  return { text: text.trim(), conversationId };
}

export function normalizeStream(
  bodyText: string,
  url: URL,
  requestBody?: string | null,
): IngestConversationPayload | null {
  const stream = readYouStream(bodyText);
  if (!stream.text) return null;

  const request = requestRecord(requestBody);
  const externalId =
    stream.conversationId ||
    url.searchParams.get("cid") ||
    url.searchParams.get("chatId") ||
    url.searchParams.get("conversationId") ||
    asString(request.cid) ||
    asString(request.chatId) ||
    asString(request.conversationId) ||
    `web-you-${hashString(`${url.pathname}:${bodyText.slice(0, 256)}`)}`;

  const prompt =
    url.searchParams.get("q")?.trim() ||
    extractPromptText(requestBody);

  return buildTurnPayload({
    platform: "you_com",
    externalId,
    prompt,
    answer: stream.text,
    modelSlug: url.searchParams.get("model") || asString(request.model) || null,
    metadata: { source: "you_com" },
  });
}

function captureFromDom(
  doc: Document,
  location: Location,
): IngestConversationPayload | null {
  const captured = captureDomConversation(doc, location, {
    platform: "you_com",
    idPattern: /\/chat\/([0-9a-zA-Z-]{8,})/,
    titleSuffixes: [/\s*[-|·]\s*(You\.com|YouChat)\s*$/i],
    seed: "you-com",
  });
  if (captured && !captured.external_id.startsWith("web-")) return captured;
  const cid = new URLSearchParams(location.search).get("cid")?.trim();
  if (captured && cid) {
    return { ...captured, external_id: cid };
  }
  return captured;
}

export const youComAdapter: Adapter = {
  platform: "you_com",
  matchesNetwork(url, method) {
    const upper = method.toUpperCase();
    if (upper === "GET") {
      return (
        /^\/api\/streamingSearch\/?$/.test(url.pathname) ||
        /^\/api\/(?:getChat|chat\/)/.test(url.pathname)
      );
    }
    if (upper === "POST") {
      return /^\/api\/chat\/?$/.test(url.pathname);
    }
    return false;
  },
  parseNetwork(url, bodyText, _contentType, requestBody) {
    try {
      const payload = normalizeStream(bodyText, url, requestBody);
      return payload ? [payload] : [];
    } catch {
      return [];
    }
  },
  captureFromDom,
};
