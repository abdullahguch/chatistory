import type { IngestConversationPayload } from "@chatistory/shared";
import type { Adapter } from "./types";
import { asString, isRecord } from "./util";
import {
  captureDomConversation,
  cleanTitle,
  finalizeWebPayload,
  normalizeWebMessages,
  toEpochMillis,
  tryParseJson,
} from "./web";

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
 * Kimi's `ListMessages` returns newest-first. Reverse to chronological order
 * and keep `blocks[].text.content`, where the web client stores Markdown.
 */
export function normalizeMessages(
  raw: unknown,
  fallbackId?: string,
): IngestConversationPayload | null {
  const chat = unwrapChat(raw);
  const rawMessages = messageList(raw);
  if (rawMessages.length === 0) return null;

  const ordered = [...rawMessages].reverse();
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

export const kimiAdapter: Adapter = {
  platform: "kimi",
  matchesNetwork(url, method) {
    if (method.toUpperCase() !== "POST") return false;
    return (
      /^\/apiv2\/kimi\.gateway\.chat\.v1\.ChatService\/(?:ListMessages|GetChat)\/?$/.test(
        url.pathname,
      ) || /^\/api\/chat\/[^/?#]+\/messages\/?$/.test(url.pathname)
    );
  },
  parseNetwork(url, bodyText, _contentType, requestBody) {
    try {
      const parsed = tryParseJson(bodyText.trim());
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
