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
  kind: "image" | "audio" | "video",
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
    (kind === "image" ? "image/png" : kind === "audio" ? "audio/mpeg" : "video/mp4");
  const url = httpUrl(rawPointer) ?? httpUrl(asString(pointer.url));
  const extension =
    mime === "image/jpeg"
      ? "jpg"
      : kind === "image"
        ? "png"
        : kind === "audio"
          ? "mp3"
          : "mp4";
  return makeAssetRef({
    externalId: rawPointer || `${messageId}-${kind}-${index}`,
    url,
    mimeType: mime,
    filename: `${kind}-${index + 1}.${extension}`,
    assetType: kind,
  });
}

function extractThoughts(content: Record<string, unknown>): string {
  const parts: string[] = [];
  for (const item of asArray(content.thoughts)) {
    if (typeof item === "string" && item.trim()) {
      parts.push(item.trim());
    } else if (isRecord(item)) {
      const summary = asString(item.summary).trim();
      const text = asString(item.content || item.text).trim();
      if (summary && text) parts.push(`**${summary}**\n\n${text}`);
      else if (text) parts.push(text);
      else if (summary) parts.push(summary);
    }
  }
  return parts.join("\n\n").trim();
}

function extractContent(
  content: unknown,
  messageMetadata: Record<string, unknown>,
  messageId: string,
): { text: string; thinking: string; assets: IngestAssetRef[] } {
  if (!isRecord(content)) return { text: "", thinking: "", assets: [] };

  const contentType = asString(content.content_type);
  const texts: string[] = [];
  let thinking = "";
  const assets: IngestAssetRef[] = [];

  if (contentType === "thoughts") {
    thinking = extractThoughts(content);
  } else if (contentType === "reasoning_recap") {
    thinking = asString(content.content || content.text).trim();
  } else if (contentType === "code" && typeof content.text === "string") {
    const language = asString(content.language) || "";
    texts.push(`\`\`\`${language}\n${content.text}\n\`\`\``);
  } else if (contentType === "execution_output" && typeof content.text === "string") {
    if (content.text.trim()) {
      texts.push(`**Output**\n\n\`\`\`\n${content.text}\n\`\`\``);
    }
  } else if (contentType === "tether_browsing_display") {
    const result = asString(content.result || content.text).trim();
    if (result) texts.push(result);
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
      if (partType === "real_time_user_audio_video_asset_pointer") {
        if (isRecord(part.audio_asset_pointer)) {
          const asset = pointerAsset(part.audio_asset_pointer, "audio", messageId, index);
          if (asset) assets.push(asset);
        }
        for (const frame of asArray(part.frames_asset_pointers)) {
          if (isRecord(frame)) {
            const asset = pointerAsset(frame, "image", messageId, index);
            if (asset) assets.push(asset);
          }
        }
        if (isRecord(part.video_container_asset_pointer)) {
          const asset = pointerAsset(part.video_container_asset_pointer, "video", messageId, index);
          if (asset) assets.push(asset);
        }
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

  // ChatGPT stores uploaded attachments on `message.metadata.attachments`;
  // older payloads occasionally nested them on `content.metadata.attachments`.
  const contentMetadata = isRecord(content.metadata) ? content.metadata : null;
  const attachmentLists = [
    ...asArray(messageMetadata.attachments),
    ...(contentMetadata ? asArray(contentMetadata.attachments) : []),
  ];
  for (let i = 0; i < attachmentLists.length; i += 1) {
    const attachment = attachmentLists[i];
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
        `${messageId}-attachment-${i}`,
      url: httpUrl(attachment.url) ?? httpUrl(attachment.download_url),
      mimeType: attachmentMime,
      filename: name,
      assetType: (isImage ? "image" : "document") as AssetType,
    });
    if (asset) assets.push(asset);
  }

  return { text: texts.join("\n").trim(), thinking, assets: dedupeAssets(assets) };
}

