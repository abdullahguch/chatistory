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
    if (!rendered.text && !rendered.thinking && rendered.assets.length === 0) return;

    const role = roleFor(entry.role, fragments);
    seenIds.add(messageId);
    built.push({
      message: makeMessage({
        id: messageId,
        parent: null,
        role,
        content: rendered.text,
        thinking: rendered.thinking,
        createdAt: toMillis(
          entry.inserted_at ?? entry.insertedAt ?? entry.created_at ?? entry.createdAt,
          0,
        ),
        assets: rendered.assets,
      }),
      parentId: scalarId(entry.parent_id) || scalarId(entry.parentId) || null,
    });
  });

  if (built.length === 0) return null;

  // Apply native parent links, falling back to the previous message in the log
  // when a parent was deleted or rewritten by DeepSeek.
  const knownIds = new Set(built.map(({ message }) => message.external_message_id));
  let previousId: string | null = null;
  const messages: IngestMessage[] = built.map(({ message, parentId }) => {
    message.external_parent_id =
      parentId && parentId !== message.external_message_id && knownIds.has(parentId)
        ? parentId
        : previousId;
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

export const deepseekAdapter: Adapter = {
  platform: "deepseek",
  matchesNetwork(url, method) {
    const upper = method.toUpperCase();
    if (upper !== "GET" && upper !== "POST") return false;
    return /^\/api\/v0\/chat\/history_messages\/?$/.test(url.pathname);
  },
  parseNetwork(url, bodyText, _contentType) {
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
};
