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
  filenameFromUrl,
  finalizePayload,
  hashString,
  httpUrl,
  isRecord,
  makeAssetRef,
  makeMessage,
  mimeFromFilename,
  mimeFromUrl,
  normalizeRole,
  queryTopLevel,
  sanitizeDocumentTitle,
  textFromValue,
  timestampFromElement,
  toMillis,
} from "./util";

function tryParseJson(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

function resolveGrokImageUrl(value: unknown): string | undefined {
  const direct = httpUrl(value) ?? (isRecord(value) ? httpUrl(value.url) : undefined);
  if (direct) return direct;
  const raw =
    typeof value === "string"
      ? value.trim()
      : isRecord(value)
        ? asString(value.url).trim()
        : "";
  if (!raw) return undefined;
  if (raw.startsWith("users/") || raw.startsWith("/users/")) {
    return `https://assets.grok.com/${raw.replace(/^\/+/, "")}`;
  }
  if (raw.startsWith("/")) {
    return `https://grok.com${raw}`;
  }
  return undefined;
}

function responseAsset(
  id: string,
  index: number,
  kind: "image" | "file",
  attachment: Record<string, unknown>,
): IngestAssetRef | null {
  const meta = isRecord(attachment.fileMetadata)
    ? attachment.fileMetadata
    : isRecord(attachment.metadata)
      ? attachment.metadata
      : attachment;
  const url =
    httpUrl(meta.url) ??
    httpUrl(meta.fileUri) ??
    httpUrl(meta.fileUrl) ??
    httpUrl(meta.downloadUrl) ??
    httpUrl(attachment.url);
  const name =
    asString(meta.fileName) ||
    asString(meta.filename) ||
    asString(meta.name) ||
    filenameFromUrl(url ?? "") ||
    undefined;
  const rawMime =
    asString(meta.mimeType) ||
    asString(meta.mime_type) ||
    asString(meta.contentType) ||
    (name ? mimeFromFilename(name) : "");
  let mime = rawMime.includes("/")
    ? rawMime
    : kind === "image"
      ? "image/png"
      : name
        ? mimeFromFilename(name)
        : "application/octet-stream";
  const extracted =
    typeof meta.extracted_content === "string" && meta.extracted_content.length > 0
      ? meta.extracted_content
      : typeof meta.extractedContent === "string" && meta.extractedContent.length > 0
        ? meta.extractedContent
        : undefined;

  let filename = name;
  let inlineText = extracted;
  if (extracted && !url && !mime.startsWith("image/") && !mime.startsWith("text/")) {
    mime = "text/plain";
    if (filename && !filename.toLowerCase().endsWith(".txt")) {
      filename = `${filename}.txt`;
    }
  }

  const assetType: AssetType =
    kind === "image" || mime.startsWith("image/")
      ? "image"
      : mime.startsWith("audio/")
        ? "audio"
        : mime.startsWith("video/")
          ? "video"
          : assetTypeFromMime(mime);

  return makeAssetRef({
    externalId:
      asString(meta.fileId) ||
      asString(meta.id) ||
      asString(meta.fileUuid) ||
      asString(attachment.fileId) ||
      `${id}-${kind}-${index}`,
    url,
    mimeType: mime,
    filename: filename ?? `${kind}-${index + 1}`,
    inlineText,
    assetType,
  });
}

function responseToMessage(
  raw: unknown,
  index: number,
  modelFallback?: string,
): IngestMessage | null {
  if (!isRecord(raw)) return null;
  const response = isRecord(raw.response) ? raw.response : raw;
  const id =
    asString(response.responseId) ||
    asString(response.id) ||
    asString(response.uuid) ||
    `grok-msg-${index}`;
  let parent =
    asString(response.parentResponseId) ||
    asString(response.parent_response_id) ||
    asString(response.parentResponse) ||
    asString(response.parentId) ||
    asString(response.parent);
  if (!parent || parent === id) parent = "";

  const sender =
    asString(response.sender) ||
    asString(response.role) ||
    asString(response.author);
  const lowerSender = sender.toLowerCase();
  const role =
    lowerSender === "human" || lowerSender === "user"
      ? "user"
      : normalizeRole(sender);

  let text = asString(response.message);
  if (!text && response.message !== undefined) text = textFromValue(response.message);
  if (!text) text = asString(response.text) || asString(response.content) || textFromValue(response.content);
  const thinking =
    asString(response.reasoning) ||
    asString(response.thinking) ||
    asString(response.reasoningText) ||
    asString(response.thoughts);

  const assets: IngestAssetRef[] = [];
  const imageUrls: unknown[] = [
    ...asArray(response.generatedImageUrls),
    ...asArray(response.imageUrls),
  ];
  imageUrls.forEach((value, imageIndex) => {
    const url = resolveGrokImageUrl(value);
    if (!url) return;
    const asset = makeAssetRef({
      externalId: `${id}-image-${imageIndex}`,
      url,
      mimeType: mimeFromUrl(url, "image/png"),
      filename: filenameFromUrl(url) ?? `generated-image-${imageIndex + 1}.png`,
      assetType: "image",
    });
    if (asset) assets.push(asset);
  });

  const attachments: unknown[] = [
    ...asArray(response.fileAttachments),
    ...asArray(response.attachments),
    ...asArray(response.files),
  ];
  attachments.forEach((attachment, attachmentIndex) => {
    if (!isRecord(attachment)) return;
    const asset = responseAsset(id, attachmentIndex, "file", attachment);
    if (asset) assets.push(asset);
  });

  if (!text.trim() && !thinking.trim() && assets.length === 0) return null;

  const model =
    asString(response.model) ||
    asString(response.modelName) ||
    asString(response.modelSlug) ||
    modelFallback ||
    "";
  const createdAt = toMillis(
    response.createTime ??
      response.create_time ??
      response.createdAt ??
      response.createTimeMs ??
      response.timestamp,
    0,
  );

  return makeMessage({
    id,
    parent: parent || null,
    role,
    content: text.trim(),
    thinking: thinking.trim() || null,
    model: model || null,
    createdAt,
    assets: dedupeAssets(assets),
  });
}

function extractPrompt(requestBody?: string | null): string {
  if (!requestBody) return "";
  const trimmed = requestBody.trim();
  if (!trimmed) return "";
  const parsed = tryParseJson(trimmed);
  if (parsed === undefined) return "";
  if (isRecord(parsed)) {
    const direct =
      asString(parsed.message) ||
      asString(parsed.text) ||
      asString(parsed.prompt) ||
      asString(parsed.query);
    if (direct.trim()) return direct.trim().slice(0, 20_000);
    const messages = asArray(parsed.messages);
    for (let index = messages.length - 1; index >= 0; index -= 1) {
      const entry = messages[index];
      if (!isRecord(entry)) continue;
      if (asString(entry.role).toLowerCase() === "user") {
        const content = asString(entry.content) || textFromValue(entry.content);
        if (content.trim()) return content.trim().slice(0, 20_000);
      }
    }
  }
  return "";
}

export function normalizeConversation(
  raw: unknown,
  requestBody?: string | null,
  fallbackId?: string,
): IngestConversationPayload | null {
  if (!isRecord(raw)) return null;

  const conversation = isRecord(raw.conversation)
    ? raw.conversation
    : isRecord(raw.conversationResponse)
      ? raw.conversationResponse
      : {};

  const rawResponses: unknown[] = [...asArray(raw.responses), ...asArray(raw.responseNodes)];
  if (isRecord(raw.response)) rawResponses.push(raw.response);

  const conversationId =
    asString(conversation.conversationId) ||
    asString(conversation.id) ||
    asString(raw.conversationId) ||
    asString(raw.id) ||
    asString(fallbackId);
  if (!conversationId) return null;

  const modelFallback =
    asString(conversation.model) ||
    asString(conversation.modelName) ||
    asString(raw.model) ||
    "";
  const messages: IngestMessage[] = [];
  const seenIds = new Set<string>();
  rawResponses.forEach((entry, index) => {
    const message = responseToMessage(entry, index, modelFallback || undefined);
    if (!message) return;
    if (seenIds.has(message.external_message_id)) return;
    seenIds.add(message.external_message_id);
    messages.push(message);
  });
  if (messages.length === 0) return null;

  const prompt = extractPrompt(requestBody);
  if (prompt) {
    const alreadyCaptured = messages.some(
      (message) =>
        message.role === "user" &&
        (message.content_markdown.trim() === prompt ||
          message.content_markdown.trim().includes(prompt.slice(0, 80))),
    );
    if (!alreadyCaptured) {
      const knownTimes = messages
        .map((message) => message.created_at)
        .filter((time) => time > 0);
      const userTime =
        knownTimes.length > 0 ? Math.max(0, Math.min(...knownTimes) - 1) : 0;
      const userId = `prompt-${hashString(`${conversationId}:${prompt}`)}`;
      for (const message of messages) {
        if (message.role === "assistant" && !message.external_parent_id) {
          message.external_parent_id = userId;
        }
      }
      messages.push(
        makeMessage({
          id: userId,
          parent: null,
          role: "user",
          content: prompt,
          createdAt: userTime,
        }),
      );
    }
  }

  messages.sort(
    (left, right) =>
      left.created_at - right.created_at ||
      left.external_message_id.localeCompare(right.external_message_id),
  );

  const title = asString(conversation.title) || asString(raw.title);
  const createdAt = toMillis(
    conversation.createTime ?? conversation.createdAt ?? raw.createTime ?? raw.createdAt,
    0,
  );
  const updatedAt = toMillis(
    conversation.modifyTime ??
      conversation.updatedAt ??
      raw.modifyTime ??
      raw.updatedAt,
    0,
  );

  return finalizePayload({
    platform: "grok",
    externalId: conversationId,
    title,
    modelSlug: modelFallback || null,
    createdAt,
    updatedAt,
    messages,
    metadata: {
      capturedVia: "browser_extension",
      source: "network",
    },
  });
}

function mergeStreamResponse(
  existing: Record<string, unknown>,
  incoming: Record<string, unknown>,
): Record<string, unknown> {
  const merged: Record<string, unknown> = { ...existing, ...incoming };
  const oldMessage = asString(existing.message);
  const newMessage = asString(incoming.message);
  if (oldMessage && newMessage && oldMessage !== newMessage) {
    if (newMessage.startsWith(oldMessage)) {
      merged.message = newMessage;
    } else if (oldMessage.startsWith(newMessage)) {
      merged.message = oldMessage;
    } else {
      merged.message = oldMessage + newMessage;
    }
  }
  const oldThinking = asString(existing.thinkingTrace);
  const newThinking = asString(incoming.thinkingTrace);
  if (oldThinking && newThinking && oldThinking !== newThinking) {
    merged.thinkingTrace = newThinking.startsWith(oldThinking)
      ? newThinking
      : oldThinking + newThinking;
  }
  return merged;
}

function parseStreamingLines(bodyText: string): Record<string, unknown>[] {
  const responses = new Map<string, Record<string, unknown>>();
  let conversation: Record<string, unknown> = {};
  let doc: Record<string, unknown> = {};
  let tokenBuf = "";
  let thinkingBuf = "";
  let activeResponseId = "";
  let lastModelId = "";
  const generatedImages: string[] = [];

  const addResponse = (candidate: unknown): void => {
    if (!isRecord(candidate)) return;
    const response = isRecord(candidate.response) ? candidate.response : candidate;
    const id =
      asString(response.responseId) || asString(response.id) || asString(response.uuid);
    if (!id) return;
    const existing = responses.get(id);
    responses.set(id, existing ? mergeStreamResponse(existing, response) : response);
  };

  const absorb = (parsed: unknown): void => {
    if (!isRecord(parsed)) return;
    if (isRecord(parsed.conversation)) conversation = { ...conversation, ...parsed.conversation };
    if (isRecord(parsed.conversationResponse)) {
      conversation = { ...conversation, ...parsed.conversationResponse };
    }
    if (asString(parsed.conversationId)) {
      conversation = { ...conversation, conversationId: parsed.conversationId };
    }
    if (asString(parsed.title) && !asString(conversation.title)) {
      conversation = { ...conversation, title: parsed.title };
    }
    // X.com GraphQL GrokConversationItemsByRestId shape.
    const gqlItems =
      (isRecord(parsed.data) && isRecord(parsed.data.grok_conversation_items_by_rest_id)
        ? asArray(parsed.data.grok_conversation_items_by_rest_id.items)
        : null) ??
      (isRecord(parsed.data) && isRecord(parsed.data.grokConversationItemsByRestId)
        ? asArray(parsed.data.grokConversationItemsByRestId.items)
        : null);
    if (gqlItems) {
      for (const item of gqlItems) addResponse(item);
    }

    if (isRecord(parsed.result)) {
      if (isRecord(parsed.result.conversation)) {
        conversation = { ...conversation, ...parsed.result.conversation };
      }
      if (isRecord(parsed.result.response)) {
        const res = parsed.result.response;
        if (asString(res.responseId)) activeResponseId = asString(res.responseId);
        if (asString(res.model)) lastModelId = asString(res.model);
        if (typeof res.token === "string") {
          if (res.isThinking === true) thinkingBuf += res.token;
          else tokenBuf += res.token;
        }
        if (isRecord(res.userResponse)) addResponse(res.userResponse);
        if (isRecord(res.modelResponse)) addResponse(res.modelResponse);
        if (isRecord(res.modelResponse) && Array.isArray(res.modelResponse.generatedImageUrls)) {
          for (const u of res.modelResponse.generatedImageUrls) {
            if (typeof u === "string") generatedImages.push(u);
          }
        }
        if (Array.isArray(res.generatedImageUrls)) {
          for (const u of res.generatedImageUrls) {
            if (typeof u === "string") generatedImages.push(u);
          }
        }
        addResponse(res);
      }
      if (Array.isArray(parsed.result.responses)) {
        for (const item of parsed.result.responses) addResponse(item);
      }
    }
    if (isRecord(parsed.response)) {
      if (typeof parsed.response.token === "string") {
        if (parsed.response.isThinking === true) thinkingBuf += parsed.response.token;
        else tokenBuf += parsed.response.token;
      }
      if (isRecord(parsed.response.userResponse)) addResponse(parsed.response.userResponse);
      if (isRecord(parsed.response.modelResponse)) addResponse(parsed.response.modelResponse);
      addResponse(parsed.response);
    }
    if (Array.isArray(parsed.responses)) {
      for (const item of parsed.responses) addResponse(item);
    }
    if (asString(parsed.responseId)) addResponse(parsed);
    if (asString(parsed.conversationId)) {
      doc = { ...doc, conversationId: asString(parsed.conversationId) };
    }
  };

  const whole = tryParseJson(bodyText.trim());
  if (whole !== undefined) {
    absorb(whole);
  } else {
    for (const rawLine of bodyText.split(/\r?\n/)) {
      let line = rawLine.trim();
      if (!line) continue;
      if (line.startsWith("data:")) line = line.slice(5).trim();
      if (!line || line === "[DONE]" || !line.startsWith("{")) continue;
      const parsed = tryParseJson(line);
      if (parsed !== undefined) absorb(parsed);
    }
  }

  // Synthesize or enrich the streamed assistant response from accumulated token deltas.
  if (tokenBuf.trim() || thinkingBuf.trim() || generatedImages.length > 0) {
    const targetId = activeResponseId || "grok-stream-response";
    const existing = responses.get(targetId) ?? { responseId: targetId, sender: "assistant" };
    if (!asString(existing.message) && tokenBuf.trim()) existing.message = tokenBuf.trim();
    if (!asString(existing.thinking) && !asString(existing.thinkingTrace) && thinkingBuf.trim()) {
      existing.thinking = thinkingBuf.trim();
    }
    if (lastModelId && !asString(existing.model)) existing.model = lastModelId;
    if (generatedImages.length > 0 && !Array.isArray(existing.generatedImageUrls)) {
      existing.generatedImageUrls = generatedImages;
    }
    if (!asString(existing.sender)) existing.sender = "assistant";
    responses.set(targetId, existing);
  }

  if (responses.size === 0 && Object.keys(conversation).length === 0) return [];
  return [
    {
      ...doc,
      conversation,
      responses: Array.from(responses.values()),
    },
  ];
}

function grokRoleFor(node: Element, index: number): "user" | "assistant" {
  const marker = [
    node.getAttribute("data-testid") ?? "",
    node.getAttribute("data-role") ?? "",
    node.getAttribute("aria-label") ?? "",
    typeof node.className === "string" ? node.className : "",
  ]
    .join(" ")
    .toLowerCase();
  if (/\b(user|human)\b|user-message|user-bubble/.test(marker)) return "user";
  if (/\b(assistant|grok|bot|model)\b|assistant-message|response-bubble/.test(marker)) {
    return "assistant";
  }
  const descendantMarker = Array.from(node.querySelectorAll("[data-testid], [data-role]"))
    .map((child) => `${child.getAttribute("data-testid") ?? ""} ${child.getAttribute("data-role") ?? ""}`)
    .join(" ")
    .toLowerCase();
  if (/user|human/.test(descendantMarker)) return "user";
  if (/assistant|grok|bot|model/.test(descendantMarker)) return "assistant";
  return index % 2 === 0 ? "user" : "assistant";
}

function captureFromDom(doc: Document, location: Location): IngestConversationPayload | null {
  if (
    (location.hostname === "x.com" || location.hostname === "twitter.com") &&
    !location.pathname.startsWith("/i/grok")
  ) {
    return null;
  }
  let nodes = queryTopLevel(
    doc,
    '[data-testid="message-bubble"], [data-testid*="message-bubble"], .message-bubble',
  );
  if (nodes.length === 0) {
    nodes = queryTopLevel(
      doc,
      'main [data-testid*="message"], main article, main [role="article"]',
    );
  }
  if (nodes.length === 0) return null;

  const capturedAt = Date.now();
  const messages: IngestMessage[] = [];
  let parent: string | null = null;
  let index = 0;

  for (const node of nodes) {
    if (messages.length >= 500) break;
    const role = grokRoleFor(node, index);
    const contentRoot =
      node.querySelector(
        ".markdown, .prose, [class*='prose'], .whitespace-pre-wrap, .message-content",
      ) ?? node;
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

  const pathMatch = location.pathname.match(/(?:c|chat|conversations?)\/([^/?#]+)/);
  const externalId = pathMatch
    ? pathMatch[1]
    : domConversationId(location, doc.title || "grok");
  const title = sanitizeDocumentTitle(doc.title, [/\s*[-|·]\s*(Grok|xAI|X)\s*$/i]);

  return finalizePayload({
    platform: "grok",
    externalId,
    title: title && !/^(grok|x|home)$/i.test(title) ? title : "",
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

export async function fetchGrokConversationByUrl(
  rawUrl: string,
): Promise<IngestConversationPayload | null> {
  let url: URL;
  try {
    url = new URL(rawUrl);
  } catch {
    return null;
  }
  if (url.hostname.includes("x.com") || url.hostname.includes("twitter.com")) {
    return null;
  }
  const match = url.pathname.match(/\/(?:c|chat|conversations?)\/([^/?#]+)/);
  const conversationId = match?.[1];
  if (!conversationId) return null;

  try {
    const nodesRes = await fetch(
      `${url.origin}/rest/app-chat/conversations/${encodeURIComponent(conversationId)}/response-node?includeThreads=true`,
      { credentials: "include", headers: { accept: "application/json" } },
    );
    if (!nodesRes.ok) return null;
    const nodesData: unknown = await nodesRes.json();
    const responseNodes = isRecord(nodesData) ? asArray(nodesData.responseNodes) : [];
    const responseIds = responseNodes
      .map((node) => (isRecord(node) ? asString(node.responseId) : ""))
      .filter(Boolean);
    if (responseIds.length === 0) return null;

    const loadRes = await fetch(
      `${url.origin}/rest/app-chat/conversations/${encodeURIComponent(conversationId)}/load-responses`,
      {
        method: "POST",
        credentials: "include",
        headers: {
          accept: "application/json",
          "content-type": "application/json",
        },
        body: JSON.stringify({ responseIds }),
      },
    );
    if (!loadRes.ok) return null;
    const loaded: unknown = await loadRes.json();
    const payload = normalizeConversation(loaded, null, conversationId);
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

export const grokAdapter: Adapter = {
  platform: "grok",
  matchesNetwork(url, method) {
    const upper = method.toUpperCase();
    if (upper !== "GET" && upper !== "POST") return false;
    return (
      /^\/rest\/app-chat\/conversations(?:\/|$)/.test(url.pathname) ||
      /\/grok\/add_response\.json$/i.test(url.pathname) ||
      /\/grok\/conversation/i.test(url.pathname) ||
      /GrokConversation/i.test(url.pathname)
    );
  },
  parseNetwork(url, bodyText, _contentType, requestBody) {
    let fallbackId: string | undefined;
    const match = url.pathname.match(/\/conversations\/([^/?#]+)/);
    if (match && match[1] !== "new") fallbackId = match[1];
    if (!fallbackId) {
      const queryId = url.searchParams.get("conversationId");
      if (queryId) fallbackId = queryId;
    }
    if (!fallbackId) {
      fallbackId = `web-grok-${hashString(
        `${url.pathname}:${bodyText.slice(0, 1024)}:${requestBody?.slice(0, 256) ?? ""}`,
      )}`;
    }

    try {
      const candidates = parseStreamingLines(bodyText);
      const payloads: IngestConversationPayload[] = [];
      for (const candidate of candidates) {
        const payload = normalizeConversation(candidate, requestBody, fallbackId);
        if (payload) payloads.push(payload);
      }
      return payloads;
    } catch {
      return [];
    }
  },
  captureFromDom,
  fetchConversationByUrl: fetchGrokConversationByUrl,
};