export function normalizeConversation(raw: unknown): IngestConversationPayload | null {
  if (!isRecord(raw)) return null;
  const mapping = isRecord(raw.mapping) ? raw.mapping : null;
  if (!mapping) return null;

  const conversationId = asString(raw.conversation_id) || asString(raw.id);
  if (!conversationId) return null;

  // Map every mapping node (including hidden/structural/thoughts nodes) to its
  // parent so skipped intermediate nodes don't shatter the conversation tree.
  const nodeParents = new Map<string, string | null>();
  const nodeById = new Map<string, Record<string, unknown>>();
  for (const [key, nodeValue] of Object.entries(mapping)) {
    if (!isRecord(nodeValue)) continue;
    const nodeId = asString(nodeValue.id) || key;
    const parent = asString(nodeValue.parent) || null;
    nodeParents.set(nodeId, parent);
    nodeById.set(nodeId, nodeValue);
  }

  const messages: IngestMessage[] = [];
  const rawParentForMessage = new Map<string, string | null>();
  const messageIdForNodeId = new Map<string, string>();
  const pendingThinking = new Map<string, string[]>();

  for (const [nodeId, nodeValue] of nodeById.entries()) {
    const messageRaw = nodeValue.message;
    if (!isRecord(messageRaw)) continue;

    const author = isRecord(messageRaw.author) ? messageRaw.author : {};
    const metadata = isRecord(messageRaw.metadata) ? messageRaw.metadata : {};
    const roleRaw = asString(author.role) || asString(messageRaw.role);
    const messageId = asString(messageRaw.id) || nodeId;
    if (!messageId) continue;

    const { text, thinking: contentThinking, assets } = extractContent(
      messageRaw.content,
      metadata,
      messageId,
    );
    const metadataThinking =
      asString(metadata.reasoning) ||
      asString(metadata.thinking) ||
      asString(metadata.reasoning_summary) ||
      "";
    const thinking = [contentThinking, metadataThinking].filter(Boolean).join("\n\n").trim();

    if (!text && !thinking && assets.length === 0) continue;
    if (roleRaw === "system" && !text.trim()) continue;

    const contentType = isRecord(messageRaw.content)
      ? asString(messageRaw.content.content_type)
      : "";
    if ((contentType === "thoughts" || contentType === "reasoning_recap") && !text && assets.length === 0) {
      // Fold reasoning-only nodes into the next visible message when possible,
      // or retain as a thinking-only assistant message if orphaned.
      pendingThinking.set(nodeId, [...(pendingThinking.get(nodeId) ?? []), thinking]);
      continue;
    }

    const modelSlug =
      asString(metadata.model_slug) ||
      asString(metadata.model) ||
      asString(messageRaw.model_slug) ||
      "";

    const createdAt = toMillis(
      messageRaw.create_time ?? messageRaw.created_at ?? nodeValue.create_time,
      0,
    );

    const parentNodeId = asString(nodeValue.parent) || null;
    rawParentForMessage.set(messageId, parentNodeId);
    messageIdForNodeId.set(nodeId, messageId);

    messages.push(
      makeMessage({
        id: messageId,
        parent: null,
        role: normalizeRole(roleRaw),
        content: text,
        thinking: thinking || null,
        model: modelSlug || null,
        createdAt,
        assets,
      }),
    );
  }

  // Walk up skipped intermediate nodes to attach each kept message to its
  // nearest surviving ancestor, and fold any skipped `thoughts` nodes onto it.
  const resolveSurvivingParent = (startNodeId: string | null): string | null => {
    const visited = new Set<string>();
    let cursor = startNodeId;
    while (cursor && !visited.has(cursor)) {
      visited.add(cursor);
      const survivingId = messageIdForNodeId.get(cursor);
      if (survivingId) return survivingId;
      cursor = nodeParents.get(cursor) ?? null;
    }
    return null;
  };

  for (const message of messages) {
    const startParentNode = rawParentForMessage.get(message.external_message_id) ?? null;
    const parentId = resolveSurvivingParent(startParentNode);
    message.external_parent_id =
      parentId && parentId !== message.external_message_id ? parentId : null;

    // Collect thinking traces from skipped immediate ancestors.
    if (message.role === "assistant") {
      const collected: string[] = [];
      const visited = new Set<string>();
      let cursor = startParentNode;
      while (cursor && !visited.has(cursor) && !messageIdForNodeId.has(cursor)) {
        visited.add(cursor);
        const trace = pendingThinking.get(cursor);
        if (trace) collected.unshift(...trace);
        cursor = nodeParents.get(cursor) ?? null;
      }
      if (collected.length > 0) {
        message.thinking_markdown = [message.thinking_markdown, ...collected]
          .filter(Boolean)
          .join("\n\n");
      }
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
    replaceMessages: true,
    messages,
    metadata: {
      capturedVia: "browser_extension",
      source: "network",
      ...(asString(raw.current_node) ? { currentNode: asString(raw.current_node) } : {}),
    },
  });
}

