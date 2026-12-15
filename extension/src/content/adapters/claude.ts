import type {
  AssetType,
  IngestAssetRef,
  IngestConversationPayload,
  IngestMessage,
} from "@chatistory/shared";
import type { Adapter } from "./types";
import {
  asArray,
  asString,
  assetTypeFromMime,
  collectDomImages,
  dedupeAssets,
  domConversationId,
  domText,
  finalizePayload,
  hashString,
  httpUrl,
  isRecord,
  makeAssetRef,
  makeMessage,
  mimeFromExtension,
  mimeFromFilename,
  normalizeRole,
  queryTopLevel,
  renderToolBlock,
  sanitizeDocumentTitle,
  textFromValue,
  timestampFromElement,
  toMillis,
} from "./util";

function attachmentAsset(
  raw: unknown,
  messageId: string,
  index: number,
): IngestAssetRef | null {
  if (!isRecord(raw)) return null;
  const name =
    asString(raw.file_name) ||
    asString(raw.filename) ||
    asString(raw.name) ||
    undefined;
  const rawMime =
    asString(raw.file_type) ||
    asString(raw.mime_type) ||
    asString(raw.mimeType) ||
    asString(raw.content_type);
  let mime = rawMime.includes("/")
    ? rawMime
    : name
      ? mimeFromFilename(name)
      : rawMime
        ? mimeFromExtension(rawMime)
        : "application/octet-stream";
  const url =
    httpUrl(raw.url) ??
    httpUrl(raw.source_url) ??
    httpUrl(raw.download_url) ??
    httpUrl(raw.preview_url);
  const extracted =
    typeof raw.extracted_content === "string" && raw.extracted_content.trim().length > 0
      ? raw.extracted_content
      : undefined;
  let filename = name;
  let inlineText = extracted;
  if (extracted && !url && !mime.startsWith("image/") && !mime.startsWith("text/")) {
    // Claude pre-extracts text for documents; store it as a text preview asset.
    mime = "text/plain";
    inlineText = extracted;
    if (filename && !filename.toLowerCase().endsWith(".txt")) {
      filename = `${filename}.txt`;
    }
  }
  const assetType: AssetType = mime.startsWith("image/")
    ? "image"
    : mime.startsWith("text/") || mime === "application/pdf"
      ? "document"
      : assetTypeFromMime(mime);
  return makeAssetRef({
    externalId:
      asString(raw.id) ||
      asString(raw.file_uuid) ||
      asString(raw.uuid) ||
      `${messageId}-attachment-${index}`,
    url,
    mimeType: mime,
    filename: filename || `attachment-${index + 1}`,
    inlineText,
    assetType,
  });
}

function normalizeMessage(
  raw: unknown,
  index: number,
): IngestMessage | null {
  if (!isRecord(raw)) return null;
  const id = asString(raw.uuid) || asString(raw.id) || `claude-msg-${index}`;
  let parent =
    asString(raw.parent_message_uuid) ||
    asString(raw.parent_uuid) ||
    asString(raw.parent);
  if (
    !parent ||
    parent === id ||
    parent === "00000000-0000-4000-8000-000000000000" ||
    parent === "root"
  ) {
    parent = "";
  }

  const sender = asString(raw.sender) || asString(raw.role);
  const normalizedSender = sender.toLowerCase();
  const role =
    normalizedSender === "human" || normalizedSender === "user"
      ? "user"
      : normalizeRole(sender);

  const contentBlocks = asArray(raw.content);
  const textParts: string[] = [];
  const thinkingParts: string[] = [];
  const assets: IngestAssetRef[] = [];

  contentBlocks.forEach((block, blockIndex) => {
    if (typeof block === "string") {
      if (block.trim()) textParts.push(block);
      return;
    }
    if (!isRecord(block)) return;
    const type = asString(block.type);
    if (type === "text") {
      const text = asString(block.text);
      if (text) textParts.push(text);
    } else if (type === "thinking") {
      const thinking = asString(block.thinking) || asString(block.text);
      if (thinking) thinkingParts.push(thinking);
    } else if (type === "tool_use") {
      textParts.push(renderToolBlock(asString(block.name) || "tool", block.input));
    } else if (type === "tool_result") {
      const resultText = textFromValue(block.content);
      if (resultText.trim()) {
        textParts.push(`**Tool result**\n\n\`\`\`\n${resultText.trim()}\n\`\`\``);
      }
    } else if (type === "image" || type === "document") {
      const source = isRecord(block.source) ? block.source : block;
      const attachment = attachmentAsset(source, id, blockIndex);
      if (attachment) assets.push(attachment);
    } else if (typeof block.text === "string" && block.text) {
      textParts.push(block.text);
    }
  });

  let text = textParts.join("\n\n").trim();
  if (!text) {
    text = (asString(raw.text) || textFromValue(raw.content)).trim();
  }

  const thinking = thinkingParts.join("\n\n").trim();
  if (!text && !thinking && assets.length === 0) return null;

  asArray(raw.attachments).forEach((attachment, attachmentIndex) => {
    const asset = attachmentAsset(attachment, id, attachmentIndex);
    if (asset) assets.push(asset);
  });
  asArray(raw.files).forEach((file, fileIndex) => {
    const asset = attachmentAsset(file, id, asArray(raw.attachments).length + fileIndex);
    if (asset) assets.push(asset);
  });

  const modelSlug = asString(raw.model) || asString(raw.model_slug) || "";

  return makeMessage({
    id,
    parent: parent || null,
    role,
    content: text,
    thinking: thinking || null,
    model: modelSlug || null,
    createdAt: toMillis(
      raw.created_at ?? raw.createdAt ?? raw.timestamp ?? raw.inserted_at,
      0,
    ),
    assets: dedupeAssets(assets),
  });
}

