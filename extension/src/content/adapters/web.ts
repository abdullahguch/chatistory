import type {
  AssetType,
  IngestAssetRef,
  IngestConversationPayload,
  IngestMessage,
  MessageRole,
  Platform,
} from "@chatistory/shared";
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
  mimeFromUrl,
  queryTopLevel,
  renderToolBlock,
  sanitizeDocumentTitle,
  textFromValue,
  timestampFromElement,
} from "./util";

const PARENT_KEYS = [
  "parentId",
  "parent_id",
  "parentMessageId",
  "parent_message_id",
  "parentResponseId",
  "parent_response_id",
  "parentUuid",
  "parent_uuid",
  "replyToId",
  "reply_to_id",
  "inReplyTo",
  "in_reply_to",
];

const ID_KEYS = [
  "id",
  "messageId",
  "message_id",
  "responseId",
  "response_id",
  "fid",
  "uuid",
  "messageUuid",
  "message_uuid",
];

const TIMESTAMP_KEYS = [
  "created_at",
  "createdAt",
  "createTime",
  "create_time",
  "creationTime",
  "timestamp",
  "inserted_at",
  "insertedAt",
  "time",
  "date",
];

const MODEL_KEYS = [
  "model",
  "model_slug",
  "modelSlug",
  "modelName",
  "model_name",
  "model_id",
  "modelId",
];

function scalarId(value: unknown): string {
  if (typeof value === "string") return value.trim();
  if (typeof value === "number" && Number.isFinite(value)) return String(value);
  return "";
}

/**
 * Web chats mix epoch seconds, milliseconds, microseconds (Poe) and ISO
 * strings. Normalize all of them to Unix epoch milliseconds.
 */
export function toEpochMillis(value: unknown, fallback = 0): number {
  let millis = fallback;
  if (typeof value === "number" && Number.isFinite(value)) {
    millis =
      value > 1e14
        ? value / 1000 // microseconds
        : value > 1e12
          ? value
          : value * 1000;
  } else if (typeof value === "string" && value.trim() !== "") {
    const numeric = Number(value);
    if (Number.isFinite(numeric)) {
      millis =
        numeric > 1e14
          ? numeric / 1000
          : numeric > 1e12
            ? numeric
            : numeric * 1000;
    } else {
      // Prisma-style `2025-06-27 10:00:00.000 +00:00` is not parseable as-is.
      const normalized = value
        .trim()
        .replace(/^(\d{4}-\d{2}-\d{2}) /, "$1T")
        .replace(/ ([+-]\d{2}:?\d{2})$/, "$1");
      const parsed = Date.parse(normalized);
      if (Number.isFinite(parsed)) millis = parsed;
    }
  }
  if (!Number.isFinite(millis)) return 0;
  return Math.max(0, Math.round(millis));
}

function firstTimestamp(entry: Record<string, unknown>, fallback: number): number {
  for (const key of TIMESTAMP_KEYS) {
    if (entry[key] !== undefined && entry[key] !== null) {
      const millis = toEpochMillis(entry[key], 0);
      if (millis > 0) return millis;
    }
  }
  return fallback;
}

function textOf(value: unknown): string {
  if (typeof value === "string") return value;
  if (Array.isArray(value)) {
    return value.map((item) => textOf(item)).filter(Boolean).join("\n\n");
  }
  if (isRecord(value)) {
    if (typeof value.value === "string") return value.value;
    if (typeof value.text === "string") return value.text;
    if (typeof value.content === "string") return value.content;
    if (typeof value.markdown === "string") return value.markdown;
    if (Array.isArray(value.text)) return textOf(value.text);
    if (Array.isArray(value.content)) return textOf(value.content);
    if (Array.isArray(value.parts)) return textOf(value.parts);
    if (Array.isArray(value.blocks)) return textOf(value.blocks);
  }
  return "";
}

function blockText(block: Record<string, unknown>): string {
  return (
    asString(block.text) ||
    textOf(block.text) ||
    asString(block.content) ||
    textOf(block.content) ||
    asString(block.value) ||
    asString(block.markdown) ||
    asString(block.delta)
  );
}

