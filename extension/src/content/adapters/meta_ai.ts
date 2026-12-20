import type {
  IngestAssetRef,
  IngestConversationPayload,
  IngestMessage,
} from "@chatistory/shared";
import type { Adapter } from "./types";
import {
  asArray,
  asString,
  hashString,
  isRecord,
  makeAssetRef,
  makeMessage,
} from "./util";
import {
  buildTurnPayload,
  captureDomConversation,
  cleanTitle,
  extractPromptText,
  finalizeWebPayload,
  mergeCumulativeText,
  parseJsonLines,
  requestRecord,
  toEpochMillis,
  tryParseJson,
} from "./web";

function stripXssiPrefix(bodyText: string): string {
  return bodyText.replace(/^\s*for\s*\(\s*;\s*;\s*\)\s*;\s*/, "");
}

function parseMetaRequest(requestBody?: string | null): Record<string, unknown> {
  if (!requestBody) return {};
  const trimmed = requestBody.trim();
  if (trimmed.startsWith("{") || trimmed.startsWith("[")) {
    return requestRecord(trimmed);
  }
  try {
    const params = new URLSearchParams(trimmed);
    const variables = params.get("variables");
    if (variables) {
      const parsed = tryParseJson(variables);
      if (isRecord(parsed)) return { variables: parsed };
    }
    const q = params.get("q") || params.get("message") || params.get("prompt");
    if (q) return { prompt: q };
  } catch {
    // Fallback below.
  }
  return requestRecord(trimmed);
}

