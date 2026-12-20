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

function resolveClaudeUrl(raw: unknown): string | undefined {
  const direct = httpUrl(raw);
  if (direct) return direct;
  const text = asString(raw).trim();
  if (text.startsWith("/")) {
    return `https://claude.ai${text}`;
  }
  return undefined;
}

function attachmentAsset(
  raw: unknown,
  messageId: string,
  index: number,
): IngestAssetRef | null {
  if (!isRecord(raw)) return null;
  const nested = isRecord(raw.preview_asset)
    ? raw.preview_asset
    : isRecord(raw.document_asset)
      ? raw.document_asset
      : raw;
  const name =
    asString(raw.file_name) ||
    asString(raw.filename) ||
    asString(raw.name) ||
    asString(nested.file_name) ||
    undefined;
  const rawMime =
    asString(raw.file_type) ||
    asString(raw.mime_type) ||
    asString(raw.mimeType) ||
    asString(raw.content_type) ||
    asString(nested.file_type) ||
    asString(raw.file_kind);
  let mime = rawMime.includes("/")
    ? rawMime
    : rawMime === "image"
      ? "image/png"
      : name
        ? mimeFromFilename(name)
        : rawMime
          ? mimeFromExtension(rawMime)
          : "application/octet-stream";
  const url =
    resolveClaudeUrl(nested.url) ??
    resolveClaudeUrl(raw.url) ??
    resolveClaudeUrl(raw.source_url) ??
    resolveClaudeUrl(raw.download_url) ??
    resolveClaudeUrl(raw.preview_url);
  const extracted =
    typeof raw.extracted_content === "string" && raw.extracted_content.trim().length > 0
      ? raw.extracted_content
      : undefined;
  let filename = name;
  let inlineText = extracted;
  if (extracted && !url && !mime.startsWith("image/") && !mime.startsWith("text/")) {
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

function artifactMimeFromType(type: string, language?: string): string {
  const normalized = type.toLowerCase();
  if (normalized.includes("html")) return "text/html";
  if (normalized.includes("svg")) return "image/svg+xml";
  if (normalized.includes("markdown")) return "text/markdown";
  if (normalized.includes("react") || language === "tsx") return "text/plain";
  return "text/plain";
}

function extractInlineArtifacts(text: string, messageId: string): IngestAssetRef[] {
  const assets: IngestAssetRef[] = [];
  const regex = /<antArtifact\b([^>]*)>([\s\S]*?)<\/antArtifact>/gi;
  let match: RegExpExecArray | null;
  let index = 0;
  while ((match = regex.exec(text)) !== null) {
    const attrs = match[1] ?? "";
    const body = match[2] ?? "";
    if (!body.trim()) continue;
    const titleMatch = attrs.match(/\btitle="([^"]+)"/i);
    const idMatch = attrs.match(/\bidentifier="([^"]+)"/i);
    const typeMatch = attrs.match(/\btype="([^"]+)"/i);
    const langMatch = attrs.match(/\blanguage="([^"]+)"/i);
    const title = titleMatch?.[1]?.trim() || `artifact-${index + 1}`;
    const mime = artifactMimeFromType(typeMatch?.[1] ?? "", langMatch?.[1]);
    const ext = mime === "text/html" ? ".html" : mime === "image/svg+xml" ? ".svg" : mime === "text/markdown" ? ".md" : ".txt";
    const asset = makeAssetRef({
      externalId: idMatch?.[1] || `${messageId}-artifact-${index}`,
      mimeType: mime,
      filename: title.includes(".") ? title : `${title}${ext}`,
      inlineText: body,
      assetType: "code_artifact",
    });
    if (asset) assets.push(asset);
    index += 1;
  }
  return assets;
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
      const name = asString(block.name) || "tool";
      const input = isRecord(block.input) ? block.input : null;
      if (
        name === "artifacts" &&
        input &&
        typeof input.content === "string" &&
        input.content.trim()
      ) {
        const title = asString(input.title) || `artifact-${blockIndex + 1}`;
        const mime = artifactMimeFromType(asString(input.type), asString(input.language));
        const ext = mime === "text/html" ? ".html" : mime === "image/svg+xml" ? ".svg" : mime === "text/markdown" ? ".md" : ".txt";
        const artifact = makeAssetRef({
          externalId: asString(input.id) || `${id}-artifact-${blockIndex}`,
          mimeType: mime,
          filename: title.includes(".") ? title : `${title}${ext}`,
          inlineText: input.content,
          assetType: "code_artifact",
        });
        if (artifact) assets.push(artifact);
        textParts.push(`**Artifact:** ${title}`);
      } else {
        textParts.push(renderToolBlock(name, block.input));
      }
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

  if (text.includes("<antArtifact")) {
    assets.push(...extractInlineArtifacts(text, id));
  }

  const thinking = thinkingParts.join("\n\n").trim();
  if (!text && !thinking && assets.length === 0) return null;

  const attachments = asArray(raw.attachments);
  attachments.forEach((attachment, attachmentIndex) => {
    const asset = attachmentAsset(attachment, id, attachmentIndex);
    if (asset) assets.push(asset);
  });
  const files = asArray(raw.files);
  files.forEach((file, fileIndex) => {
    const asset = attachmentAsset(file, id, attachments.length + fileIndex);
    if (asset) assets.push(asset);
  });
  const filesV2 = asArray(raw.files_v2);
  filesV2.forEach((file, fileIndex) => {
    const asset = attachmentAsset(file, id, attachments.length + files.length + fileIndex);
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
    replaceMessages: true,
    messages,
    metadata: {
      capturedVia: "browser_extension",
      source: "network",
    },
  });
}