function blockUrl(block: Record<string, unknown>): string | undefined {
  const candidates: unknown[] = [
    block.url,
    block.src,
    block.href,
    block.link,
    block.image_url,
    block.imageUrl,
    block.file_url,
    block.fileUrl,
    block.download_url,
    block.downloadUrl,
    block.source_url,
    block.sourceUrl,
    block.content,
  ];
  if (isRecord(block.image_url)) candidates.push(block.image_url.url);
  if (isRecord(block.imageUrl)) candidates.push(block.imageUrl.url);
  if (isRecord(block.file)) {
    candidates.push(
      block.file.url,
      block.file.src,
      block.file.file_url,
      block.file.download_url,
      block.file.content,
    );
  }
  if (isRecord(block.asset)) candidates.push(block.asset.url, block.asset.src);
  for (const candidate of candidates) {
    const url = httpUrl(candidate);
    if (url) return url;
  }
  return undefined;
}

function blockMime(block: Record<string, unknown>): string {
  const record = isRecord(block.file) ? block.file : block;
  const raw =
    asString(record.mime_type) ||
    asString(record.mimeType) ||
    asString(record.content_type) ||
    asString(record.contentType) ||
    asString(block.mime_type) ||
    asString(block.mimeType);
  if (raw.includes("/")) return raw;
  const fileType =
    asString(record.fileType) ||
    asString(record.file_type) ||
    asString(block.fileType) ||
    asString(block.file_type);
  if (fileType.includes("/")) return fileType;
  const kind = asString(block.type).toLowerCase();
  if (fileType.toLowerCase().includes("image") || kind.includes("image")) {
    return "image/png";
  }
  return "";
}

function blockAsset(
  block: Record<string, unknown>,
  messageId: string,
  index: number,
): IngestAssetRef | null {
  const record = isRecord(block.file)
    ? block.file
    : isRecord(block.asset)
      ? block.asset
      : block;
  const url = blockUrl(block);
  const name =
    asString(record.filename) ||
    asString(record.file_name) ||
    asString(record.fileName) ||
    asString(record.name) ||
    asString(record.title) ||
    asString(block.name) ||
    (url ? filenameFromUrl(url) : "");
  const mime =
    blockMime(block) ||
    (url ? mimeFromUrl(url, "application/octet-stream") : "") ||
    (name ? mimeFromFilename(name) : "") ||
    "application/octet-stream";
  const externalId =
    scalarId(record.id) ||
    scalarId(record.file_id) ||
    scalarId(record.fileId) ||
    scalarId(block.id) ||
    `${messageId}-asset-${index}`;
  if (!url && !name && !scalarId(record.id) && !scalarId(block.id)) return null;

  const assetType: AssetType =
    mime.startsWith("image/")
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
    externalId,
    url,
    mimeType: mime,
    filename: name || `attachment-${index + 1}`,
    assetType,
  });
}

export interface RenderedContent {
  text: string;
  thinking: string | null;
  assets: IngestAssetRef[];
}

/**
 * Render provider content (string, block array, AI-SDK parts or a nested
 * `{ text: { value } }` object) into Markdown plus media references.
 */
