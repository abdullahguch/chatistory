import type {
  IngestConversationPayload,
  IngestMessage,
} from "@chatistory/shared";
import type { Adapter } from "./types";
import { asString, hashString, isRecord } from "./util";
import {
  captureDomConversation,
  cleanTitle,
  finalizeWebPayload,
  normalizeWebMessages,
  toEpochMillis,
  tryParseJson,
} from "./web";

interface PoeConnection {
  edges: unknown[];
  chat: Record<string, unknown>;
}

function looksLikeMessageNode(edge: unknown): boolean {
  if (!isRecord(edge)) return false;
  const node = isRecord(edge.node) ? edge.node : edge;
  return Boolean(
    asString(node.messageId) ||
      asString(node.author) ||
      asString(node.text) ||
      asString(node.messageText),
  );
}

function findConnection(value: unknown, depth = 0): PoeConnection | null {
  if (depth > 8 || !isRecord(value)) return null;

  for (const key of ["messagesConnection", "messageConnection"]) {
    const connection = value[key];
    if (
      isRecord(connection) &&
      Array.isArray(connection.edges) &&
      connection.edges.some(looksLikeMessageNode)
    ) {
      return { edges: connection.edges, chat: value };
    }
  }
  if (Array.isArray(value.edges) && value.edges.some(looksLikeMessageNode)) {
    return { edges: value.edges, chat: value };
  }

  for (const key of ["chatOfMessage", "chatOfBot", "chat", "data", "message"]) {
    const nested = value[key];
    if (!isRecord(nested)) continue;
    const found = findConnection(nested, depth + 1);
    if (found) return found;
  }
  return null;
}

function chatMeta(chat: Record<string, unknown>): Record<string, unknown> {
  if (isRecord(chat.chat)) return chat.chat;
  if (isRecord(chat.chatOfBot)) return chat.chatOfBot;
  return chat;
}

function poeModel(chat: Record<string, unknown>): string | null {
  const bot = isRecord(chat.defaultBotObject)
    ? chat.defaultBotObject
    : isRecord(chat.bot)
      ? chat.bot
      : null;
  return (
    asString(bot?.displayName) ||
    asString(bot?.nickname) ||
    asString(chat.model) ||
    asString(chat.botName) ||
    null
  );
}

/**
 * Poe serves conversation history through GraphQL connections. Node authors
 * are either `human` or the bot's display name; `creationTime` is microseconds.
 */
export function normalizePoeMessages(
  edges: unknown[],
  chat: Record<string, unknown>,
  fallbackId?: string,
): IngestConversationPayload | null {
  const nodes: unknown[] = [];
  for (const edge of edges) {
    if (!isRecord(edge)) continue;
    nodes.push(isRecord(edge.node) ? edge.node : edge);
  }

  const meta = chatMeta(chat);
  const externalId =
    asString(meta.chatId) ||
    asString(meta.chatCode) ||
    asString(meta.id) ||
    asString(fallbackId);
  if (!externalId) return null;

  const messages: IngestMessage[] = normalizeWebMessages(nodes, {
    idPrefix: `poe-${externalId}`,
  });
  if (messages.length === 0) return null;

  return finalizeWebPayload({
    platform: "poe",
    externalId,
    title: cleanTitle(meta.title),
    modelSlug: poeModel(meta),
    createdAt: toEpochMillis(
      meta.creationTime ?? meta.createdAt,
      messages[0]?.created_at ?? 0,
    ),
    updatedAt: toEpochMillis(meta.lastMessageTime ?? meta.updatedAt, 0),
    messages,
    metadata: { source: "poe" },
  });
}

export function normalizeGraphql(
  raw: unknown,
  requestBody?: string | null,
): IngestConversationPayload | null {
  if (!isRecord(raw)) return null;
  const data = isRecord(raw.data) ? raw.data : raw;
  const connection = findConnection(data);
  if (!connection) return null;

  const request = requestBody ? tryParseJson(requestBody.trim()) : undefined;
  const variables =
    isRecord(request) && isRecord(request.variables) ? request.variables : {};
  const fallbackId =
    asString(variables.chatId) ||
    asString(variables.chatCode) ||
    asString(variables.id) ||
    `web-poe-${hashString(JSON.stringify(variables).slice(0, 512))}`;

  return normalizePoeMessages(connection.edges, connection.chat, fallbackId);
}

function captureFromDom(
  doc: Document,
  location: Location,
): IngestConversationPayload | null {
  return captureDomConversation(doc, location, {
    platform: "poe",
    idPattern: /\/(?:chat|chats)\/([0-9a-zA-Z_-]{4,})/,
    titleSuffixes: [/\s*[-|·]\s*(Poe|Quora)\s*$/i],
    seed: "poe",
  });
}

export const poeAdapter: Adapter = {
  platform: "poe",
  matchesNetwork(url, method) {
    if (method.toUpperCase() !== "POST") return false;
    return /^\/api\/gql(?:_POST|_GET)?\/?$/.test(url.pathname);
  },
  parseNetwork(_url, bodyText, _contentType, requestBody) {
    try {
      const parsed = tryParseJson(bodyText.trim());
      if (parsed === undefined) return [];
      const payload = normalizeGraphql(parsed, requestBody);
      return payload ? [payload] : [];
    } catch {
      return [];
    }
  },
  captureFromDom,
};
