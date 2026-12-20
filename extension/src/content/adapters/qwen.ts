import type { IngestConversationPayload } from "@chatistory/shared";
import type { Adapter } from "./types";
import { asString, hashString, isRecord } from "./util";
import {
  buildTurnPayload,
  captureDomConversation,
  extractPromptText,
  normalizeTreeChat,
  parseJsonLines,
  readOpenAiStream,
  requestRecord,
  tryParseJson,
} from "./web";

function chatIdFrom(
  url: URL,
  requestBody: string | null | undefined,
  bodyText?: string,
): string {
  const fromQuery =
    url.searchParams.get("chat_id") ?? url.searchParams.get("conversation_id");
  if (fromQuery) return fromQuery;
  const body = requestRecord(requestBody);
  const fromReq =
    asString(body.chat_id) ||
    asString(body.conversation_id) ||
    asString(body.chatId);
  if (fromReq) return fromReq;
  if (bodyText) {
    for (const frame of parseJsonLines(bodyText)) {
      if (!isRecord(frame)) continue;
      const fromFrame =
        asString(frame.chat_id) ||
        asString(frame.conversation_id) ||
        (isRecord(frame.response) ? asString(frame.response.chat_id) : "");
      if (fromFrame) return fromFrame;
    }
  }
  return "";
}

/**
 * Qwen Chat returns `data.chat.history.messages` as an id→message map where
 * each entry carries a native `parentId`, so the tree survives round-trips.
 */
export function normalizeChat(
  raw: unknown,
  fallbackId?: string,
): IngestConversationPayload | null {
  return normalizeTreeChat(raw, { platform: "qwen", fallbackId });
}

/** Streaming `/api/v2/chat/completions` responses become a prompt/answer pair. */
export function normalizeCompletion(
  bodyText: string,
  url: URL,
  requestBody?: string | null,
): IngestConversationPayload | null {
  const answer = readOpenAiStream(bodyText);
  if (!answer.text && !answer.thinking) return null;

  const request = requestRecord(requestBody);
  const externalId =
    chatIdFrom(url, requestBody, bodyText) ||
    asString(request.response_id) ||
    `web-qwen-${hashString(`${url.pathname}:${bodyText.slice(0, 256)}`)}`;
  const model = asString(request.model) || asString(request.model_id) || null;

  return buildTurnPayload({
    platform: "qwen",
    externalId,
    prompt: extractPromptText(requestBody),
    answer: answer.text,
    thinking: answer.thinking,
    modelSlug: model,
    metadata: { source: "qwen" },
  });
}

function captureFromDom(
  doc: Document,
  location: Location,
): IngestConversationPayload | null {
  return captureDomConversation(doc, location, {
    platform: "qwen",
    idPattern: /\/(?:c|chat)\/([0-9a-zA-Z-]{8,})/,
    titleSuffixes: [
      /\s*[-|·]\s*(Qwen|Qwen Chat|Qwen3|通义千问)\s*$/i,
    ],
    seed: "qwen",
  });
}

export const qwenAdapter: Adapter = {
  platform: "qwen",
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