export function renderContent(value: unknown, messageId: string): RenderedContent {
  const textParts: string[] = [];
  const thinkingParts: string[] = [];
  const seenText = new Set<string>();
  const seenThinking = new Set<string>();
  const assets: IngestAssetRef[] = [];
  let assetIndex = 0;

  const addAsset = (asset: IngestAssetRef | null): void => {
    if (!asset) return;
    assets.push(asset);
    assetIndex += 1;
  };

  const pushText = (text: string): void => {
    const trimmed = text.trim();
    if (!trimmed || seenText.has(trimmed)) return;
    seenText.add(trimmed);
    textParts.push(text);
  };

  const pushThinking = (text: string): void => {
    const trimmed = text.trim();
    if (!trimmed || seenThinking.has(trimmed)) return;
    seenThinking.add(trimmed);
    thinkingParts.push(text);
  };

  const visit = (input: unknown): void => {
    if (input === null || input === undefined) return;
    if (typeof input === "string") {
      pushText(input);
      return;
    }
    if (Array.isArray(input)) {
      for (const item of input) visit(item);
      return;
    }
    if (!isRecord(input)) return;

    const kind = (
      asString(input.type) ||
      asString(input.phase) ||
      asString(input.role)
    ).toLowerCase();

    // Wrappers such as `{ content: [...] }` or `{ parts: [...] }` without a type.
    if (!kind) {
      if (Array.isArray(input.parts)) {
        visit(input.parts);
        return;
      }
      if (Array.isArray(input.blocks)) {
        visit(input.blocks);
        return;
      }
      if (Array.isArray(input.content)) {
        visit(input.content);
        return;
      }
      if (Array.isArray(input.content_list)) {
        visit(input.content_list);
        return;
      }
      const text = blockText(input);
      pushText(text);
      const url = blockUrl(input);
      if (url) {
        addAsset(
          blockAsset(
            { ...input, type: input.image_url || input.imageUrl ? "image" : "file" },
            messageId,
            assetIndex,
          ),
        );
      }
      return;
    }

    if (kind.includes("think") || kind.includes("reason")) {
      const text = blockText(input);
      pushThinking(text);
      return;
    }

    if (kind.includes("tool") || kind.includes("function")) {
      if (kind.includes("result")) {
        const result = input.content ?? input.result ?? input.output;
        let serialized: string;
        try {
          serialized = JSON.stringify(result ?? {}, null, 2);
        } catch {
          serialized = String(result);
        }
        pushText(`**Tool result**\n\n\`\`\`json\n${serialized}\n\`\`\``);
        return;
      }
      const name =
        asString(input.name) ||
        asString(input.toolName) ||
        asString(input.tool_name) ||
        (isRecord(input.function) ? asString(input.function.name) : "") ||
        "tool";
      const payload = input.input ?? input.parameters ?? input.args ?? input.arguments;
      pushText(renderToolBlock(name, payload));
      return;
    }

    if (kind === "code" || kind === "code_block" || kind === "codeblock") {
      const code = blockText(input);
      if (!code.trim()) return;
      const language =
        asString(input.language) || asString(input.lang) || asString(input.languageId);
      pushText(`\`\`\`${language}\n${code}\n\`\`\``);
      return;
    }

    if (kind === "citation" || kind === "source" || kind === "reference") {
      const url = blockUrl(input);
      const title = asString(input.title) || asString(input.name) || url;
      if (title && url) pushText(`- [${title}](${url})`);
      return;
    }

    // `content_list` image generation entries: `{ phase: "image_gen", content: "https://…" }`.
    if (kind.includes("image_gen") || kind.includes("imagegen")) {
      const url = blockUrl(input);
      if (url) {
        addAsset(
          makeAssetRef({
            externalId: `${messageId}-image-${assetIndex}`,
            url,
            mimeType: mimeFromUrl(url, "image/png"),
            filename: filenameFromUrl(url) ?? `image-${assetIndex + 1}.png`,
            assetType: "image",
          }),
        );
        return;
      }
    }

    if (
      kind.includes("image") ||
      kind.includes("audio") ||
      kind.includes("video") ||
      kind.includes("file") ||
      kind.includes("attachment") ||
      kind.includes("document") ||
      kind.includes("media") ||
      kind === "asset" ||
      kind === "input_file"
    ) {
      addAsset(blockAsset(input, messageId, assetIndex));
      return;
    }

    const text = blockText(input);
    if (text.trim()) {
      pushText(text);
      return;
    }
    const url = blockUrl(input);
    if (url) addAsset(blockAsset(input, messageId, assetIndex));
  };

  visit(value);

  return {
    text: textParts.join("\n\n").trim(),
    thinking: thinkingParts.length > 0 ? thinkingParts.join("\n\n").trim() : null,
    assets: dedupeAssets(assets),
  };
}

interface Entry {
  key?: string;
  value: unknown;
}

function entryList(value: unknown, depth = 0): Entry[] {
  if (depth > 6 || value === null || value === undefined) return [];
  if (Array.isArray(value)) return value.map((item) => ({ value: item }));
  if (!isRecord(value)) return [];

  for (const key of ["edges", "nodes", "items", "messages", "messageList", "chat_messages"]) {
    if (Array.isArray(value[key])) {
      return (value[key] as unknown[]).map((item) => ({ value: item }));
    }
  }
  if (isRecord(value.messages)) {
    return Object.entries(value.messages).map(([key, item]) => ({
      key,
      value: item,
    }));
  }

  const entries = Object.entries(value);
  if (entries.length === 0) return [];
  const looksLikeMap = entries.every(
    ([, item]) => isRecord(item) || Array.isArray(item),
  );
  if (looksLikeMap && depth === 0) {
    return entries.map(([key, item]) => ({ key, value: item }));
  }
  return [{ value }];
}

