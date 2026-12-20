import type {
  IngestConversationPayload,
  IngestMessage,
} from "@chatistory/shared";
import type { Adapter } from "./types";
import {
  asArray,
  asString,
  dedupeAssets,
  isRecord,
  makeMessage,
  normalizeRole,
} from "./util";
import {
  buildTurnPayload,
  captureDomConversation,
  cleanTitle,
  extractPromptText,
  finalizeWebPayload,
  renderContent,
  requestRecord,
  toEpochMillis,
  tryParseJson,
} from "./web";

function messageList(value: unknown): unknown[] {
  if (Array.isArray(value)) return value;
  if (isRecord(value)) return Object.values(value);
  return [];
}

function selectedVersionIndex(entry: Record<string, unknown>, versions: unknown[]): number {
  for (const key of [
    "selectedVersion",
    "currentVersion",
    "currentVersionIndex",
    "versionIndex",
    "selectedVersionIndex",
    "selected",
  ]) {
    const value = entry[key];
    if (
      typeof value === "number" &&
      Number.isInteger(value) &&
      value >= 0 &&
      value < versions.length
    ) {
      return value;
    }
    if (typeof value === "string" && /^\d+$/.test(value)) {
      const index = Number(value);
      if (index >= 0 && index < versions.length) return index;
    }
  }
  const marked = versions.findIndex(
    (version) =>
      isRecord(version) &&
      (version.selected === true || version.isSelected === true || version.current === true),
  );
  if (marked >= 0) return marked;
  return versions.length - 1;
}

/**
 * Le Chat stores every regeneration as an entry in `versions`. The selected
 * version continues the main chain; the others become sibling branches under
 * the same parent so edits and regenerations survive as a tree.
 */
export function normalizeConversation(
  raw: unknown,
  fallbackId?: string,
): IngestConversationPayload | null {
  if (!isRecord(raw)) return null;

  const data = isRecord(raw.data) ? raw.data : raw;
  const conversation = isRecord(data.conversation)
    ? data.conversation
    : isRecord(data.chat)
      ? data.chat
      : data;

  const rawMessages = messageList(
    conversation.messages ??
      (isRecord(conversation.chat) ? conversation.chat.messages : undefined) ??
      data.messages,
  );
  if (rawMessages.length === 0) return null;

  const externalId =
    asString(conversation.id) ||
    asString(conversation.conversationId) ||
    asString(conversation.uuid) ||
    asString(data.conversationId) ||
    asString(fallbackId);
  if (!externalId) return null;

  const conversationModel =
    asString(conversation.model) ||
    asString(conversation.modelId) ||
    asString(conversation.defaultModel) ||
    asString(asArray(conversation.models)[0]);
  const createdAt = toEpochMillis(
    conversation.createdAt ??
      conversation.created_at ??
      conversation.created ??
      conversation.inserted_at,
    0,
  );
  const updatedAt = toEpochMillis(
    conversation.updatedAt ?? conversation.updated_at ?? conversation.updated,
    0,
  );

  const messages: IngestMessage[] = [];
  const seen = new Set<string>();
  let previous: string | null = null;

  rawMessages.forEach((rawEntry, index) => {
    if (!isRecord(rawEntry)) return;
    const turnId =
      asString(rawEntry.id) ||
      asString(rawEntry.messageId) ||
      asString(rawEntry.message_id) ||
      `m-${index}`;
    const role = rawEntry.role
      ? normalizeRole(rawEntry.role)
      : index % 2 === 0
        ? "user"
        : "assistant";
    const versions = asArray(rawEntry.versions);
    const entryCreatedAt = toEpochMillis(
      rawEntry.createdAt ?? rawEntry.created_at ?? rawEntry.inserted_at,
      0,
    );
    const entryModel =
      asString(rawEntry.model) ||
      asString(rawEntry.modelId) ||
      conversationModel;

    if (versions.length > 0) {
      const selected = selectedVersionIndex(rawEntry, versions);
      let selectedId = previous;
      versions.forEach((rawVersion, versionIndex) => {
        const version = isRecord(rawVersion) ? rawVersion : { content: rawVersion };
        const versionId =
          asString(version.id) ||
          asString(version.messageId) ||
          `${turnId}.v${versionIndex}`;
        if (seen.has(versionId)) return;
        const rendered = renderContent(
          version.content ?? version.text ?? version.blocks ?? version.chunks,
          versionId,
        );
        const assets = dedupeAssets(rendered.assets);
        if (!rendered.text && !rendered.thinking && assets.length === 0) return;
        seen.add(versionId);
        messages.push(
          makeMessage({
            id: versionId,
            parent: previous,
            role: isRecord(rawVersion) && rawVersion.role
              ? normalizeRole(rawVersion.role)
              : role,
            content: rendered.text,
            thinking: rendered.thinking,
            model:
              asString(version.model) ||
              asString(version.modelId) ||
              entryModel ||
              null,
            createdAt:
              toEpochMillis(
                version.createdAt ?? version.created_at ?? version.inserted_at,
                0,
              ) || entryCreatedAt,
            assets,
          }),
        );
        if (versionIndex === selected) selectedId = versionId;
      });
      previous = selectedId;
      return;
    }

    const rendered = renderContent(
      [rawEntry.content, rawEntry.text, rawEntry.blocks, rawEntry.parts].filter(
        (source) =>
          typeof source === "string"
            ? source.trim().length > 0
            : Array.isArray(source)
              ? source.length > 0
              : isRecord(source) && Object.keys(source).length > 0,
      ),
      turnId,
    );
    const assets = dedupeAssets(rendered.assets);
    if (!rendered.text && !rendered.thinking && assets.length === 0) return;
    if (seen.has(turnId)) return;
    seen.add(turnId);
    messages.push(
      makeMessage({
        id: turnId,
        parent: previous,
        role,
        content: rendered.text,
        thinking: rendered.thinking,
        model: entryModel || null,
        createdAt: entryCreatedAt,
        assets,
      }),
    );
    previous = turnId;
  });

  if (messages.length === 0) return null;

  return finalizeWebPayload({
    platform: "mistral",
    externalId,
    title: cleanTitle(conversation.title ?? conversation.name),
    modelSlug: conversationModel || null,
    createdAt,
    updatedAt,
    messages,
    metadata: {
      source: "mistral",
      ...(conversation.id ? { conversationId: asString(conversation.id) } : {}),
    },
  });
}