function parseCompletionStream(
  bodyText: string,
  requestBody?: string | null,
): IngestConversationPayload | null {
  let conversationId = "";
  let userMessage: IngestMessage | null = null;
  let assistantId = "";
  let assistantText = "";
  let assistantThinking = "";
  let assistantParent: string | null = null;
  let modelSlug: string | null = null;
  let createdAt = Date.now();

  if (requestBody) {
    try {
      const req = JSON.parse(requestBody) as unknown;
      if (isRecord(req)) {
        conversationId = asString(req.conversation_id) || conversationId;
        modelSlug = asString(req.model) || modelSlug;
        const reqMessages = asArray(req.messages);
        const firstUser = reqMessages[reqMessages.length - 1];
        if (isRecord(firstUser)) {
          const msgId = asString(firstUser.id) || `u-${hashString(requestBody.slice(0, 256))}`;
          const { text, assets } = extractContent(
            firstUser.content,
            isRecord(firstUser.metadata) ? firstUser.metadata : {},
            msgId,
          );
          if (text || assets.length > 0) {
            const parent = asString(req.parent_message_id) || null;
            userMessage = makeMessage({
              id: msgId,
              parent: parent && parent !== msgId ? parent : null,
              role: "user",
              content: text,
              createdAt,
              assets,
            });
            assistantParent = msgId;
          }
        }
      }
    } catch {
      // Request body was not JSON.
    }
  }

  for (const rawLine of bodyText.split(/\r?\n/)) {
    const trimmed = rawLine.trim();
    if (!trimmed.startsWith("data:")) continue;
    const dataStr = trimmed.slice(5).trim();
    if (!dataStr || dataStr === "[DONE]") continue;
    let parsed: unknown;
    try {
      parsed = JSON.parse(dataStr);
    } catch {
      continue;
    }
    if (!isRecord(parsed)) continue;

    if (!conversationId && asString(parsed.conversation_id)) {
      conversationId = asString(parsed.conversation_id);
    }

    // Modern ChatGPT SSE delta format (`{ v: "...", p: "/message/content/parts/0", o: "append" }`).
    if (typeof parsed.v === "string" && (parsed.o === "append" || !parsed.o)) {
      const path = asString(parsed.p);
      if (path.includes("thoughts")) {
        assistantThinking += parsed.v;
      } else {
        assistantText += parsed.v;
      }
      continue;
    }
    if (isRecord(parsed.v) && isRecord(parsed.v.message)) {
      const msg = parsed.v.message;
      const author = isRecord(msg.author) ? asString(msg.author.role) : "";
      if (author === "assistant") {
        assistantId = asString(msg.id) || assistantId;
        const meta = isRecord(msg.metadata) ? msg.metadata : {};
        modelSlug = asString(meta.model_slug) || modelSlug;
        const { text, thinking } = extractContent(msg.content, meta, assistantId || "a");
        if (text && text.length >= assistantText.length) assistantText = text;
        if (thinking && thinking.length >= assistantThinking.length) assistantThinking = thinking;
        createdAt = toMillis(msg.create_time, createdAt);
      }
      continue;
    }

    // Classic ChatGPT SSE format (`{ message: { author: { role: "assistant" }, content: { parts: [...] } } }`).
    if (isRecord(parsed.message)) {
      const msg = parsed.message;
      const author = isRecord(msg.author) ? asString(msg.author.role) : "";
      if (author === "assistant") {
        assistantId = asString(msg.id) || assistantId;
        const meta = isRecord(msg.metadata) ? msg.metadata : {};
        modelSlug = asString(meta.model_slug) || modelSlug;
        const { text, thinking } = extractContent(msg.content, meta, assistantId || "a");
        if (text && text.length >= assistantText.length) assistantText = text;
        if (thinking && thinking.length >= assistantThinking.length) assistantThinking = thinking;
        createdAt = toMillis(msg.create_time, createdAt);
      } else if (author === "user" && !userMessage) {
        const msgId = asString(msg.id) || `u-${hashString(dataStr.slice(0, 256))}`;
        const meta = isRecord(msg.metadata) ? msg.metadata : {};
        const { text, assets } = extractContent(msg.content, meta, msgId);
        if (text || assets.length > 0) {
          userMessage = makeMessage({
            id: msgId,
            parent: null,
            role: "user",
            content: text,
            createdAt: toMillis(msg.create_time, createdAt),
            assets,
          });
          assistantParent = msgId;
        }
      }
    }
  }

  if (!conversationId || (!assistantText.trim() && !assistantThinking.trim())) {
    return null;
  }

  const messages: IngestMessage[] = [];
  if (userMessage) messages.push(userMessage);
  messages.push(
    makeMessage({
      id: assistantId || `a-${hashString(`${conversationId}:${assistantText.slice(0, 96)}`)}`,
      parent: assistantParent,
      role: "assistant",
      content: assistantText.trim(),
      thinking: assistantThinking.trim() || null,
      model: modelSlug,
      createdAt: createdAt + 1,
    }),
  );

  return finalizePayload({
    platform: "chatgpt",
    externalId: conversationId,
    title: "",
    modelSlug,
    createdAt,
    updatedAt: createdAt + 1,
    messages,
    metadata: {
      capturedVia: "browser_extension",
      source: "stream",
    },
  });
}