function unwrapEntry(value: unknown): Record<string, unknown> | null {
  if (!isRecord(value)) return null;
  for (const key of ["node", "message", "data", "item"]) {
    const nested = value[key];
    if (
      isRecord(nested) &&
      (nested.role !== undefined ||
        nested.author !== undefined ||
        nested.content !== undefined ||
        nested.text !== undefined ||
        nested.blocks !== undefined)
    ) {
      return nested;
    }
  }
  return value;
}

function roleFromEntry(entry: Record<string, unknown>, index: number): MessageRole | null {
  const raw =
    asString(entry.role) ||
    asString(entry.author) ||
    asString(entry.sender) ||
    asString(entry.from) ||
    asString(entry.type);
  const lower = raw.trim().toLowerCase();

  if (lower === "chat_break" || lower === "chatbreak" || lower === "separator") {
    return null;
  }
  if (lower === "user" || lower === "human" || lower === "me" || lower === "customer") {
    return "user";
  }
  if (lower === "system" || lower === "developer") return "system";
  if (lower === "tool" || lower === "function" || lower === "tool_result") return "tool";
  if (
    lower === "assistant" ||
    lower === "bot" ||
    lower === "model" ||
    lower === "ai" ||
    lower === "agent"
  ) {
    return "assistant";
  }
  if (entry.isUser === true) return "user";
  if (entry.isBot === true || entry.isAssistant === true) return "assistant";

  const typename = asString(entry.__typename).toLowerCase();
  if (typename.includes("user")) return "user";
  if (typename.includes("assistant") || typename.includes("bot")) return "assistant";

  // Poe stores the bot display name in `author`; any non-human author is a bot.
  if (lower.length > 0) return "assistant";

  return index % 2 === 0 ? "user" : "assistant";
}

function entryId(entry: Record<string, unknown>, key: string | undefined, index: number, prefix: string): string {
  for (const field of ID_KEYS) {
    const id = scalarId(entry[field]);
    if (id) return id;
  }
  if (key) return key;
  return `${prefix}-${index}`;
}

function entryParent(entry: Record<string, unknown>): string | null {
  for (const field of PARENT_KEYS) {
    const parent = scalarId(entry[field]);
    if (parent) return parent;
  }
  return null;
}

function entryModel(entry: Record<string, unknown>): string | null {
  for (const field of MODEL_KEYS) {
    const model = asString(entry[field]);
    if (model) return model;
  }
  const models = asArray(entry.models);
  for (const model of models) {
    const value = asString(model);
    if (value) return value;
  }
  if (isRecord(entry.kimiPlus)) {
    const name = asString(entry.kimiPlus.name);
    if (name) return name;
  }
  const scenario = asString(entry.scenario);
  if (scenario.startsWith("SCENARIO_")) {
    return scenario
      .slice("SCENARIO_".length)
      .toLowerCase()
      .replace(/_/g, "-");
  }
  return null;
}

function messageLevelAssets(entry: Record<string, unknown>, messageId: string): IngestAssetRef[] {
  const assets: IngestAssetRef[] = [];
  for (const key of [
    "files",
    "attachments",
    "media",
    "images",
    "image_list",
    "generatedImages",
    "generated_images",
    "assets",
  ]) {
    const items = asArray(entry[key]);
    items.forEach((item, index) => {
      if (typeof item === "string") {
        const url = httpUrl(item);
        if (!url) return;
        const asset = makeAssetRef({
          externalId: `${messageId}-${key}-${index}`,
          url,
          mimeType: mimeFromUrl(url, "image/png"),
          filename: filenameFromUrl(url) ?? `${key}-${index + 1}`,
          assetType: "image",
        });
        if (asset) assets.push(asset);
        return;
      }
      if (!isRecord(item)) return;
      const asset = blockAsset(
        { ...item, type: asString(item.type) || "file" },
        messageId,
        index,
      );
      if (asset) assets.push(asset);
    });
  }
  return assets;
}

export interface NormalizeOptions {
  /** Prefix used for generated message ids. */
  idPrefix: string;
  /** Timestamp applied to messages without a native one. */
  timestampFallback?: number;
}

