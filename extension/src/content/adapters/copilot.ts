import type { IngestConversationPayload } from "@chatistory/shared";
import type { Adapter } from "./types";
import { asString, hashString, isRecord } from "./util";
import {
  appendDeltaText,
  buildTurnPayload,
  captureDomConversation,
  extractPromptText,
  mergeCumulativeText,
  mergeStreamText,
  normalizeTreeChat,
  parseJsonLines,
  readOpenAiStream,
  requestRecord,
  tryParseJson,
} from "./web";

/**
 * Copilot's persisted conversation payloads (`GET /c/api/conversations/<id>`
 * and `/history`) carry `messages[]` or `results[]`.
 */
export function normalizeConversation(
  raw: unknown,
  fallbackId?: string,
): IngestConversationPayload | null {
  if (isRecord(raw) && Array.isArray(raw.results) && !Array.isArray(raw.messages)) {
    return normalizeTreeChat({ ...raw, messages: raw.results }, { platform: "copilot", fallbackId });
  }
  return normalizeTreeChat(raw, { platform: "copilot", fallbackId });
}

/**
 * `POST /c/api/chat` and WS frames stream NDJSON/SSE events. Depending on the
 * deployment an event carries `text`, `event: "appendText"`, `delta` or
 * OpenAI `choices[].delta.content`.
 */
export function normalizeChatStream(
  bodyText: string,
  url: URL,
  requestBody?: string | null,
): IngestConversationPayload | null {
  let answer = "";
  let thinking = "";
  let streamConversationId = "";

  for (const value of parseJsonLines(bodyText)) {
    if (!isRecord(value)) continue;
    streamConversationId =
      asString(value.conversationId) ||
      asString(value.conversation_id) ||
      streamConversationId;
    if (value.event === "appendText" && typeof value.text === "string") {
      answer = appendDeltaText(answer, value.text);
      continue;
    }
    if (typeof value.text === "string") answer = mergeCumulativeText(answer, value.text);
    if (typeof value.delta === "string") answer = appendDeltaText(answer, value.delta);
    if (isRecord(value.delta)) {
      const content = asString(value.delta.content) || asString(value.delta.text);
      if (content) answer = appendDeltaText(answer, content);
      const reasoning =
        asString(value.delta.reasoning_content) || asString(value.delta.thinking);
      if (reasoning) thinking = appendDeltaText(thinking, reasoning);
    }
    const message = isRecord(value.message) ? value.message : null;
    if (message) {
      const content = asString(message.text) || asString(message.content);
      if (content) answer = mergeCumulativeText(answer, content);
    }
  }

  const openAi = readOpenAiStream(bodyText);
  if (openAi.text) answer = mergeStreamText(answer, openAi.text);
  if (openAi.thinking) thinking = mergeStreamText(thinking, openAi.thinking);
  if (!answer && !thinking) return null;

  const request = requestRecord(requestBody);
  const externalId =
    streamConversationId ||
    asString(request.conversationId) ||
    asString(request.conversation_id) ||
    url.searchParams.get("conversationId") ||
    url.searchParams.get("conversation_id") ||
    `web-copilot-${hashString(`${url.pathname}:${bodyText.slice(0, 256)}`)}`;

  return buildTurnPayload({
    platform: "copilot",
    externalId,
    prompt: extractPromptText(requestBody),
    answer,
    thinking,
    modelSlug: asString(request.model) || null,
    metadata: { source: "copilot" },
  });
}

function captureFromDom(
  doc: Document,
  location: Location,
): IngestConversationPayload | null {
  return captureDomConversation(doc, location, {
    platform: "copilot",
    idPattern: /\/(?:chats|chat|conversations)\/([0-9a-zA-Z-]{8,})/,
    titleSuffixes: [/\s*[-|·]\s*(Microsoft Copilot|Copilot)\s*$/i],
    seed: "copilot",
  });
}

export const copilotAdapter: Adapter = {
  platform: "copilot",
  matchesNetwork(url, method) {
    const upper = method.toUpperCase();
    if (upper === "GET") {
      return /^\/c\/api\/conversations\/[^/?#]+(?:\/history)?\/?$/.test(url.pathname);
    }
    if (upper === "POST" || upper === "WS") {
      return /^\/c\/api\/chat\/?$/.test(url.pathname);
    }
    return false;
  },
  parseNetwork(url, bodyText, _contentType, requestBody) {
    try {
      const parsed = tryParseJson(bodyText.trim());
      if (/\/chat\/?$/.test(url.pathname)) {
        const payload = normalizeChatStream(bodyText, url, requestBody);
        return payload ? [payload] : [];
      }
      if (parsed === undefined) return [];
      const match = url.pathname.match(/\/conversations\/([^/?#]+)/);
      const payload = normalizeConversation(parsed, match?.[1]);
      return payload ? [payload] : [];
    } catch {
      return [];
    }
  },
  captureFromDom,
};
