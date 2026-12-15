import type { IngestConversationPayload } from "@chatistory/shared";
import type { Adapter } from "./types";
import { asString, hashString, isRecord } from "./util";
import {
  buildTurnPayload,
  captureDomConversation,
  extractPromptText,
  mergeStreamText,
  normalizeTreeChat,
  parseJsonLines,
  readOpenAiStream,
  requestRecord,
  tryParseJson,
} from "./web";

/**
 * Copilot's persisted conversation payloads (`GET /c/api/conversations/<id>`)
 * carry `messages[]` with `author` (`user` / `bot`), `text` and `createdAt`.
 */
export function normalizeConversation(
  raw: unknown,
  fallbackId?: string,
): IngestConversationPayload | null {
  return normalizeTreeChat(raw, { platform: "copilot", fallbackId });
}

/**
 * `POST /c/api/chat` streams NDJSON/SSE events. Depending on the deployment an
 * event carries the text in `text`, `delta` (string or `{ content }`) or the
 * regular OpenAI `choices[].delta.content`, so every shape is merged.
 */
export function normalizeChatStream(
  bodyText: string,
  url: URL,
  requestBody?: string | null,
): IngestConversationPayload | null {
  let answer = "";
  let thinking = "";

  for (const value of parseJsonLines(bodyText)) {
    if (!isRecord(value)) continue;
    if (typeof value.text === "string") answer = mergeStreamText(answer, value.text);
    if (typeof value.delta === "string") answer = mergeStreamText(answer, value.delta);
    if (isRecord(value.delta)) {
      const content = asString(value.delta.content) || asString(value.delta.text);
      if (content) answer = mergeStreamText(answer, content);
      const reasoning =
        asString(value.delta.reasoning_content) || asString(value.delta.thinking);
      if (reasoning) thinking = mergeStreamText(thinking, reasoning);
    }
    const message = isRecord(value.message) ? value.message : null;
    if (message) {
      const content = asString(message.text) || asString(message.content);
      if (content) answer = mergeStreamText(answer, content);
    }
  }

  const openAi = readOpenAiStream(bodyText);
  answer = mergeStreamText(answer, openAi.text);
  thinking = mergeStreamText(thinking, openAi.thinking);
  if (!answer && !thinking) return null;

  const request = requestRecord(requestBody);
  const externalId =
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
      return /^\/c\/api\/conversations\/[^/?#]+\/?$/.test(url.pathname);
    }
    if (upper === "POST") {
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