/**
 * Normalize an array, GraphQL connection, or id→message map into canonical
 * messages. Native parent links are preserved; missing links chain to the
 * previous message so the reader always sees a connected tree.
 */
export function normalizeWebMessages(
  raw: unknown,
  options: NormalizeOptions,
): IngestMessage[] {
  const entries = entryList(raw);
  const built: Array<{ message: IngestMessage; explicitParent: string | null }> = [];
  const seen = new Set<string>();

  entries.forEach(({ key, value }, index) => {
    const entry = unwrapEntry(value);
    if (!entry) return;

    const id = entryId(entry, key, index, options.idPrefix);
    if (!id || seen.has(id)) return;

    const role = roleFromEntry(entry, index);
    if (!role) return;

    const contentSources = [
      entry.content,
      entry.text,
      entry.blocks,
      entry.content_list,
      entry.parts,
    ].filter((source) => {
      if (typeof source === "string") return source.trim().length > 0;
      if (Array.isArray(source)) return source.length > 0;
      if (isRecord(source)) return Object.keys(source).length > 0;
      return false;
    });
    const rendered = renderContent(contentSources, id);
    const assets = dedupeAssets([
      ...rendered.assets,
      ...messageLevelAssets(entry, id),
    ]);
    if (!rendered.text && !rendered.thinking && assets.length === 0) return;

    seen.add(id);
    built.push({
      message: makeMessage({
        id,
        parent: null,
        role,
        content: rendered.text,
        thinking: rendered.thinking,
        model: entryModel(entry),
        createdAt: firstTimestamp(entry, options.timestampFallback ?? 0),
        assets,
      }),
      explicitParent: entryParent(entry),
    });
  });

  const known = new Set(built.map(({ message }) => message.external_message_id));
  const hasExplicitParents = built.some(
    ({ message, explicitParent }) =>
      Boolean(
        explicitParent &&
          explicitParent !== message.external_message_id &&
          known.has(explicitParent),
      ),
  );
  let previous: string | null = null;
  return built.map(({ message, explicitParent }) => {
    let parent: string | null;
    if (
      explicitParent &&
      explicitParent !== message.external_message_id &&
      known.has(explicitParent)
    ) {
      parent = explicitParent;
    } else if (hasExplicitParents) {
      // Preserve explicit root turns (e.g. edited first prompts) as roots.
      parent = null;
    } else {
      parent = previous;
    }
    message.external_parent_id = parent;
    previous = message.external_message_id;
    return message;
  });
}

/** Strip generic page titles so `finalizePayload` can derive one from the prompt. */
export function cleanTitle(value: unknown): string {
  const title = asString(value).trim();
  if (!title) return "";
  if (
    /^(new chat|new conversation|untitled|untitled chat|chat|home|conversation)$/i.test(
      title,
    )
  ) {
    return "";
  }
  if (/^(chatgpt|claude|gemini|grok|deepseek|mistral|le chat|qwen|kimi|z\.?ai|poe|meta ai)$/i.test(title)) {
    return "";
  }
  return title;
}

export interface WebPayloadInput {
  platform: Platform;
  externalId: string;
  title?: string;
  modelSlug?: string | null;
  createdAt?: number;
  updatedAt?: number;
  messages: IngestMessage[];
  metadata?: Record<string, unknown>;
}

export function finalizeWebPayload(
  input: WebPayloadInput,
): IngestConversationPayload | null {
  return finalizePayload({
    platform: input.platform,
    externalId: input.externalId,
    title: input.title ?? "",
    modelSlug: input.modelSlug ?? null,
    createdAt: input.createdAt ?? 0,
    updatedAt: input.updatedAt ?? 0,
    messages: input.messages,
    metadata: {
      capturedVia: "browser_extension",
      source: "network",
      ...(input.metadata ?? {}),
    },
  });
}

export interface TreeChatOptions {
  platform: Platform;
  fallbackId?: string;
  metadata?: Record<string, unknown>;
}

