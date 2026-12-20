import type {
  AssetType,
  IngestAssetRef,
  IngestConversationPayload,
  IngestMessage,
  MessageRole,
} from "@chatistory/shared";
import type { Adapter } from "./types";
import {
  asArray,
  asString,
  collectDomImages,
  dedupeAssets,
  domConversationId,
  domText,
  filenameFromUrl,
  finalizePayload,
  hashString,
  httpUrl,
  isRecord,
  makeAssetRef,
  makeMessage,
  mimeFromFilename,
  queryTopLevel,
  sanitizeDocumentTitle,
  toMillis,
} from "./util";

/** Fragments that carry visible message text. */
const TEXT_FRAGMENTS = new Set(["REQUEST", "RESPONSE", "TEMPLATE_RESPONSE", "TIP"]);

function tryParseJson(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

/** DeepSeek message/file IDs are numbers; canonical IDs are strings. */
function scalarId(value: unknown): string {
  if (typeof value === "string") return value.trim();
  if (typeof value === "number" && Number.isFinite(value)) return String(value);
  return "";
}

/**
 * DeepSeek wraps every response as `{ code, msg, data: { biz_data: {...} } }`.
 * Unwrap all known envelopes and return the object holding `chat_session`
 * and `chat_messages`.
 */
function unwrapBizData(raw: Record<string, unknown>): Record<string, unknown> {
  let current = raw;
  if (isRecord(current.data)) current = current.data;
  if (isRecord(current.biz_data)) current = current.biz_data;
  if (isRecord(current.bizData)) current = current.bizData;
  return current;
}

function fileAsset(
  file: unknown,
  messageId: string,
  index: number,
): IngestAssetRef | null {
  if (typeof file === "string") {
    const id = file.trim();
    if (!id) return null;
    return makeAssetRef({
      externalId: id,
      mimeType: mimeFromFilename(id) || "application/octet-stream",
      filename: filenameFromUrl(id) ?? `attachment-${index + 1}`,
    });
  }
  if (!isRecord(file)) return null;

  const url =
    httpUrl(file.url) ??
    httpUrl(file.file_url) ??
    httpUrl(file.fileUrl) ??
    httpUrl(file.download_url) ??
    httpUrl(file.signed_url) ??
    httpUrl(file.content_url);
  const name =
    asString(file.file_name) ||
    asString(file.fileName) ||
    asString(file.name) ||
    filenameFromUrl(url ?? "") ||
    undefined;
  const rawMime =
    asString(file.mime_type) ||
    asString(file.mimeType) ||
    asString(file.content_type) ||
    (name ? mimeFromFilename(name) : "");
  const isImage = file.is_image === true || rawMime.startsWith("image/");
  const mime = rawMime.includes("/")
    ? rawMime
    : isImage
      ? "image/png"
      : "application/octet-stream";
  const assetType: AssetType = isImage
    ? "image"
    : mime.startsWith("audio/")
      ? "audio"
      : mime.startsWith("video/")
        ? "video"
        : mime === "application/pdf" ||
            mime.startsWith("text/") ||
            mime === "application/json"
          ? "document"
          : "code_artifact";

  return makeAssetRef({
    externalId:
      scalarId(file.id) ||
      scalarId(file.file_id) ||
      scalarId(file.fileId) ||
      `${messageId}-file-${index}`,
    url,
    mimeType: mime,
    filename: name ?? `${isImage ? "image" : "attachment"}-${index + 1}`,
    assetType,
  });
}

function searchResultsMarkdown(fragment: Record<string, unknown>): string {
  const results = asArray(fragment.results);
  const lines: string[] = [];
  for (const result of results) {
    if (!isRecord(result)) continue;
    const url = httpUrl(result.url) ?? httpUrl(result.link);
    const title = asString(result.title) || asString(result.name) || url;
    if (title && url) lines.push(`- [${title}](${url})`);
  }
  return lines.join("\n");
}

interface RenderedFragments {
  text: string;
  thinking: string | null;
  assets: IngestAssetRef[];
}

function renderFragments(fragments: unknown[], messageId: string): RenderedFragments {
  const textParts: string[] = [];
  const thinkingParts: string[] = [];
  const assets: IngestAssetRef[] = [];

  const collectFiles = (fragment: Record<string, unknown>): void => {
    asArray(fragment.files).forEach((file, fileIndex) => {
      const asset = fileAsset(file, messageId, fileIndex);
      if (asset) assets.push(asset);
    });
  };

  fragments.forEach((fragment) => {
    if (typeof fragment === "string") {
      if (fragment.trim()) textParts.push(fragment);
      return;
    }
    if (!isRecord(fragment)) return;
    const kind = asString(fragment.type).toUpperCase();
    const content = asString(fragment.content) || asString(fragment.text);

    if (TEXT_FRAGMENTS.has(kind)) {
      if (content.trim()) textParts.push(content);
      return;
    }
    if (kind === "THINK" || kind === "REASONING") {
      if (content.trim()) thinkingParts.push(content);
      return;
    }
    if (kind === "SEARCH") {
      const markdown = searchResultsMarkdown(fragment);
      if (markdown) textParts.push(markdown);
      return;
    }

    // FILE and unknown fragment types may still carry attachments.
    collectFiles(fragment);
    if (!TEXT_FRAGMENTS.has(kind) && kind !== "FILE" && content.trim()) {
      textParts.push(content);
    }
  });

  return {
    text: textParts.join("\n\n").trim(),
    thinking: thinkingParts.length > 0 ? thinkingParts.join("\n\n").trim() : null,
    assets: dedupeAssets(assets),
  };
}

function roleFor(rawRole: unknown, fragments: unknown[]): MessageRole {
  const normalized = asString(rawRole).trim().toLowerCase();
  if (normalized === "user" || normalized === "human") return "user";
  if (normalized === "assistant" || normalized === "bot" || normalized === "model") {
    return "assistant";
  }
  if (normalized === "system") return "system";
  if (normalized === "tool") return "tool";

  // DeepSeek payloads sometimes omit `role`; infer it from fragment types.
  const hasRequest = fragments.some(
    (fragment) => isRecord(fragment) && asString(fragment.type).toUpperCase() === "REQUEST",
  );
  return hasRequest ? "user" : "assistant";
}

/**
 * Normalize a DeepSeek `history_messages` response (or its `biz_data` body)
 * into the canonical payload. Branching is preserved through `parent_id`.
 */
export function normalizeConversation(
  raw: unknown,
  fallbackId?: string,
): IngestConversationPayload | null {
  if (!isRecord(raw)) return null;
  const body = unwrapBizData(raw);

  const session = isRecord(body.chat_session)
    ? body.chat_session
    : isRecord(body.chatSession)
      ? body.chatSession
      : {};
  const rawMessages = asArray(body.chat_messages ?? body.chatMessages ?? body.messages);
  if (rawMessages.length === 0) return null;

  const sessionId =
    asString(session.id) ||
    asString(session.session_id) ||
    asString(fallbackId) ||
    `web-deepseek-${hashString(JSON.stringify(raw).slice(0, 2048))}`;
  if (!sessionId) return null;

  const built: { message: IngestMessage; parentId: string | null }[] = [];
  const seenIds = new Set<string>();

  rawMessages.forEach((entry, index) => {
    if (!isRecord(entry)) return;
    const messageId =
      scalarId(entry.id) ||
      scalarId(entry.message_id) ||
      scalarId(entry.messageId) ||
      `${sessionId}-msg-${index}`;
    if (!messageId || seenIds.has(messageId)) return;

    const fragments = asArray(entry.fragments);
    const rendered = renderFragments(fragments, messageId);
    // Fallback for DeepSeek payloads using top-level `content`, `reasoning_content`, and `files`.
    let text = rendered.text;
    let thinking = rendered.thinking;
    const assets = [...rendered.assets];
    if (!text) {
      text = (asString(entry.content) || asString(entry.text)).trim();
    }
    if (!thinking) {
      const rawThinking = asString(entry.reasoning_content) || asString(entry.reasoningContent);
      if (rawThinking.trim()) thinking = rawThinking.trim();
    }
    if (assets.length === 0) {
      asArray(entry.files).forEach((file, fileIndex) => {
        const asset = fileAsset(file, messageId, fileIndex);
        if (asset) assets.push(asset);
      });
    }
    if (!text && !thinking && assets.length === 0) return;

    const role = roleFor(entry.role, fragments);
    seenIds.add(messageId);
    built.push({
      message: makeMessage({
        id: messageId,
        parent: null,
        role,
        content: text,
        thinking,
        createdAt: toMillis(
          entry.inserted_at ?? entry.insertedAt ?? entry.created_at ?? entry.createdAt,
          0,
        ),
        assets: dedupeAssets(assets),
      }),
      parentId: scalarId(entry.parent_id) || scalarId(entry.parentId) || null,
    });
  });

  if (built.length === 0) return null;

  // Apply native parent links. When the payload carries a tree, preserve
  // explicit root turns (`parent_id: null`) instead of chaining them onto `previousId`.
  const knownIds = new Set(built.map(({ message }) => message.external_message_id));
  const hasExplicitParents = built.some(
    ({ message, parentId }) =>
      Boolean(parentId && parentId !== message.external_message_id && knownIds.has(parentId)),
  );
  let previousId: string | null = null;
  const messages: IngestMessage[] = built.map(({ message, parentId }) => {
    if (parentId && parentId !== message.external_message_id && knownIds.has(parentId)) {
      message.external_parent_id = parentId;
    } else if (hasExplicitParents) {
      message.external_parent_id = null;
    } else {
      message.external_parent_id = previousId;
    }
    previousId = message.external_message_id;
    return message;
  });

  return finalizePayload({
    platform: "deepseek",
    externalId: sessionId,
    title: asString(session.title) || asString(session.name),
    modelSlug:
      asString(session.model_type) ||
      asString(session.model) ||
      null,
    createdAt: toMillis(session.inserted_at ?? session.insertedAt ?? session.created_at, 0),
    updatedAt: toMillis(session.updated_at ?? session.updatedAt, 0),
    messages,
    metadata: {
      capturedVia: "browser_extension",
      source: "network",
    },
  });
}

/**
 * DeepSeek renders assistant Markdown inside `.ds-markdown` blocks. The prompt
 * for each answer is the nearest preceding sibling element that is not itself a
 * Markdown block, which stays stable across the hashed class names DeepSeek
 * ships in its bundles.
 */
function promptBefore(
  markdown: Element,
  doc: Document,
): { text: string; assets: IngestAssetRef[] } {
  let node: Element | null = markdown;
  for (let depth = 0; depth < 6 && node; depth += 1) {
    let sibling = node.previousElementSibling;
    while (sibling) {
      const nestedMarkdown = sibling.querySelector(
        ".ds-markdown, [class*='ds-markdown']",
      );
      const text = domText(sibling);
      if (text && !nestedMarkdown) {
        return { text, assets: collectDomImages(sibling, doc) };
      }
      sibling = sibling.previousElementSibling;
    }
    node = node.parentElement;
  }
  return { text: "", assets: [] };
}

function fallbackRows(doc: Document): Element[] {
  const branded = queryTopLevel(doc, "[data-message-author-role], [data-role]");
  if (branded.length > 0) return branded;
  const main = doc.querySelector("main");
  if (!main) return [];
  return Array.from(main.children).filter((element) => domText(element).length > 0);
}

function captureFromDom(doc: Document, location: Location): IngestConversationPayload | null {
  const capturedAt = Date.now();
  const messages: IngestMessage[] = [];
  let parent: string | null = null;
  let lastUserText = "";

  const push = (
    role: "user" | "assistant",
    content: string,
    assets: IngestAssetRef[] = [],
  ): void => {
    const text = content.trim();
    if (!text && assets.length === 0) return;
    if (messages.length >= 500) return;
    const id = `dom-${String(messages.length).padStart(4, "0")}-${hashString(
      `${role}:${text.slice(0, 96)}:${assets.length}`,
    )}`;
    messages.push(
      makeMessage({
        id,
        parent,
        role,
        content: text,
        createdAt: capturedAt,
        assets,
      }),
    );
    parent = id;
  };

  const markdowns = queryTopLevel(doc, ".ds-markdown, [class*='ds-markdown--block']");
  if (markdowns.length > 0) {
    for (const markdown of markdowns) {
      const prompt = promptBefore(markdown, doc);
      if (prompt.text && prompt.text !== lastUserText) {
        push("user", prompt.text, prompt.assets);
        lastUserText = prompt.text;
      }
      push("assistant", domText(markdown), collectDomImages(markdown, doc));
    }
  } else {
    const rows = fallbackRows(doc);
    rows.forEach((row, index) => {
      const role = index % 2 === 0 ? "user" : "assistant";
      push(role, domText(row), collectDomImages(row, doc));
    });
  }

  if (messages.length === 0) return null;

  const pathMatch = location.pathname.match(/\/a\/chat\/s\/([^/?#]+)/);
  const externalId = pathMatch
    ? pathMatch[1]
    : new URLSearchParams(location.search).get("chat_session_id") ||
      domConversationId(location, doc.title || "deepseek");
  const title = sanitizeDocumentTitle(doc.title, [
    /\s*[-|·]\s*DeepSeek\s*$/i,
    /\s*[-|·]\s*深度求索\s*$/,
  ]);

  return finalizePayload({
    platform: "deepseek",
    externalId,
    title: title && !/^(deepseek|chat)$/i.test(title) ? title : "",
    createdAt: messages[0]?.created_at ?? capturedAt,
    updatedAt: capturedAt,
    messages,
    metadata: {
      capturedVia: "browser_extension",
      source: "dom",
      url: location.href,
    },
  });
}

function parseCompletionStream(
  bodyText: string,
  requestBody?: string | null,
): IngestConversationPayload | null {
  let sessionId = "";
  let prompt = "";
  let parentMessageId: string | null = null;
  let thinkingMode = false;

  if (requestBody) {
    const req = tryParseJson(requestBody);
    if (isRecord(req)) {
      sessionId = asString(req.chat_session_id) || sessionId;
      prompt = asString(req.prompt).trim();
      parentMessageId = scalarId(req.parent_message_id) || null;
      thinkingMode = req.thinking_enabled === true;
    }
  }

  let responseMessageId = "";
  let responseText = "";
  let thinkingText = "";
  let currentPath = thinkingMode ? "response/thinking_content" : "response/content";

  for (const rawLine of bodyText.split(/\r?\n/)) {
    const trimmed = rawLine.trim();
    if (!trimmed.startsWith("data:")) continue;
    const dataStr = trimmed.slice(5).trim();
    if (!dataStr || dataStr === "[DONE]") continue;
    const parsed = tryParseJson(dataStr);
    if (!isRecord(parsed)) continue;

    if (!sessionId && asString(parsed.chat_session_id)) {
      sessionId = asString(parsed.chat_session_id);
    }
    if (typeof parsed.response_message_id === "number" || typeof parsed.response_message_id === "string") {
      responseMessageId = scalarId(parsed.response_message_id);
    }
    if (typeof parsed.p === "string") currentPath = parsed.p;

    // DeepSeek SSE emits `{ v: "token" }` deltas with path `p` switching between
    // `thinking_content` and `content`, or JSON patches in `v` array.
    if (typeof parsed.v === "string") {
      if (currentPath.includes("thinking")) thinkingText += parsed.v;
      else responseText += parsed.v;
    } else if (isRecord(parsed.v) && isRecord(parsed.v.response)) {
      const resp = parsed.v.response;
      responseMessageId = scalarId(resp.message_id) || responseMessageId;
      const frags = asArray(resp.fragments);
      if (frags.length > 0) {
        const rendered = renderFragments(frags, responseMessageId || "ds-resp");
        if (rendered.text) responseText = rendered.text;
        if (rendered.thinking) thinkingText = rendered.thinking;
      }
    } else if (Array.isArray(parsed.v)) {
      for (const patch of parsed.v) {
        if (!isRecord(patch)) continue;
        const p = asString(patch.p);
        if (p === "fragments" && Array.isArray(patch.v)) {
          const rendered = renderFragments(patch.v, responseMessageId || "ds-resp");
          if (rendered.text) responseText = rendered.text;
          if (rendered.thinking) thinkingText = rendered.thinking;
        } else if (typeof patch.v === "string") {
          if (p.includes("thinking")) thinkingText += patch.v;
          else if (p.includes("content")) responseText += patch.v;
        }
      }
    }
    if (typeof parsed.content === "string") responseText += parsed.content;
    if (typeof parsed.reasoning_content === "string") thinkingText += parsed.reasoning_content;
  }

  if (!sessionId || (!prompt && !responseText.trim() && !thinkingText.trim())) {
    return null;
  }

  const now = Date.now();
  const messages: IngestMessage[] = [];
  let prevParent = parentMessageId;
  if (prompt) {
    const userId = `prompt-${hashString(`${sessionId}:${prompt}`)}`;
    messages.push(
      makeMessage({
        id: userId,
        parent: prevParent,
        role: "user",
        content: prompt,
        createdAt: now,
      }),
    );
    prevParent = userId;
  }
  if (responseText.trim() || thinkingText.trim()) {
    const id = responseMessageId || `response-${hashString(`${sessionId}:${prompt}:${responseText.slice(0, 64)}`)}`;
    messages.push(
      makeMessage({
        id,
        parent: prevParent,
        role: "assistant",
        content: responseText.trim(),
        thinking: thinkingText.trim() || null,
        createdAt: now + 1,
      }),
    );
  }

  return finalizePayload({
    platform: "deepseek",
    externalId: sessionId,
    title: "",
    createdAt: now,
    updatedAt: now + 1,
    messages,
    metadata: {
      capturedVia: "browser_extension",
      source: "stream",
    },
  });
}

export async function fetchDeepSeekConversationByUrl(
  rawUrl: string,
): Promise<IngestConversationPayload | null> {
  let url: URL;
  try {
    url = new URL(rawUrl);
  } catch {
    return null;
  }
  const match = url.pathname.match(/\/a\/chat\/s\/([^/?#]+)/);
  const sessionId = match?.[1];
  if (!sessionId) return null;

  try {
    const res = await fetch(
      `${url.origin}/api/v0/chat/history_messages?chat_session_id=${encodeURIComponent(sessionId)}`,
      { credentials: "include", headers: { accept: "application/json" } },
    );
    if (!res.ok) return null;
    const data: unknown = await res.json();
    const payload = normalizeConversation(data, sessionId);
    if (payload) {
      payload.replace_messages = true;
      if (payload.metadata && typeof payload.metadata === "object") {
        (payload.metadata as Record<string, unknown>).source = "history_api";
      }
    }
    return payload;
  } catch {
    return null;
  }
}

export const deepseekAdapter: Adapter = {
  platform: "deepseek",
  matchesNetwork(url, method) {
    const upper = method.toUpperCase();
    if (upper !== "GET" && upper !== "POST") return false;
    return (
      /^\/api\/v0\/chat\/history_messages\/?$/.test(url.pathname) ||
      /^\/api\/v0\/chat\/completion\/?$/.test(url.pathname)
    );
  },
  parseNetwork(url, bodyText, contentType, requestBody) {
    if (
      /\/completion\/?$/.test(url.pathname) ||
      /event-stream/i.test(contentType) ||
      bodyText.trimStart().startsWith("data:")
    ) {
      const payload = parseCompletionStream(bodyText, requestBody);
      return payload ? [payload] : [];
    }
    const parsed = tryParseJson(bodyText.trim());
    if (parsed === undefined) return [];
    const fallbackId = url.searchParams.get("chat_session_id") ?? undefined;
    try {
      const payload = normalizeConversation(parsed, fallbackId ?? undefined);
      return payload ? [payload] : [];
    } catch {
      return [];
    }
  },
  captureFromDom,
  fetchConversationByUrl: fetchDeepSeekConversationByUrl,
};
