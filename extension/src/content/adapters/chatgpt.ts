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
  finalizePayload,
  hashString,
  httpUrl,
  isRecord,
  makeAssetRef,
  makeMessage,
  mimeFromFilename,
  normalizeRole,
  queryTopLevel,
  sanitizeDocumentTitle,
  timestampFromElement,
  toMillis,
} from "./util";

function pointerAsset(
  pointer: Record<string, unknown>,
  kind: "image" | "audio",
  messageId: string,
  index: number,
): IngestAssetRef | null {
  const rawPointer =
    asString(pointer.asset_pointer) ||
    asString(pointer.pointer) ||
    asString(pointer.url) ||
    asString(pointer.file_id);
  const mime =
    asString(pointer.mime_type) ||
    (kind === "image" ? "image/png" : "audio/mpeg");
  const url = httpUrl(rawPointer) ?? httpUrl(asString(pointer.url));
  const extension = mime === "image/jpeg" ? "jpg" : kind === "image" ? "png" : "mp3";
  return makeAssetRef({
    externalId: rawPointer || `${messageId}-${kind}-${index}`,
    url,
    mimeType: mime,
    filename: `${kind === "image" ? "image" : "audio"}-${index + 1}.${extension}`,
    assetType: kind,
  });
}

function extractContent(
  content: unknown,
  messageId: string,
): { text: string; assets: IngestAssetRef[] } {
  if (!isRecord(content)) return { text: "", assets: [] };

  const contentType = asString(content.content_type);
  const texts: string[] = [];
  const assets: IngestAssetRef[] = [];

  if (contentType === "code" && typeof content.text === "string") {
    const language = asString(content.language) || "";
    texts.push(`\`\`\`${language}\n${content.text}\n\`\`\``);
  } else {
    const parts = asArray(content.parts);
    parts.forEach((part, index) => {
      if (typeof part === "string") {
        texts.push(part);
        return;
      }
      if (!isRecord(part)) return;
      const partType = asString(part.content_type);
      if (
        partType === "image_asset_pointer" ||
        partType === "audio_asset_pointer" ||
        part.asset_pointer !== undefined
      ) {
        const kind: "image" | "audio" =
          partType === "audio_asset_pointer" ? "audio" : "image";
        const asset = pointerAsset(part, kind, messageId, index);
        if (asset) assets.push(asset);
        return;
      }
      if (typeof part.text === "string") {
        texts.push(part.text);
        return;
      }
      if (typeof part.content === "string") {
        texts.push(part.content);
      }
    });

    if (texts.length === 0 && typeof content.text === "string") {
      texts.push(content.text);
    }
  }

  // Attachments listed in metadata have no signed URL here, but their native
  // IDs and filenames are still useful references for the vault.
  const metadata = isRecord(content.metadata) ? content.metadata : null;
  if (metadata) {
    for (const attachment of asArray(metadata.attachments)) {
      if (!isRecord(attachment)) continue;
      const name = asString(attachment.name) || undefined;
      const attachmentMime =
        asString(attachment.mime_type) ||
        asString(attachment.mimeType) ||
        (name ? mimeFromFilename(name) : "application/octet-stream");
      const isImage =
        attachment.is_image === true || attachmentMime.startsWith("image/");
      const asset = makeAssetRef({
        externalId:
          asString(attachment.id) ||
          asString(attachment.file_id) ||
          `${messageId}-attachment`,
        url: httpUrl(attachment.url) ?? httpUrl(attachment.download_url),
        mimeType: attachmentMime,
        filename: name,
        assetType: (isImage ? "image" : "document") as AssetType,
      });
      if (asset) assets.push(asset);
    }
  }

  return { text: texts.join("\n").trim(), assets: dedupeAssets(assets) };
}