export function normalizeTreeChat(
  raw: unknown,
  options: TreeChatOptions,
): IngestConversationPayload | null {
  if (!isRecord(raw)) return null;

  const data = isRecord(raw.data) ? raw.data : raw;
  const chat = isRecord(data.chat)
    ? data.chat
    : isRecord(raw.chat)
      ? raw.chat
      : data;
  const history = isRecord(chat.history)
    ? chat.history
    : isRecord(data.history)
      ? data.history
      : null;
  const rawMessages =
    history?.messages ?? chat.messages ?? data.messages ?? raw.messages;
  if (rawMessages === undefined || rawMessages === null) return null;

  const externalId =
    scalarId(chat.id) ||
    scalarId(chat.chat_id) ||
    scalarId(data.id) ||
    scalarId(raw.id) ||
    scalarId(options.fallbackId) ||
    `web-${options.platform}-${hashString(JSON.stringify(raw).slice(0, 2048))}`;
  const messages = normalizeWebMessages(rawMessages, {
    idPrefix: `${externalId}-msg`,
  });
  if (messages.length === 0) return null;

  const createdAt = firstTimestamp(chat, messages[0]?.created_at ?? 0);
  const updatedAt = toEpochMillis(
    chat.updated_at ?? chat.updatedAt ?? chat.updateTime ?? chat.lastUpdatedAt,
    0,
  );

  return finalizeWebPayload({
    platform: options.platform,
    externalId,
    title: cleanTitle(chat.title ?? chat.name ?? data.title),
    modelSlug: entryModel(chat),
    createdAt,
    updatedAt,
    messages,
    metadata: options.metadata,
  });
}

/** Parse a JSON body, an NDJSON stream, or an SSE stream into individual values. */
export function parseJsonLines(bodyText: string): unknown[] {
  const trimmed = bodyText.trim();
  if (!trimmed) return [];
  const whole = tryParseJson(trimmed);
  if (whole !== undefined) return [whole];

  const values: unknown[] = [];
  for (const rawLine of bodyText.split(/\r?\n/)) {
    let line = rawLine.trim();
    if (!line) continue;
    if (line.startsWith("data:")) line = line.slice(5).trim();
    if (!line || line === "[DONE]" || line.startsWith("event:") || line.startsWith(":")) {
      continue;
    }
    if (!line.startsWith("{") && !line.startsWith("[")) continue;
    const parsed = tryParseJson(line);
    if (parsed !== undefined) values.push(parsed);
  }
  return values;
}

