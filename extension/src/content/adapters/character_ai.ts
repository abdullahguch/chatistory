import type { IngestConversationPayload } from "@chatistory/shared";
import type { Adapter } from "./types";
import { asArray, asString, hashString, isRecord } from "./util";
import {
  buildTurnPayload,
  captureDomConversation,
  extractPromptText,
  finalizeWebPayload,
  mergeCumulativeText,
  normalizeWebMessages,
  parseJsonLines,
  requestRecord,
  toEpochMillis,
  tryParseJson,
} from "./web";

/**
 * Character.AI Neo history replies (`GET /turns/<chat_id>/`) return
 * `{ turns: [...] }`. Multiple candidates become sibling branches under the
 * previous turn's primary candidate.
 */
export function normalizeNeoTurns(
  raw: unknown,
  fallbackId?: string,
): IngestConversationPayload | null {
  if (!isRecord(raw)) return null;
  const rawTurns = asArray(raw.turns).filter(isRecord);
  if (rawTurns.length === 0) return null;

  const firstKey = isRecord(rawTurns[0].turn_key) ? rawTurns[0].turn_key : null;
  const externalId =
    asString(firstKey?.chat_id) ||
    asString(raw.chat_id) ||
    asString(fallbackId);
  if (!externalId) return null;

  // Neo API returns newest-first; sort chronologically if timestamps indicate descending.
  const ordered = [...rawTurns];
  if (ordered.length >= 2) {
    const firstTs = toEpochMillis(ordered[0].create_time ?? ordered[0].last_update_time, 0);
    const lastTs = toEpochMillis(
      ordered[ordered.length - 1].create_time ?? ordered[ordered.length - 1].last_update_time,
      0,
    );
    if (firstTs > 0 && lastTs > 0 && firstTs > lastTs) {
      ordered.reverse();
    }
  }

  const records: Record<string, unknown>[] = [];
  let previousId: string | null = null;
  ordered.forEach((turn, index) => {
    const key = isRecord(turn.turn_key) ? turn.turn_key : null;
    const turnId = asString(key?.turn_id) || asString(turn.id) || `turn-${index}`;
    const author = isRecord(turn.author) ? turn.author : null;
    const isHuman = author?.is_human === true;
    const model = !isHuman ? asString(author?.name) || null : null;
    const createdAt = turn.create_time ?? turn.last_update_time;
    const primaryId = asString(turn.primary_candidate_id);
    const candidates = asArray(turn.candidates).filter(isRecord);

    if (candidates.length === 0) return;
    let nextParent: string | null = previousId;
    candidates.forEach((candidate, candIdx) => {
      const content = asString(candidate.raw_content) || asString(candidate.content);
      if (!content.trim()) return;
      const candId = asString(candidate.candidate_id) || `${candIdx}`;
      const id = candidates.length === 1 ? turnId : `${turnId}:${candId}`;
      records.push({
        id,
        parent_id: previousId,
        role: isHuman ? "user" : "assistant",
        content,
        created_at: candidate.create_time ?? createdAt,
        model,
      });
      if (candId === primaryId || (!primaryId && candIdx === candidates.length - 1)) {
        nextParent = id;
      }
    });
    if (nextParent === previousId && records.length > 0) {
      nextParent = asString(records[records.length - 1].id);
    }
    previousId = nextParent;
  });

  const messages = normalizeWebMessages(records, {
    idPrefix: `${externalId}-turn`,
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
      candidates.set(id, mergeCumulativeText(candidates.get(id) ?? "", text));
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
    if (upper === "GET") {
      return /^\/turns\/[^/?#]+\/?$/.test(url.pathname);
    }
    if (upper === "WS") {
      return /\/ws\/?/i.test(url.pathname);
    }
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
      const pathTurnMatch = url.pathname.match(/^\/turns\/([^/?#]+)\/?$/);
      if (pathTurnMatch) {
        const parsed = tryParseJson(bodyText.trim());
        if (parsed === undefined) return [];
        const payload = normalizeNeoTurns(parsed, pathTurnMatch[1]);
        return payload ? [payload] : [];
      }
      if (/\/ws\/?/i.test(url.pathname)) {
        const payload = normalizeStream(bodyText, url, requestBody);
        return payload ? [payload] : [];
      }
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
