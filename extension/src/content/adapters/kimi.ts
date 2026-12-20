import type { IngestConversationPayload } from "@chatistory/shared";
import type { Adapter } from "./types";
import { asString, isRecord } from "./util";
import {
  buildTurnPayload,
  captureDomConversation,
  cleanTitle,
  extractPromptText,
  finalizeWebPayload,
  normalizeWebMessages,
  parseJsonLines,
  requestRecord,
  toEpochMillis,
  tryParseJson,
} from "./web";

/** Strip 5-byte Connect-RPC / gRPC-web envelope frames around JSON payloads. */
function stripConnectFrames(bodyText: string): string {
  if (!bodyText) return "";
  const firstCode = bodyText.charCodeAt(0);
  if (firstCode !== 0 && firstCode !== 1 && firstCode !== 2 && firstCode >= 0x20) {
    return bodyText;
  }
  const chunks: string[] = [];
  let offset = 0;
  while (offset + 5 <= bodyText.length) {
    const flags = bodyText.charCodeAt(offset);
    if (flags > 0x02) break;
    const start = bodyText.indexOf("{", offset + 5);
    if (start < 0) break;
    let depth = 0;
    let inString = false;
    let escaped = false;
    let end = -1;
    for (let i = start; i < bodyText.length; i++) {
      const ch = bodyText[i];
      if (inString) {
        if (escaped) escaped = false;
        else if (ch === "\\") escaped = true;
        else if (ch === '"') inString = false;
        continue;
      }
      if (ch === '"') inString = true;
      else if (ch === "{") depth += 1;
      else if (ch === "}") {
        depth -= 1;
        if (depth === 0) {
          end = i + 1;
          break;
        }
      }
    }
    if (end < 0) break;
    chunks.push(bodyText.slice(start, end));
    offset = end;
  }
  return chunks.length > 0 ? chunks.join("\n") : bodyText.replace(/^[\x00-\x1f]+/, "");
}

function unwrapChat(raw: unknown): Record<string, unknown> {
  if (!isRecord(raw)) return {};
  const data = isRecord(raw.data) ? raw.data : raw;
  return isRecord(data.chat) ? data.chat : isRecord(raw.chat) ? raw.chat : data;
}

function messageList(raw: unknown): unknown[] {
  if (!isRecord(raw)) return [];
  const data = isRecord(raw.data) ? raw.data : raw;
  for (const candidate of [data.messages, data.items, raw.messages, raw.items]) {
    if (Array.isArray(candidate)) return candidate;
  }
  return [];
}

/**
 * Kimi's `ListMessages` may return newest-first; only reverse when timestamps
 * are descending so already-chronological `GET /messages` arrays stay in order.
 */
export function normalizeMessages(
  raw: unknown,
  fallbackId?: string,
): IngestConversationPayload | null {
  const chat = unwrapChat(raw);
  const rawMessages = messageList(raw);
  if (rawMessages.length === 0) return null;

  const ordered = [...rawMessages];
  if (ordered.length >= 2 && isRecord(ordered[0]) && isRecord(ordered[ordered.length - 1])) {
    const firstTs = toEpochMillis(
      ordered[0].createTime ?? ordered[0].created_at ?? ordered[0].create_time,
      0,
    );
    const last = ordered[ordered.length - 1] as Record<string, unknown>;
    const lastTs = toEpochMillis(
      last.createTime ?? last.created_at ?? last.create_time,
      0,
    );
    if (firstTs > 0 && lastTs > 0 && firstTs > lastTs) {
      ordered.reverse();
    }
  }
  const externalId =
    asString(chat.id) ||
    asString(chat.chat_id) ||
    asString(chat.chatId) ||
    asString(fallbackId);
  if (!externalId) return null;

  const messages = normalizeWebMessages(ordered, {
    idPrefix: `${externalId}-msg`,
  });
  if (messages.length === 0) return null;

  const model =
    asString(chat.model) ||
    asString(chat.defaultModel) ||
    asString(chat.scenario) ||
    null;
  const createdAt = toEpochMillis(
    chat.createTime ?? chat.created_at ?? chat.create_time,
    messages[0]?.created_at ?? 0,
  );
  const updatedAt = toEpochMillis(
    chat.updateTime ?? chat.updated_at ?? chat.update_time,
    0,
  );

  return finalizeWebPayload({
    platform: "kimi",
    externalId,
    title: cleanTitle(chat.name ?? chat.title),
    modelSlug: model,
    createdAt,
    updatedAt,
    messages,
    metadata: { source: "kimi" },
  });
}

