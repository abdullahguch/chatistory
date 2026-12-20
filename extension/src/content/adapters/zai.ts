import type { IngestConversationPayload } from "@chatistory/shared";
import type { Adapter } from "./types";
import { asArray, asString, hashString, isRecord } from "./util";
import {
  buildTurnPayload,
  captureDomConversation,
  extractPromptText,
  mergeCumulativeText,
  normalizeTreeChat,
  parseJsonLines,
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

/** GLM web completions stream OpenAI-style deltas, Z.ai `data.delta_content`, or ChatGLM `parts`. */
export function normalizeCompletion(
  bodyText: string,
  url: URL,
  requestBody?: string | null,
): IngestConversationPayload | null {
  const answer = readOpenAiStream(bodyText);
  let text = answer.text;
  let thinking = answer.thinking;
  let streamConvId = "";

  if (!text && !thinking) {
    for (const frame of parseJsonLines(bodyText)) {
      if (!isRecord(frame)) continue;
      streamConvId =
        asString(frame.conversation_id) ||
        asString(frame.chat_id) ||
        streamConvId;
      for (const part of asArray(frame.parts)) {
        if (!isRecord(part)) continue;
        for (const item of asArray(part.content)) {
          if (!isRecord(item)) continue;
          const chunk = asString(item.text);
          if (!chunk) continue;
          if (item.type === "think" || item.type === "reasoning") {
            thinking = mergeCumulativeText(thinking, chunk);
          } else {
            text = mergeCumulativeText(text, chunk);
          }
        }
      }
    }
  }
  if (!text && !thinking) return null;

  const request = requestRecord(requestBody);
  const externalId =
    chatIdFrom(url, requestBody) ||
    streamConvId ||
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
    answer: text,
    thinking,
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
      return (
        /^\/api\/v[12]\/chats\/[^/?#]+$/.test(url.pathname) ||
        /^\/chatglm\/backend-api\/assistant\/conversation\/[^/?#]+\/?$/.test(url.pathname)
      );
    }
    if (upper === "POST") {
      return (
        /^\/api\/v[12]\/chat\/completions\/?$/.test(url.pathname) ||
        /^\/chatglm\/backend-api\/assistant\/stream\/?$/.test(url.pathname)
      );
    }
    return false;
  },
  parseNetwork(url, bodyText, _contentType, requestBody) {
    try {
      if (/completions|\/assistant\/stream/.test(url.pathname)) {
        const payload = normalizeCompletion(bodyText, url, requestBody);
        return payload ? [payload] : [];
      }
      const match = url.pathname.match(/\/(?:chats|conversation)\/([^/?#]+)/);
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