function captureFromDom(
  doc: Document,
  location: Location,
): IngestConversationPayload | null {
  return captureDomConversation(doc, location, {
    platform: "mistral",
    idPattern: /\/chat\/([^/?#]+)/,
    titleSuffixes: [/\s*[-|·]\s*(Le Chat|Mistral AI|Mistral)\s*$/i],
    seed: "mistral",
  });
}

function normalizeVercelAiStream(
  bodyText: string,
  url: URL,
  requestBody?: string | null,
): IngestConversationPayload | null {
  let text = "";
  let thinking = "";
  let chatId = "";
  let model = "";

  for (const rawLine of bodyText.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line) continue;
    const colon = line.indexOf(":");
    if (colon <= 0 || colon > 3) continue;
    const prefix = line.slice(0, colon);
    const payload = line.slice(colon + 1);
    const parsed = tryParseJson(payload);
    if (parsed === undefined) continue;
    if (prefix === "0" && typeof parsed === "string") {
      text += parsed;
    } else if (prefix === "g" && typeof parsed === "string") {
      thinking += parsed;
    } else if (prefix === "2" || prefix === "8") {
      for (const item of asArray(parsed)) {
        if (!isRecord(item)) continue;
        chatId =
          asString(item.chatId) ||
          asString(item.conversationId) ||
          asString(item.conversation_id) ||
          chatId;
        model = asString(item.model) || model;
      }
    }
  }

  if (!text.trim() && !thinking.trim()) return null;
  const req = requestRecord(requestBody);
  const externalId =
    chatId ||
    asString(req.chatId) ||
    asString(req.conversationId) ||
    asString(req.chat_id) ||
    url.searchParams.get("chatId") ||
    url.pathname.match(/\/chat\/([^/?#]+)/)?.[1] ||
    `web-mistral-${Date.now()}`;

  return buildTurnPayload({
    platform: "mistral",
    externalId,
    prompt: extractPromptText(requestBody),
    answer: text,
    thinking: thinking || undefined,
    modelSlug: model || asString(req.model) || null,
    metadata: { source: "mistral" },
  });
}

function unwrapTrpc(parsed: unknown): unknown[] {
  const candidates = Array.isArray(parsed) ? parsed : [parsed];
  const results: unknown[] = [];
  for (const item of candidates) {
    if (!isRecord(item)) continue;
    const result = isRecord(item.result) ? item.result : null;
    const data = result && isRecord(result.data) ? result.data : null;
    if (data && "json" in data) {
      results.push(data.json);
    } else if (data) {
      results.push(data);
    } else {
      results.push(item);
    }
  }
  return results;
}

function extractRscPayloads(bodyText: string, fallbackId?: string): IngestConversationPayload[] {
  const payloads: IngestConversationPayload[] = [];
  const seen = new Set<string>();
  for (const rawLine of bodyText.split(/\r?\n/)) {
    const match = rawLine.match(/^[0-9a-f]+:([\[{].*)$/i);
    if (!match) continue;
    const parsed = tryParseJson(match[1]);
    if (parsed === undefined) continue;
    const queue: unknown[] = [parsed];
    while (queue.length > 0) {
      const current = queue.shift();
      if (!current) continue;
      if (isRecord(current)) {
        const normalized = normalizeConversation(current, fallbackId);
        if (normalized && !seen.has(normalized.external_id)) {
          seen.add(normalized.external_id);
          payloads.push(normalized);
          continue;
        }
        for (const value of Object.values(current)) {
          if (isRecord(value) || Array.isArray(value)) queue.push(value);
        }
      } else if (Array.isArray(current)) {
        for (const item of current) {
          if (isRecord(item) || Array.isArray(item)) queue.push(item);
        }
      }
    }
  }
  return payloads;
}

export const mistralAdapter: Adapter = {
  platform: "mistral",
  matchesNetwork(url, method) {
    const upper = method.toUpperCase();
    if (upper === "GET") {
      if (/^\/api\/conversations\/[^/]+(?:\/(?:messages|chat))?\/?$/.test(url.pathname)) {
        return true;
      }
      if (/^\/api\/trpc\//.test(url.pathname) && /(chat|conversation|message)/i.test(url.pathname)) {
        return true;
      }
      if (/^\/chat\/[^/?#]+\/?$/.test(url.pathname) && url.searchParams.has("_rsc")) {
        return true;
      }
      return false;
    }
    if (upper === "POST") {
      if (/^\/api\/(?:v1\/)?chat\/?$/.test(url.pathname)) return true;
      if (/^\/api\/trpc\//.test(url.pathname) && /(chat|conversation|message)/i.test(url.pathname)) {
        return true;
      }
      return false;
    }
    return false;
  },
  parseNetwork(url, bodyText, _contentType, requestBody) {
    try {
      if (/^\/api\/(?:v1\/)?chat\/?$/.test(url.pathname)) {
        const streamed = normalizeVercelAiStream(bodyText, url, requestBody);
        if (streamed) return [streamed];
      }
      if (url.searchParams.has("_rsc") && /^\/chat\/([^/?#]+)/.test(url.pathname)) {
        const match = url.pathname.match(/\/chat\/([^/?#]+)/);
        return extractRscPayloads(bodyText, match?.[1]);
      }
      const parsed = tryParseJson(bodyText.trim());
      if (parsed === undefined) return [];
      if (/^\/api\/trpc\//.test(url.pathname)) {
        const payloads: IngestConversationPayload[] = [];
        for (const unwrapped of unwrapTrpc(parsed)) {
          const payload = normalizeConversation(unwrapped);
          if (payload) payloads.push(payload);
        }
        return payloads;
      }
      const match = url.pathname.match(/\/api\/conversations\/([^/?#]+)/);
      const payload = normalizeConversation(parsed, match?.[1]);
      return payload ? [payload] : [];
    } catch {
      return [];
    }
  },
  captureFromDom,
};