let cachedAccessToken: { token: string; accountId: string; at: number } | null = null;

async function fetchChatGptSession(): Promise<{ token: string; accountId: string } | null> {
  if (cachedAccessToken && Date.now() - cachedAccessToken.at < 5 * 60 * 1000) {
    return { token: cachedAccessToken.token, accountId: cachedAccessToken.accountId };
  }
  try {
    const res = await fetch(`${window.location.origin}/api/auth/session`, {
      credentials: "include",
      headers: { accept: "application/json" },
    });
    if (!res.ok) return null;
    const data: unknown = await res.json();
    if (!isRecord(data) || typeof data.accessToken !== "string" || !data.accessToken) {
      return null;
    }
    const accountId =
      isRecord(data.account) && typeof data.account.id === "string"
        ? data.account.id
        : "";
    cachedAccessToken = { token: data.accessToken, accountId, at: Date.now() };
    return { token: data.accessToken, accountId };
  } catch {
    return null;
  }
}

export async function fetchChatGptConversationByUrl(
  rawUrl: string,
): Promise<IngestConversationPayload | null> {
  let url: URL;
  try {
    url = new URL(rawUrl);
  } catch {
    return null;
  }
  const match = url.pathname.match(/(?:\/g\/[^/?#]+)?\/c\/([^/?#]+)/);
  if (!match?.[1]) return null;
  const session = await fetchChatGptSession();
  if (!session) return null;

  const headers: Record<string, string> = {
    accept: "application/json",
    authorization: `Bearer ${session.token}`,
  };
  if (session.accountId) headers["ChatGPT-Account-Id"] = session.accountId;

  const res = await fetch(
    `${url.origin}/backend-api/conversation/${encodeURIComponent(match[1])}`,
    { credentials: "include", headers },
  );
  if (!res.ok) return null;
  const data: unknown = await res.json();
  const payload = normalizeConversation(data);
  if (payload && payload.metadata && typeof payload.metadata === "object") {
    (payload.metadata as Record<string, unknown>).source = "history_api";
  }
  return payload;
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

  const pathMatch = location.pathname.match(/(?:\/g\/[^/?#]+)?\/c\/([^/?#]+)/);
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
    const upper = method.toUpperCase();
    if (upper === "GET") {
      return /^\/backend-api\/conversation\/[^/]+\/?$/.test(url.pathname);
    }
    if (upper === "POST") {
      return /^\/backend-api\/(?:f\/)?conversation\/?$/.test(url.pathname);
    }
    return false;
  },
  parseNetwork(url, bodyText, contentType, requestBody) {
    if (
      /event-stream/i.test(contentType) ||
      bodyText.trimStart().startsWith("data:") ||
      bodyText.trimStart().startsWith("event:")
    ) {
      const payload = parseCompletionStream(bodyText, requestBody);
      return payload ? [payload] : [];
    }
    if (!/json/i.test(contentType) && !bodyText.trimStart().startsWith("{")) {
      return [];
    }
    try {
      const raw: unknown = JSON.parse(bodyText);
      const payload = normalizeConversation(raw);
      if (!payload) return [];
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
  fetchConversationByUrl: fetchChatGptConversationByUrl,
};