export function normalizeConversation(raw: unknown): IngestConversationPayload | null {
  if (!isRecord(raw)) return null;
  const mapping = isRecord(raw.mapping) ? raw.mapping : null;
  if (!mapping) return null;

  const conversationId = asString(raw.conversation_id) || asString(raw.id);
  if (!conversationId) return null;

  const nodeIds = new Set(Object.keys(mapping));
  const messages: IngestMessage[] = [];

  for (const nodeValue of Object.values(mapping)) {
    if (!isRecord(nodeValue)) continue;
    const messageRaw = nodeValue.message;
    if (!isRecord(messageRaw)) continue;

    const author = isRecord(messageRaw.author) ? messageRaw.author : {};
    const metadata = isRecord(messageRaw.metadata) ? messageRaw.metadata : {};
    const roleRaw = asString(author.role) || asString(messageRaw.role);
    const messageId = asString(messageRaw.id) || asString(nodeValue.id);
    if (!messageId) continue;

    const { text, assets } = extractContent(messageRaw.content, messageId);
    if (!text && assets.length === 0) continue;
    if (roleRaw === "system" && !text.trim()) continue;

    let parent = asString(nodeValue.parent);
    if (!parent || parent === messageId || !nodeIds.has(parent)) parent = "";

    // Reasoning models expose summaries in metadata.reasoning / thinking.
    const thinking =
      asString(metadata.reasoning) ||
      asString(metadata.thinking) ||
      asString(metadata.reasoning_summary) ||
      "";

    const modelSlug =
      asString(metadata.model_slug) ||
      asString(metadata.model) ||
      asString(messageRaw.model_slug) ||
      "";

    const createdAt = toMillis(
      messageRaw.create_time ?? messageRaw.created_at ?? nodeValue.create_time,
      0,
    );

    messages.push(
      makeMessage({
        id: messageId,
        parent: parent || null,
        role: normalizeRole(roleRaw),
        content: text,
        thinking: thinking || null,
        model: modelSlug || null,
        createdAt,
        assets,
      }),
    );
  }

  // Mapping nodes without a renderable message (such as the synthetic root)
  // are structural only; parent links should point at real messages.
  const messageIds = new Set(messages.map((message) => message.external_message_id));
  for (const message of messages) {
    if (
      message.external_parent_id &&
      !messageIds.has(message.external_parent_id)
    ) {
      message.external_parent_id = null;
    }
  }

  messages.sort(
    (left, right) =>
      left.created_at - right.created_at ||
      left.external_message_id.localeCompare(right.external_message_id),
  );

  const currentModel =
    asString(raw.default_model_slug) ||
    asString(raw.model_slug) ||
    asString(raw.model);

  return finalizePayload({
    platform: "chatgpt",
    externalId: conversationId,
    title: asString(raw.title),
    modelSlug: currentModel || null,
    createdAt: toMillis(raw.create_time ?? raw.created_at, 0),
    updatedAt: toMillis(raw.update_time ?? raw.updated_at, 0),
    messages,
    metadata: {
      capturedVia: "browser_extension",
      source: "network",
      ...(asString(raw.current_node) ? { currentNode: asString(raw.current_node) } : {}),
    },
  });
}

const CHATGPT_ROLES = new Set(["user", "assistant", "system", "tool"]);

function captureFromDom(doc: Document, location: Location): IngestConversationPayload | null {
  const nodes = queryTopLevel(doc, "[data-message-author-role]").filter((node) => {
    const role = node.getAttribute("data-message-author-role") ?? "";
    return CHATGPT_ROLES.has(role);
  });
  if (nodes.length === 0) return null;

  const capturedAt = Date.now();
  const messages: IngestMessage[] = [];
  let parent: string | null = null;
  let index = 0;

  for (const node of nodes) {
    if (messages.length >= 500) break;
    const role = normalizeRole(node.getAttribute("data-message-author-role")) as MessageRole;
    const contentRoot = node.querySelector(".markdown, .whitespace-pre-wrap") ?? node;
    const text = domText(contentRoot);
    const assets = collectDomImages(node, doc);
    if (!text && assets.length === 0) continue;

    const id = `dom-${String(index).padStart(4, "0")}-${hashString(
      `${role}:${text.slice(0, 96)}:${assets.length}`,
    )}`;
    const timestamp = timestampFromElement(node) || capturedAt;
    messages.push(
      makeMessage({
        id,
        parent,
        role,
        content: text,
        createdAt: timestamp,
        assets,
      }),
    );
    parent = id;
    index += 1;
  }

  if (messages.length === 0) return null;

  const pathMatch = location.pathname.match(/\/c\/([^/?#]+)/);
  const externalId = pathMatch
    ? pathMatch[1]
    : domConversationId(location, doc.title || "chatgpt");

  const title = sanitizeDocumentTitle(doc.title, [/\s*[-|·]\s*ChatGPT\s*$/i]);

  return finalizePayload({
    platform: "chatgpt",
    externalId,
    title: title && title.toLowerCase() !== "chatgpt" ? title : "",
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

export const chatgptAdapter: Adapter = {
  platform: "chatgpt",
  matchesNetwork(url, method) {
    if (method.toUpperCase() !== "GET") return false;
    return /^\/backend-api\/conversation\/[^/]+\/?$/.test(url.pathname);
  },
  parseNetwork(url, bodyText, contentType) {
    if (!/json/i.test(contentType) && !bodyText.trimStart().startsWith("{")) {
      return [];
    }
    try {
      const raw: unknown = JSON.parse(bodyText);
      const payload = normalizeConversation(raw);
      if (!payload) return [];
      // Prefer the conversation id embedded in the response, but fall back to
      // the URL path segment when the payload omits it.
      if (!payload.external_id) {
        const match = url.pathname.match(/\/backend-api\/conversation\/([^/]+)/);
        if (match) payload.external_id = match[1];
      }
      return [payload];
    } catch {
      return [];
    }
  },
  captureFromDom,
};
