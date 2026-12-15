import type { IngestConversationPayload } from "@chatistory/shared";
import type { Adapter } from "./types";
import { asString, hashString } from "./util";
import {
  buildTurnPayload,
  captureDomConversation,
  extractPromptText,
  normalizeTreeChat,
  readOpenAiStream,
  requestRecord,
  tryParseJson,
} from "./web";

function chatIdFrom(
  url: URL,
  requestBody?: string | null,
): string {
  const fromQuery =
    url.searchParams.get("chat_id") ??
    url.searchParams.get("conversation_id") ??
    url.searchParams.get("id");
  if (fromQuery) return fromQuery;
  const body = requestRecord(requestBody);
  return (
    asString(body.chat_id) ||
    asString(body.chatId) ||
    asString(body.conversation_id) ||
    asString(body.conversationId)
  );
}

/**
 * Z.ai keeps GLM chats under `data.chat` with an id→message map, matching the
 * same shape Qwen uses, so the shared tree normalizer applies.
 */
export function normalizeChat(
  raw: unknown,
  fallbackId?: string,
): IngestConversationPayload | null {
  return normalizeTreeChat(raw, { platform: "zai", fallbackId });
}

/** GLM web completions stream OpenAI-style deltas. */
export function normalizeCompletion(
  bodyText: string,
  url: URL,
  requestBody?: string | null,
): IngestConversationPayload | null {
  const answer = readOpenAiStream(bodyText);
  if (!answer.text && !answer.thinking) return null;

  const request = requestRecord(requestBody);
  const externalId =
    chatIdFrom(url, requestBody) ||
    asString(request.response_id) ||
    `web-zai-${hashString(`${url.pathname}:${bodyText.slice(0, 256)}`)}`;
  const model =
    asString(request.model) ||
    asString(request.model_id) ||
    asString(request.modelId) ||
    null;

  return buildTurnPayload({
    platform: "zai",
    externalId,
    prompt: extractPromptText(requestBody),
    answer: answer.text,
    thinking: answer.thinking,
    modelSlug: model,
    metadata: { source: "zai" },
  });
}

function captureFromDom(
  doc: Document,
  location: Location,
): IngestConversationPayload | null {
  return captureDomConversation(doc, location, {
    platform: "zai",
    idPattern: /\/(?:c|chat)\/([0-9a-zA-Z-]{8,})/,
    titleSuffixes: [/\s*[-|·]\s*(Z\.?ai|Zhipu|GLM|智谱清言)\s*$/i],
    seed: "zai",
  });
}

export const zaiAdapter: Adapter = {
  platform: "zai",
  matchesNetwork(url, method) {
    const upper = method.toUpperCase();
    if (upper === "GET") {
      return /^\/api\/v[12]\/chats\/[^/?#]+$/.test(url.pathname);
    }
    if (upper === "POST") {
      return /^\/api\/v[12]\/chat\/completions\/?$/.test(url.pathname);
    }
    return false;
  },
  parseNetwork(url, bodyText, _contentType, requestBody) {
    try {
      if (/completions/.test(url.pathname)) {
        const payload = normalizeCompletion(bodyText, url, requestBody);
        return payload ? [payload] : [];
      }
      const match = url.pathname.match(/\/chats\/([^/?#]+)/);
      const fallbackId = match?.[1] ?? (chatIdFrom(url, requestBody) || undefined);
      const parsed = tryParseJson(bodyText.trim());
      if (parsed === undefined) return [];
      const payload = normalizeChat(parsed, fallbackId);
      return payload ? [payload] : [];
    } catch {
      return [];
    }
  },
  captureFromDom,
};