function parseCompletionStream(
  url: URL,
  bodyText: string,
  requestBody?: string | null,
): IngestConversationPayload | null {
  const pathMatch = url.pathname.match(/\/chat_conversations\/([^/?#]+)\/completion/);
  if (!pathMatch?.[1]) return null;
  const conversationId = pathMatch[1];

  let prompt = "";
  let parentMessageUuid: string | null = null;
  let modelSlug: string | null = null;
  if (requestBody) {
    try {
      const req = JSON.parse(requestBody) as unknown;
      if (isRecord(req)) {
        prompt = asString(req.prompt).trim();
        parentMessageUuid = asString(req.parent_message_uuid) || null;
        modelSlug = asString(req.model) || null;
      }
    } catch {
      // Ignore non-JSON request bodies.
    }
  }

  let answer = "";
  let thinking = "";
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
    if (typeof parsed.completion === "string") {
      answer += parsed.completion;
    }
    if (isRecord(parsed.delta)) {
      const deltaType = asString(parsed.delta.type);
      if (deltaType === "text_delta" && typeof parsed.delta.text === "string") {
        answer += parsed.delta.text;
      } else if (deltaType === "thinking_delta" && typeof parsed.delta.thinking === "string") {
        thinking += parsed.delta.thinking;
      }
    }
    if (isRecord(parsed.message) && asString(parsed.message.model)) {
      modelSlug = asString(parsed.message.model);
    }
  }

  if (!prompt && !answer.trim() && !thinking.trim()) return null;

  const now = Date.now();
  const messages: IngestMessage[] = [];
  let prevParent = parentMessageUuid;
  if (prompt) {
    const userId = `prompt-${hashString(`${conversationId}:${prompt}`)}`;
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
  if (answer.trim() || thinking.trim()) {
    const assistantId = `response-${hashString(`${conversationId}:${prompt}:${answer.slice(0, 64)}`)}`;
    const assets = answer.includes("<antArtifact")
      ? extractInlineArtifacts(answer, assistantId)
      : [];
    messages.push(
      makeMessage({
        id: assistantId,
        parent: prevParent,
        role: "assistant",
        content: answer.trim(),
        thinking: thinking.trim() || null,
        model: modelSlug,
        createdAt: now + 1,
        assets,
      }),
    );
  }

  return finalizePayload({
    platform: "claude",
    externalId: conversationId,
    title: "",
    modelSlug,
    createdAt: now,
    updatedAt: now + 1,
    messages,
    metadata: {
      capturedVia: "browser_extension",
      source: "stream",
    },
  });
}

let cachedClaudeOrgIds: { ids: string[]; at: number } | null = null;

async function fetchClaudeOrgIds(origin: string): Promise<string[]> {
  if (cachedClaudeOrgIds && Date.now() - cachedClaudeOrgIds.at < 5 * 60 * 1000) {
    return cachedClaudeOrgIds.ids;
  }
  try {
    const res = await fetch(`${origin}/api/organizations`, {
      credentials: "include",
      headers: { accept: "application/json" },
    });
    if (!res.ok) return [];
    const data: unknown = await res.json();
    if (!Array.isArray(data)) return [];
    const ids = data
      .map((item) =>
        isRecord(item)
          ? asString(item.uuid) || asString(item.id)
          : "",
      )
      .filter(Boolean);
    if (ids.length > 0) cachedClaudeOrgIds = { ids, at: Date.now() };
    return ids;
  } catch {
    return [];
  }
}

export async function fetchClaudeConversationByUrl(
  rawUrl: string,
): Promise<IngestConversationPayload | null> {
  let url: URL;
  try {
    url = new URL(rawUrl);
  } catch {
    return null;
  }
  const match = url.pathname.match(/\/chat\/([^/?#]+)/);
  if (!match?.[1]) return null;
  const orgIds = await fetchClaudeOrgIds(url.origin);
  for (const orgId of orgIds) {
    try {
      const res = await fetch(
        `${url.origin}/api/organizations/${encodeURIComponent(orgId)}/chat_conversations/${encodeURIComponent(match[1])}?tree=True&rendering_mode=messages&render_all_tools=true`,
        {
          credentials: "include",
          headers: { accept: "application/json" },
        },
      );
      if (!res.ok) continue;
      const data: unknown = await res.json();
      const payload = normalizeConversation(data);
      if (payload) {
        if (payload.metadata && typeof payload.metadata === "object") {
          (payload.metadata as Record<string, unknown>).source = "history_api";
        }
        return payload;
      }
    } catch {
      continue;
    }
  }
  return null;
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
    const upper = method.toUpperCase();
    if (upper === "GET") {
      return /^\/api\/organizations\/[^/]+\/chat_conversations\/[^/]+\/?$/.test(
        url.pathname,
      );
    }
    if (upper === "POST") {
      return /^\/api\/organizations\/[^/]+\/chat_conversations\/[^/]+\/completion\/?$/.test(
        url.pathname,
      );
    }
    return false;
  },
  parseNetwork(url, bodyText, contentType, requestBody) {
    if (
      /event-stream/i.test(contentType) ||
      bodyText.trimStart().startsWith("event:") ||
      bodyText.trimStart().startsWith("data:")
    ) {
      const payload = parseCompletionStream(url, bodyText, requestBody);
      return payload ? [payload] : [];
    }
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
  fetchConversationByUrl: fetchClaudeConversationByUrl,
};
