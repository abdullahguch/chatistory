import type { IngestConversationPayload } from "@chatistory/shared";
import type { Adapter } from "./types";
import { asArray, asString, hashString, isRecord } from "./util";
import {
  buildTurnPayload,
  captureDomConversation,
  extractPromptText,
  finalizeWebPayload,
  mergeStreamText,
  normalizeWebMessages,
  parseJsonLines,
  requestRecord,
  tryParseJson,
} from "./web";

/**
 * Character.AI history replies (`POST /chat/history/msgs/user/`) return
 * `messages[]` with `src__is_human`, `text`, `src_char.name` and optional
 * `origin_id` / `parent_msg_id` links.
 */
export function normalizeHistory(
  raw: unknown,
  fallbackId?: string,
): IngestConversationPayload | null {
  if (!isRecord(raw)) return null;
  const rawMessages = asArray(raw.messages).filter(isRecord);
  if (rawMessages.length === 0) return null;

  const externalId = asString(fallbackId);
  if (!externalId) return null;

  const records = rawMessages.map((message, index) => ({
    id:
      asString(message.id) ||
      asString(message.message_id) ||
      `${externalId}-msg-${index}`,
    parent_id:
      asString(message.parent_msg_id) ||
      asString(message.parent_id) ||
      asString(message.origin_id) ||
      null,
    role: message.src__is_human === true ? "user" : "assistant",
    content: message.text ?? message.content,
    created_at: message.created_at ?? message.timestamp,
    model: isRecord(message.src_char)
      ? asString(message.src_char.name) || null
      : null,
  }));

  const messages = normalizeWebMessages(records, {
    idPrefix: `${externalId}-msg`,
  });
  if (messages.length === 0) return null;

  return finalizeWebPayload({
    platform: "character_ai",
    externalId,
    title: "",
    modelSlug: null,
    createdAt: messages[0]?.created_at ?? 0,
    updatedAt: 0,
    messages,
    metadata: { source: "character_ai" },
  });
}

/**
 * `POST /chat/streaming/` sends SSE turns. Each turn lists candidates whose
 * `raw_content` grows over the stream; the primary candidate is preferred.
 */
export function normalizeStream(
  bodyText: string,
  url: URL,
  requestBody?: string | null,
): IngestConversationPayload | null {
  const candidates = new Map<string, string>();
  let primary = "";
  let chatId = "";

  for (const value of parseJsonLines(bodyText)) {
    if (!isRecord(value)) continue;
    const turn = isRecord(value.turn) ? value.turn : null;
    if (!turn) continue;
    const turnKey = isRecord(turn.turn_key) ? turn.turn_key : null;
    if (turnKey) chatId = asString(turnKey.chat_id) || chatId;
    primary = asString(turn.primary_candidate_id) || primary;
    for (const candidate of asArray(turn.candidates)) {
      if (!isRecord(candidate)) continue;
      const id = asString(candidate.candidate_id) || "0";
      const text = asString(candidate.raw_content);
      if (!text) continue;
      candidates.set(id, mergeStreamText(candidates.get(id) ?? "", text));
    }
  }

  const preferred =
    (primary && candidates.get(primary)) ||
    [...candidates.values()].sort((a, b) => b.length - a.length)[0] ||
    "";
  if (!preferred) return null;

  const request = requestRecord(requestBody);
  const externalId =
    asString(request.history_external_id) ||
    chatId ||
    `web-character-ai-${hashString(`${url.pathname}:${bodyText.slice(0, 256)}`)}`;

  return buildTurnPayload({
    platform: "character_ai",
    externalId,
    prompt: extractPromptText(requestBody),
    answer: preferred,
    metadata: { source: "character_ai" },
  });
}

function captureFromDom(
  doc: Document,
  location: Location,
): IngestConversationPayload | null {
  return captureDomConversation(doc, location, {
    platform: "character_ai",
    idPattern: /\/chat\/([0-9a-zA-Z_-]{8,})/,
    titleSuffixes: [/\s*[-|·]\s*Character\.AI\s*$/i],
    seed: "character-ai",
  });
}

export const characterAiAdapter: Adapter = {
  platform: "character_ai",
  matchesNetwork(url, method) {
    const upper = method.toUpperCase();
    if (upper === "POST") {
      return (
        /^\/chat\/history\/msgs\/user\/?$/.test(url.pathname) ||
        /^\/chat\/streaming\/?$/.test(url.pathname) ||
        /^\/turns\/?$/.test(url.pathname)
      );
    }
    return false;
  },
  parseNetwork(url, bodyText, _contentType, requestBody) {
    try {
      const request = requestRecord(requestBody);
      const fallbackId =
        url.searchParams.get("history_external_id") ||
        asString(request.history_external_id) ||
        undefined;
      if (/\/chat\/streaming/.test(url.pathname) || /\/turns/.test(url.pathname)) {
        const payload = normalizeStream(bodyText, url, requestBody);
        return payload ? [payload] : [];
      }
      const parsed = tryParseJson(bodyText.trim());
      if (parsed === undefined) return [];
      const payload = normalizeHistory(parsed, fallbackId);
      return payload ? [payload] : [];
    } catch {
      return [];
    }
  },
  captureFromDom,
};