function metaNodeAssets(node: Record<string, unknown>, messageId: string): IngestAssetRef[] {
  const assets: IngestAssetRef[] = [];
  const seen = new Set<string>();
  const addImage = (url: string, idx: number) => {
    const trimmed = url.trim();
    if (!trimmed || seen.has(trimmed) || !/^https?:\/\//i.test(trimmed)) return;
    seen.add(trimmed);
    const asset = makeAssetRef({
      externalId: `${messageId}-img-${idx}`,
      url: trimmed,
      mimeType: "image/jpeg",
      filename: `meta-image-${idx + 1}.jpg`,
      assetType: "image",
    });
    if (asset) assets.push(asset);
  };
  const visit = (value: unknown, depth = 0, insideMedia = false) => {
    if (depth > 5 || !value) return;
    if (Array.isArray(value)) {
      value.forEach((item) => visit(item, depth + 1, insideMedia));
      return;
    }
    if (!isRecord(value)) return;
    const typename = asString(value.__typename).toLowerCase();
    const isMedia = insideMedia || typename.includes("imagine");
    if (isMedia) {
      for (const key of ["uri", "url", "image_url", "src"]) {
        const val = asString(value[key]);
        if (val) addImage(val, assets.length);
      }
      if (isRecord(value.image) && typeof value.image.uri === "string") {
        addImage(value.image.uri, assets.length);
      }
    }
    for (const key of [
      "imagine_card",
      "imagine_media",
      "media_set",
      "medias",
      "attachments",
      "sections",
      "view_model",
      "primitive",
      "contentRenderer",
    ]) {
      const enterMedia =
        isMedia ||
        key === "imagine_card" ||
        key === "imagine_media" ||
        key === "media_set";
      if (key in value) visit(value[key], depth + 1, enterMedia);
    }
  };
  visit(node);
  return assets;
}

/** Meta AI renders user text directly and assistant text in a renderer tree. */
function metaNodeText(node: Record<string, unknown>): string {
  for (const key of ["userContent", "originalUserPrompt"]) {
    const value = asString(node[key]);
    if (value.trim()) return value.trim();
  }

  const renderer = isRecord(node.contentRenderer) ? node.contentRenderer : null;
  const message = renderer && isRecord(renderer.message) ? renderer.message : null;
  if (message) {
    const content = asString(message.content);
    if (content.trim()) return content.trim();
  }

  const unified = renderer && isRecord(renderer.unified_response)
    ? renderer.unified_response
    : null;
  const sections = unified ? asArray(unified.sections) : [];
  const parts: string[] = [];
  for (const section of sections) {
    if (!isRecord(section)) continue;
    const viewModel = isRecord(section.view_model) ? section.view_model : null;
    const primitive = viewModel && isRecord(viewModel.primitive) ? viewModel.primitive : null;
    const text = primitive ? asString(primitive.text) : "";
    if (text.trim()) parts.push(text.trim());
  }
  if (parts.length > 0) return parts.join("\n\n");

  return asString(node.content).trim();
}

function metaRole(node: Record<string, unknown>): "user" | "assistant" {
  const typename = asString(node.__typename).toLowerCase();
  if (typename.includes("user")) return "user";
  if (typename.includes("assistant") || typename.includes("bot")) return "assistant";
  const role = asString(node.role).toLowerCase();
  return role === "user" || role === "human" ? "user" : "assistant";
}

function nodeTimestamp(node: Record<string, unknown>): number {
  return toEpochMillis(node.createdAt ?? node.userCreatedAt ?? node.created_at, 0);
}

function conversationIdFromRequest(requestBody?: string | null): string {
  const request = parseMetaRequest(requestBody);
  const variables = isRecord(request.variables) ? request.variables : request;
  return (
    asString(variables.conversationId) ||
    asString(variables.conversation_id) ||
    asString(variables.chatId) ||
    asString(variables.chat_id)
  );
}

/**
 * Persisted conversation history: `data.conversation.messages.edges[].node`
 * (or `data.xab_abra_conversation` / `data.node`) with `branchPath` order.
 */
export function normalizeConversation(
  raw: unknown,
  requestBody?: string | null,
): IngestConversationPayload | null {
  if (!isRecord(raw)) return null;
  const data = isRecord(raw.data) ? raw.data : raw;
  const conversation = isRecord(data.conversation)
    ? data.conversation
    : isRecord(data.xab_abra_conversation)
      ? data.xab_abra_conversation
      : isRecord(data.node) && isRecord(data.node.messages)
        ? data.node
        : null;
  if (!conversation) return null;

  const connection = isRecord(conversation.messages) ? conversation.messages : null;
  const edges = connection ? asArray(connection.edges) : [];
  if (edges.length === 0) return null;

  const nodes: Array<{ node: Record<string, unknown>; branch: number }> = [];
  for (const edge of edges) {
    if (!isRecord(edge) || !isRecord(edge.node)) continue;
    const branch = Number.parseInt(asString(edge.node.branchPath) || "0", 10);
    nodes.push({ node: edge.node, branch: Number.isFinite(branch) ? branch : 0 });
  }
  nodes.sort((left, right) => left.branch - right.branch);
  if (nodes.length === 0) return null;

  const externalId =
    asString(conversation.id) ||
    asString(conversation.conversationId) ||
    conversationIdFromRequest(requestBody);
  if (!externalId) return null;

  const messages: IngestMessage[] = [];
  let previous: string | null = null;
  nodes.forEach(({ node }, index) => {
    const text = metaNodeText(node);
    const id =
      asString(node.messageId) ||
      asString(node.id) ||
      `meta-${index}-${hashString(text.slice(0, 96))}`;
    const assets = metaNodeAssets(node, id);
    if (!text && assets.length === 0) return;
    if (messages.some((message) => message.external_message_id === id)) return;
    messages.push(
      makeMessage({
        id,
        parent: previous,
        role: metaRole(node),
        content: text,
        createdAt: nodeTimestamp(node),
        assets,
      }),
    );
    previous = id;
  });
  if (messages.length === 0) return null;

  return finalizeWebPayload({
    platform: "meta_ai",
    externalId,
    title: cleanTitle(conversation.displayTitle ?? conversation.title),
    createdAt: toEpochMillis(conversation.createdAt, messages[0]?.created_at ?? 0),
    updatedAt: toEpochMillis(conversation.updatedAt, 0),
    messages,
    metadata: { source: "meta_ai" },
  });
}

interface MetaStreamState {
  text: string;
  prompt: string;
  conversationId: string;
}

function absorbStreamValue(value: unknown, state: MetaStreamState): void {
  if (!isRecord(value)) return;
  const data = isRecord(value.data) ? value.data : value;
  const node = isRecord(data.node) ? data.node : data;

  const userMessage = isRecord(node.user_message) ? node.user_message : null;
  if (userMessage) {
    const prompt =
      asString(userMessage.content) || asString(userMessage.userContent);
    if (prompt.trim()) state.prompt = prompt.trim();
    const id = asString(userMessage.id);
    if (id && !state.conversationId) {
      state.conversationId = id.split("_")[0] ?? "";
    }
  }

  const botMessage = isRecord(node.bot_response_message)
    ? node.bot_response_message
    : null;
  if (!botMessage) return;

  const id = asString(botMessage.id);
  if (id && !state.conversationId) {
    const prefix = id.split("_")[0];
    if (prefix) state.conversationId = prefix;
  }

  const composed = isRecord(botMessage.composed_text) ? botMessage.composed_text : null;
  const chunks = composed ? asArray(composed.content) : [];
  for (const chunk of chunks) {
    if (typeof chunk === "string") {
      state.text = mergeCumulativeText(state.text, chunk);
    } else if (isRecord(chunk)) {
      const text = asString(chunk.text) || asString(chunk.content);
      if (text) state.text = mergeCumulativeText(state.text, text);
    }
  }
  const direct = asString(botMessage.text);
  if (direct) state.text = mergeCumulativeText(state.text, direct);
}

/** `sendMessageStream` responses are newline-delimited GraphQL envelopes. */
export function normalizeStream(
  bodyText: string,
  requestBody?: string | null,
): IngestConversationPayload | null {
  const cleaned = stripXssiPrefix(bodyText);
  const state: MetaStreamState = { text: "", prompt: "", conversationId: "" };
  for (const value of parseJsonLines(cleaned)) absorbStreamValue(value, state);
  if (!state.text.trim()) return null;

  const parsedReq = parseMetaRequest(requestBody);
  const reqVars = isRecord(parsedReq.variables) ? parsedReq.variables : parsedReq;
  const prompt =
    state.prompt ||
    asString(reqVars.message) ||
    asString(reqVars.prompt) ||
    extractPromptText(requestBody);
  const conversationId =
    state.conversationId ||
    conversationIdFromRequest(requestBody) ||
    `web-meta-${hashString(`${prompt}:${state.text.slice(0, 128)}`)}`;

  return buildTurnPayload({
    platform: "meta_ai",
    externalId: conversationId,
    prompt,
    answer: state.text,
    metadata: { source: "meta_ai" },
  });
}

function captureFromDom(
  doc: Document,
  location: Location,
): IngestConversationPayload | null {
  return captureDomConversation(doc, location, {
    platform: "meta_ai",
    idPattern: /\/(?:c|chat|prompt)\/([0-9a-f-]{8,})/i,
    titleSuffixes: [/\s*[-|·]\s*(Meta AI|Meta)\s*$/i],
    seed: "meta_ai",
  });
}

export const metaAiAdapter: Adapter = {
  platform: "meta_ai",
  matchesNetwork(url, method) {
    if (method.toUpperCase() !== "POST") return false;
    return /^\/api\/graphql\/?$/.test(url.pathname);
  },
  parseNetwork(_url, bodyText, _contentType, requestBody) {
    try {
      const cleaned = stripXssiPrefix(bodyText).trim();
      const parsed = tryParseJson(cleaned);
      if (parsed !== undefined) {
        const history = normalizeConversation(parsed, requestBody);
        if (history) return [history];
      }
      const streamed = normalizeStream(cleaned, requestBody);
      return streamed ? [streamed] : [];
    } catch {
      return [];
    }
  },
  captureFromDom,
};