export function tryParseJson(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

function promptFromRecord(record: Record<string, unknown>, depth: number): string {
  if (depth > 3) return "";
  for (const key of [
    "message",
    "prompt",
    "query",
    "query_str",
    "text",
    "content",
    "userMessage",
  ]) {
    const value = record[key];
    if (typeof value === "string" && value.trim()) {
      return value.trim().slice(0, 20_000);
    }
    if (isRecord(value)) {
      const nested = promptFromRecord(value, depth + 1);
      if (nested) return nested;
    }
  }
  for (const key of ["messages", "history", "conversation"]) {
    const list = asArray(record[key]);
    for (let index = list.length - 1; index >= 0; index -= 1) {
      const entry = list[index];
      if (!isRecord(entry)) continue;
      const role = asString(entry.role).toLowerCase();
      if (role && role !== "user" && role !== "human") continue;
      const text =
        asString(entry.content) ||
        textFromValue(entry.content) ||
        asString(entry.text);
      if (text.trim()) return text.trim().slice(0, 20_000);
    }
  }
  return "";
}

/**
 * Pull the newest user prompt out of a provider request body so streaming
 * completions can synthesize the missing user turn.
 */
export function extractPromptText(requestBody?: string | null): string {
  if (!requestBody) return "";
  const trimmed = requestBody.trim();
  if (!trimmed) return "";
  const parsed = tryParseJson(trimmed);
  if (parsed === undefined) return "";
  if (!isRecord(parsed)) return "";
  const direct = promptFromRecord(parsed, 0);
  if (direct) return direct;
  if (isRecord(parsed.variables)) return promptFromRecord(parsed.variables, 0);
  return "";
}

/** Append a true streaming delta chunk without dropping repeated prefixes. */
export function appendDeltaText(current: string, incoming: string): string {
  if (!incoming) return current;
  return current + incoming;
}

/** Merge a cumulative snapshot event (where each event repeats the prefix). */
export function mergeCumulativeText(current: string, incoming: string): string {
  if (!incoming) return current;
  if (!current) return incoming;
  if (incoming === current) return current;
  if (incoming.startsWith(current)) return incoming;
  if (current.startsWith(incoming)) return current;
  return current + incoming;
}

/**
 * Legacy helper kept for cumulative streams. Use `appendDeltaText` for true
 * token-delta streams so repeated prefixes (e.g. "I", " ", "The") are never dropped.
 */
export function mergeStreamText(current: string, incoming: string): string {
  return mergeCumulativeText(current, incoming);
}

/** Parse a provider request body as a record, or `{}` when it is not JSON. */
export function requestRecord(requestBody?: string | null): Record<string, unknown> {
  if (!requestBody) return {};
  const parsed = tryParseJson(requestBody.trim());
  return isRecord(parsed) ? parsed : {};
}

export interface StreamedAnswer {
  text: string;
  thinking: string;
}

/**
 * Read an OpenAI-style SSE stream (or a provider variant that nests deltas in
 * `data`) into the accumulated assistant text and reasoning trace.
 */
export function readOpenAiStream(bodyText: string): StreamedAnswer {
  let text = "";
  let thinking = "";

  for (const value of parseJsonLines(bodyText)) {
    if (!isRecord(value)) continue;
    const payload = isRecord(value.data) ? value.data : value;

    for (const choice of asArray(payload.choices)) {
      if (!isRecord(choice)) continue;
      const delta = isRecord(choice.delta)
        ? choice.delta
        : isRecord(choice.message)
          ? choice.message
          : null;
      if (!delta) continue;
      const isCumulative = !isRecord(choice.delta) && isRecord(choice.message);
      const merge = isCumulative ? mergeCumulativeText : appendDeltaText;
      const phase = asString(delta.phase).toLowerCase();

      if (typeof delta.content === "string") {
        if (phase === "think" || phase === "thinking" || phase === "reasoning") {
          thinking = merge(thinking, delta.content);
        } else {
          text = merge(text, delta.content);
        }
      }
      const reasoning =
        asString(delta.reasoning_content) ||
        asString(delta.reasoning) ||
        asString(delta.thinking);
      if (reasoning) thinking = merge(thinking, reasoning);
    }

    // Z.ai / GLM streams `data.delta_content` paired with `data.phase`.
    if (typeof payload.delta_content === "string" && payload.delta_content) {
      const phase = asString(payload.phase).toLowerCase();
      if (phase === "think" || phase === "thinking" || phase === "reasoning") {
        thinking = appendDeltaText(thinking, payload.delta_content);
      } else {
        text = appendDeltaText(text, payload.delta_content);
      }
    }

    // Qwen web appends the full answer so far in `data.answer`.
    if (typeof payload.answer === "string" && payload.answer) {
      text = mergeCumulativeText(text, payload.answer);
    }
    // GLM / Z.ai also nests incremental text under `data.delta.content`.
    if (isRecord(payload.delta) && typeof payload.delta.content === "string") {
      const phase = asString(payload.delta.phase || payload.phase).toLowerCase();
      if (phase === "think" || phase === "thinking" || phase === "reasoning") {
        thinking = appendDeltaText(thinking, payload.delta.content);
      } else {
        text = appendDeltaText(text, payload.delta.content);
      }
    }
  }

  return { text: text.trim(), thinking: thinking.trim() };
}

export interface TurnPayloadInput {
  platform: Platform;
  externalId: string;
  prompt?: string;
  answer?: string;
  thinking?: string;
  modelSlug?: string | null;
  title?: string;
  createdAt?: number;
  updatedAt?: number;
  metadata?: Record<string, unknown>;
}

/**
 * Build a two-message conversation from a streaming completion: the request
 * prompt plus the finished assistant answer.
 */
export function buildTurnPayload(
  input: TurnPayloadInput,
): IngestConversationPayload | null {
  const externalId = input.externalId.trim();
  if (!externalId) return null;

  const prompt = (input.prompt ?? "").trim();
  const answer = (input.answer ?? "").trim();
  const thinking = (input.thinking ?? "").trim();
  if (!prompt && !answer && !thinking) return null;

  const now = input.updatedAt && input.updatedAt > 0 ? input.updatedAt : Date.now();
  const createdAt =
    input.createdAt && input.createdAt > 0 ? input.createdAt : now;
  const messages: IngestMessage[] = [];
  let userId: string | null = null;

  if (prompt) {
    userId = `prompt-${hashString(`${externalId}:${prompt}`)}`;
    messages.push(
      makeMessage({
        id: userId,
        parent: null,
        role: "user",
        content: prompt,
        createdAt,
      }),
    );
  }

  if (answer || thinking) {
    messages.push(
      makeMessage({
        id: `response-${hashString(`${externalId}:${prompt}:${answer.slice(0, 128)}`)}`,
        parent: userId,
        role: "assistant",
        content: answer,
        thinking: thinking || null,
        model: input.modelSlug ?? null,
        createdAt: Math.max(createdAt, now),
      }),
    );
  }

  return finalizeWebPayload({
    platform: input.platform,
    externalId,
    title: cleanTitle(input.title),
    modelSlug: input.modelSlug ?? null,
    createdAt,
    updatedAt: now,
    messages,
    metadata: input.metadata,
  });
}

export interface DomCaptureOptions {
  platform: Platform;
  /** Matches the conversation id inside `location.pathname`. */
  idPattern: RegExp;
  titleSuffixes: RegExp[];
  seed: string;
}

function domRole(node: Element, index: number): MessageRole | null {
  const marker = [
    node.getAttribute("data-message-author-role") ?? "",
    node.getAttribute("data-role") ?? "",
    node.getAttribute("data-author") ?? "",
    node.getAttribute("data-message-type") ?? "",
    node.getAttribute("data-testid") ?? "",
    node.getAttribute("aria-label") ?? "",
    typeof node.className === "string" ? node.className : "",
  ]
    .join(" ")
    .toLowerCase();

  if (/\b(chat[_-]?break|separator)\b/.test(marker)) return null;
  if (/\b(user|human|prompt|question)\b/.test(marker)) return "user";
  if (/\b(assistant|bot|ai|model|answer|response)\b/.test(marker)) return "assistant";
  return index % 2 === 0 ? "user" : "assistant";
}

function domContentRoot(node: Element): Element {
  return (
    node.querySelector(
      ".markdown, .prose, [class*='markdown'], [class*='prose'], [class*='message-content'], [class*='Message_content'], [data-testid*='markdown']",
    ) ?? node
  );
}

/**
 * Best-effort capture of the rendered conversation. Every new web adapter
 * shares this fallback so a provider API change never disables the extension.
 */
export function captureDomConversation(
  doc: Document,
  location: Location,
  options: DomCaptureOptions,
): IngestConversationPayload | null {
  const groups = [
    "[data-message-author-role]",
    "[data-role='user'], [data-role='assistant']",
    "[data-message-type='user'], [data-message-type='assistant']",
    "[data-testid='user-message'], [data-testid='assistant-message']",
    "[data-testid*='user-message'], [data-testid*='assistant-message']",
    "[data-testid*='message-bubble'], [class*='message-bubble']",
    "[data-message-id^='user'], [data-message-id$='_assistant']",
    "main article",
  ];

  let nodes: Element[] = [];
  for (const selector of groups) {
    const found = queryTopLevel(doc, selector).filter(
      (node) => domText(node).length > 0 || node.querySelector("img"),
    );
    if (found.length >= 2) {
      nodes = found;
      break;
    }
    if (found.length > nodes.length) nodes = found;
  }
  if (nodes.length === 0) {
    const main = doc.querySelector("main");
    if (main) {
      nodes = Array.from(main.children).filter(
        (element) => domText(element).length > 0,
      );
    }
  }
  if (nodes.length === 0) return null;

  const capturedAt = Date.now();
  const messages: IngestMessage[] = [];
  let parent: string | null = null;
  let index = 0;

  for (const node of nodes) {
    if (messages.length >= 500) break;
    const role = domRole(node, index);
    if (!role) continue;
    const text = domText(domContentRoot(node));
    const assets = collectDomImages(node, doc);
    if (!text && assets.length === 0) continue;

    const nativeId =
      node.getAttribute("data-message-id") ||
      node.getAttribute("data-id") ||
      node.getAttribute("id");
    const id =
      nativeId && nativeId.length >= 4 && nativeId.length <= 120
        ? nativeId
        : `dom-${String(index).padStart(4, "0")}-${hashString(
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

  const match = location.pathname.match(options.idPattern);
  const externalId = match?.[1]
    ? match[1]
    : domConversationId(location, doc.title || options.seed);
  const title = sanitizeDocumentTitle(doc.title, options.titleSuffixes);

  return finalizePayload({
    platform: options.platform,
    externalId,
    title: cleanTitle(title),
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