export function normalizeConversation(raw: unknown): IngestConversationPayload | null {
  if (!isRecord(raw)) return null;
  const messagesRaw = asArray(raw.chat_messages);
  if (messagesRaw.length === 0) return null;

  const conversationId =
    asString(raw.uuid) || asString(raw.id) || asString(raw.conversation_id);
  if (!conversationId) return null;

  const messages: IngestMessage[] = [];
  messagesRaw.forEach((entry, index) => {
    const message = normalizeMessage(entry, index);
    if (message) messages.push(message);
  });
  if (messages.length === 0) return null;

  messages.sort(
    (left, right) =>
      left.created_at - right.created_at ||
      left.external_message_id.localeCompare(right.external_message_id),
  );

  return finalizePayload({
    platform: "claude",
    externalId: conversationId,
    title: asString(raw.name) || asString(raw.title),
    modelSlug: asString(raw.model) || asString(raw.model_slug) || null,
    createdAt: toMillis(raw.created_at ?? raw.createdAt, 0),
    updatedAt: toMillis(raw.updated_at ?? raw.updatedAt, 0),
    messages,
    metadata: {
      capturedVia: "browser_extension",
      source: "network",
    },
  });
}

const CLAUDE_TURN_SELECTOR =
  '[data-testid="user-message"], [data-testid="assistant-message"], .font-claude-response, .font-claude-message';

function claudeRoleFor(node: Element, index: number): "user" | "assistant" {
  const testId = node.getAttribute("data-testid") ?? "";
  if (testId === "user-message") return "user";
  if (testId === "assistant-message") return "assistant";
  const className = typeof node.className === "string" ? node.className : "";
  if (/font-claude-(response|message)/.test(className)) return "assistant";
  const parentTestId = node.closest("[data-testid]")?.getAttribute("data-testid") ?? "";
  if (parentTestId === "user-message") return "user";
  if (parentTestId === "assistant-message") return "assistant";
  return index % 2 === 0 ? "user" : "assistant";
}

function captureFromDom(doc: Document, location: Location): IngestConversationPayload | null {
  const nodes = queryTopLevel(doc, CLAUDE_TURN_SELECTOR);
  if (nodes.length === 0) return null;

  const capturedAt = Date.now();
  const messages: IngestMessage[] = [];
  let parent: string | null = null;
  let index = 0;

  for (const node of nodes) {
    if (messages.length >= 500) break;
    const role = claudeRoleFor(node, index);
    const contentRoot =
      node.querySelector(".standard-markdown, .markdown, [data-testid='markdown']") ??
      node;
    const text = domText(contentRoot);
    const assets = collectDomImages(node, doc);
    if (!text && assets.length === 0) continue;

    const id = `dom-${String(index).padStart(4, "0")}-${hashString(
      `${role}:${text.slice(0, 96)}:${assets.length}`,
    )}`;
    messages.push(
      makeMessage({
        id,
        parent,
        role,
        content: text,
        createdAt: timestampFromElement(node) || capturedAt,
        assets,
      }),
    );
    parent = id;
    index += 1;
  }

  if (messages.length === 0) return null;

  const pathMatch = location.pathname.match(/\/chat\/([^/?#]+)/);
  const externalId = pathMatch
    ? pathMatch[1]
    : domConversationId(location, doc.title || "claude");
  const title = sanitizeDocumentTitle(doc.title, [/\s*[-|·]\s*Claude\s*$/i]);

  return finalizePayload({
    platform: "claude",
    externalId,
    title: title && title.toLowerCase() !== "claude" ? title : "",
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

export const claudeAdapter: Adapter = {
  platform: "claude",
  matchesNetwork(url, method) {
    if (method.toUpperCase() !== "GET") return false;
    return /^\/api\/organizations\/[^/]+\/chat_conversations\/[^/]+\/?$/.test(
      url.pathname,
    );
  },
  parseNetwork(_url, bodyText, contentType) {
    if (!/json/i.test(contentType) && !bodyText.trimStart().startsWith("{")) {
      return [];
    }
    try {
      const raw: unknown = JSON.parse(bodyText);
      const payload = normalizeConversation(raw);
      return payload ? [payload] : [];
    } catch {
      return [];
    }
  },
  captureFromDom,
};
