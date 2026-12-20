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
  parseJsonLines,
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

  for (const key of ["chatOfMessage", "chatOfBot", "chatOfCode", "chat", "data", "message", "node"]) {
    const nested = value[key];
    if (!isRecord(nested)) continue;
    const found = findConnection(nested, depth + 1);
    if (found) return found;
  }
  return null;
}

function chatMeta(chat: Record<string, unknown>): Record<string, unknown> {
  if (isRecord(chat.chat)) return chat.chat;
  if (isRecord(chat.chatOfCode)) return chat.chatOfCode;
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
  try {
    const nextDataEl = doc.getElementById("__NEXT_DATA__");
    if (nextDataEl?.textContent) {
      const parsed = tryParseJson(nextDataEl.textContent.trim());
      if (isRecord(parsed) && isRecord(parsed.props) && isRecord(parsed.props.pageProps)) {
        const fromNext = normalizeGraphql(parsed.props.pageProps);
        if (fromNext) return fromNext;
      }
    }
  } catch {
    // Fall through to DOM capture.
  }
  return captureDomConversation(doc, location, {
    platform: "poe",
    idPattern: /\/(?:chat|chats)\/([0-9a-zA-Z_-]{4,})/,
    titleSuffixes: [/\s*[-|·]\s*(Poe|Quora)\s*$/i],
    seed: "poe",
  });
}

function parseWsPayloads(bodyText: string): IngestConversationPayload[] {
  const payloads: IngestConversationPayload[] = [];
  const seen = new Set<string>();
  for (const frame of parseJsonLines(bodyText)) {
    if (!isRecord(frame)) continue;
    const nestedMessages = Array.isArray(frame.messages) ? frame.messages : [frame];
    for (const rawMsg of nestedMessages) {
      const msgObj =
        typeof rawMsg === "string" ? tryParseJson(rawMsg.trim()) : rawMsg;
      if (!isRecord(msgObj)) continue;
      const candidate = normalizeGraphql(msgObj);
      if (candidate && !seen.has(candidate.external_id)) {
        seen.add(candidate.external_id);
        payloads.push(candidate);
        continue;
      }
      const data = isRecord(msgObj.payload) && isRecord(msgObj.payload.data)
        ? msgObj.payload.data
        : isRecord(msgObj.data)
          ? msgObj.data
          : null;
      const added = data && isRecord(data.messageAdded) ? data.messageAdded : null;
      if (added) {
        const chatId =
          asString(added.chatId) ||
          asString(added.chatCode) ||
          asString(isRecord(added.chatOfMessage) ? added.chatOfMessage.chatId : "");
        if (chatId && !seen.has(chatId)) {
          const single = normalizePoeMessages([added], { chatId }, chatId);
          if (single) {
            seen.add(chatId);
            payloads.push(single);
          }
        }
      }
    }
  }
  return payloads;
}

export const poeAdapter: Adapter = {
  platform: "poe",
  matchesNetwork(url, method) {
    const upper = method.toUpperCase();
    if (upper === "WS") return /tch\.poe\.com|\/up\//i.test(`${url.hostname}${url.pathname}`);
    if (upper === "GET") return /^\/api\/gql_GET\/?$/.test(url.pathname);
    if (upper === "POST") return /^\/api\/gql(?:_POST|_GET)?\/?$/.test(url.pathname);
    return false;
  },
  parseNetwork(url, bodyText, _contentType, requestBody) {
    try {
      if (/tch\.poe\.com|\/up\//i.test(`${url.hostname}${url.pathname}`)) {
        return parseWsPayloads(bodyText);
      }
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