/** Best-effort chat id from a gRPC-web body such as `{ chat_id: "…" }`. */
function chatIdFromRequest(requestBody?: string | null): string {
  if (!requestBody) return "";
  const parsed = tryParseJson(requestBody.trim());
  if (!isRecord(parsed)) return "";
  return asString(parsed.chat_id) || asString(parsed.chatId) || asString(parsed.id);
}

function captureFromDom(
  doc: Document,
  location: Location,
): IngestConversationPayload | null {
  return captureDomConversation(doc, location, {
    platform: "kimi",
    idPattern: /\/(?:chat|kimi)\/([0-9a-zA-Z-]{8,})/,
    titleSuffixes: [/\s*[-|·]\s*(Kimi|Moonshot AI|月之暗面)\s*$/i],
    seed: "kimi",
  });
}

function normalizeChatStream(
  bodyText: string,
  requestBody?: string | null,
): IngestConversationPayload | null {
  const cleaned = stripConnectFrames(bodyText);
  let text = "";
  let chatId = "";
  for (const frame of parseJsonLines(cleaned)) {
    if (!isRecord(frame)) continue;
    chatId = asString(frame.chat_id) || asString(frame.chatId) || chatId;
    const block = isRecord(frame.block) ? frame.block : null;
    const blockText = block && isRecord(block.text) ? asString(block.text.content) : "";
    if (blockText) {
      if (frame.op === "set") text = blockText;
      else text += blockText;
    } else if (typeof frame.text === "string") {
      if (frame.event === "cmpl" || frame.op === "append") text += frame.text;
      else text = frame.text;
    }
  }
  if (!text.trim()) return null;
  const req = requestRecord(requestBody);
  const externalId = chatId || chatIdFromRequest(requestBody);
  if (!externalId) return null;
  return buildTurnPayload({
    platform: "kimi",
    externalId,
    prompt: extractPromptText(requestBody),
    answer: text,
    modelSlug: asString(req.model) || null,
    metadata: { source: "kimi" },
  });
}

export const kimiAdapter: Adapter = {
  platform: "kimi",
  matchesNetwork(url, method) {
    const upper = method.toUpperCase();
    if (/^\/api\/chat\/[^/?#]+\/messages\/?$/.test(url.pathname)) {
      return upper === "GET" || upper === "POST";
    }
    if (upper !== "POST") return false;
    return /^\/apiv2\/kimi\.gateway\.chat\.v1\.ChatService\/(?:ListMessages|GetChat|Chat)\/?$/.test(
      url.pathname,
    );
  },
  parseNetwork(url, bodyText, _contentType, requestBody) {
    try {
      if (/ChatService\/Chat\/?$/.test(url.pathname)) {
        const streamed = normalizeChatStream(bodyText, requestBody);
        return streamed ? [streamed] : [];
      }
      const cleaned = stripConnectFrames(bodyText).trim();
      const parsed = tryParseJson(cleaned);
      if (parsed === undefined) return [];
      const pathMatch = url.pathname.match(/\/api\/chat\/([^/?#]+)\/messages/);
      const fallbackId = pathMatch?.[1] ?? (chatIdFromRequest(requestBody) || undefined);
      const payload = normalizeMessages(parsed, fallbackId);
      // `GetChat` replies only carry metadata; `ListMessages` brings the tree.
      return payload ? [payload] : [];
    } catch {
      return [];
    }
  },
  captureFromDom,
};
