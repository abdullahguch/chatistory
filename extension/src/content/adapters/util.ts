import type {
  AssetType,
  IngestAssetRef,
  IngestConversationPayload,
  IngestMessage,
  MessageRole,
  Platform,
} from "@chatistory/shared";

export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function asString(value: unknown): string {
  return typeof value === "string" ? value : "";
}

export function asNumber(value: unknown): number | null {
  if (typeof value === "number" && Number.isFinite(value)) return value;
  if (typeof value === "string" && value.trim() !== "") {
    const parsed = Number(value);
    if (Number.isFinite(parsed)) return parsed;
  }
  return null;
}

export function asArray(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}

export function toMillis(value: unknown, fallback = 0): number {
  let millis = fallback;
  if (typeof value === "number" && Number.isFinite(value)) {
    millis = value > 1e12 ? value : value * 1000;
  } else if (typeof value === "string" && value.trim() !== "") {
    const numeric = Number(value);
    if (Number.isFinite(numeric)) {
      millis = numeric > 1e12 ? numeric : numeric * 1000;
    } else {
      const parsed = Date.parse(value);
      if (Number.isFinite(parsed)) millis = parsed;
    }
  }
  if (!Number.isFinite(millis)) return 0;
  return Math.max(0, Math.round(millis));
}

export function truncateText(text: string, maxChars: number): string {
  const collapsed = text.replace(/\s+/g, " ").trim();
  if (collapsed.length <= maxChars) return collapsed;
  return `${collapsed.slice(0, Math.max(0, maxChars - 1))}…`;
}

export function hashString(input: string): string {
  let hash = 0x811c9dc5;
  for (let index = 0; index < input.length; index += 1) {
    hash ^= input.charCodeAt(index);
    hash = Math.imul(hash, 0x01000193);
  }
  return (hash >>> 0).toString(16).padStart(8, "0");
}

const MIME_BY_EXTENSION: Record<string, string> = {
  png: "image/png",
  jpg: "image/jpeg",
  jpeg: "image/jpeg",
  gif: "image/gif",
  webp: "image/webp",
  svg: "image/svg+xml",
  avif: "image/avif",
  bmp: "image/bmp",
  ico: "image/x-icon",
  mp3: "audio/mpeg",
  wav: "audio/wav",
  m4a: "audio/mp4",
  ogg: "audio/ogg",
  flac: "audio/flac",
  mp4: "video/mp4",
  webm: "video/webm",
  mov: "video/quicktime",
  mkv: "video/x-matroska",
  pdf: "application/pdf",
  txt: "text/plain",
  md: "text/markdown",
  markdown: "text/markdown",
  csv: "text/csv",
  json: "application/json",
  xml: "application/xml",
  html: "text/html",
  htm: "text/html",
  js: "application/javascript",
  ts: "text/plain",
  tsx: "text/plain",
  jsx: "text/plain",
  py: "text/plain",
  rs: "text/plain",
  go: "text/plain",
  java: "text/plain",
  sh: "text/plain",
  yaml: "text/plain",
  yml: "text/plain",
  toml: "text/plain",
  doc: "application/msword",
  docx: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
  xls: "application/vnd.ms-excel",
  xlsx: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
  ppt: "application/vnd.ms-powerpoint",
  pptx: "application/vnd.openxmlformats-officedocument.presentationml.presentation",
  zip: "application/zip",
};

export function mimeFromExtension(extension: string): string {
  return MIME_BY_EXTENSION[extension.toLowerCase()] ?? "application/octet-stream";
}

export function mimeFromFilename(filename: string): string {
  const clean = filename.split(/[?#]/)[0] ?? filename;
  const base = clean.replace(/\\/g, "/").split("/").pop() ?? clean;
  const dot = base.lastIndexOf(".");
  if (dot < 0 || dot === base.length - 1) return "application/octet-stream";
  return mimeFromExtension(base.slice(dot + 1));
}

export function mimeFromUrl(url: string, fallback = "application/octet-stream"): string {
  try {
    const parsed = new URL(url);
    const mime = mimeFromFilename(parsed.pathname);
    return mime === "application/octet-stream" ? fallback : mime;
  } catch {
    const mime = mimeFromFilename(url);
    return mime === "application/octet-stream" ? fallback : mime;
  }
}

export function assetTypeFromMime(mimeType: string): AssetType {
  const essence = mimeType.split(";")[0]?.trim().toLowerCase() ?? "";
  if (essence.startsWith("image/")) return "image";
  if (essence.startsWith("audio/")) return "audio";
  if (essence.startsWith("video/")) return "video";
  if (
    essence === "application/pdf" ||
    essence === "application/json" ||
    essence === "application/zip" ||
    essence === "text/csv" ||
    essence === "text/markdown" ||
    essence === "text/plain" ||
    essence === "text/html"
  ) {
    return "document";
  }
  return "code_artifact";
}

export function httpUrl(value: unknown): string | undefined {
  if (typeof value !== "string") return undefined;
  const trimmed = value.trim();
  if (/^https?:\/\//i.test(trimmed)) return trimmed;
  return undefined;
}

export function filenameFromUrl(url: string): string | undefined {
  try {
    const parsed = new URL(url);
    const name = parsed.pathname.split("/").filter(Boolean).pop();
    if (!name) return undefined;
    try {
      return decodeURIComponent(name);
    } catch {
      return name;
    }
  } catch {
    return undefined;
  }
}

export interface AssetInput {
  externalId?: string | null;
  mimeType?: string;
  filename?: string | null;
  url?: string | null;
  inlineText?: string | null;
  assetType?: AssetType;
}

export function makeAssetRef(input: AssetInput): IngestAssetRef | null {
  const mimeType = (input.mimeType?.trim() || mimeFromFilename(input.filename ?? "")).toLowerCase();
  const normalizedMime = mimeType.includes("/") ? mimeType : "application/octet-stream";
  const sourceUrl = httpUrl(input.url);
  const inlineText =
    typeof input.inlineText === "string" && input.inlineText.length > 0
      ? input.inlineText
      : undefined;
  const externalId = input.externalId?.trim() || undefined;
  const filename = input.filename?.trim() || undefined;

  if (!sourceUrl && !inlineText && !externalId && !filename) return null;

  const ref: IngestAssetRef = {
    asset_type: input.assetType ?? assetTypeFromMime(normalizedMime),
    mime_type: normalizedMime,
  };
  if (externalId) ref.external_asset_id = externalId;
  if (filename) ref.original_filename = filename;
  if (sourceUrl) ref.source_url = sourceUrl;
  if (inlineText !== undefined) ref.inline_text_content = inlineText;
  return ref;
}

export function dedupeAssets(assets: IngestAssetRef[]): IngestAssetRef[] {
  const seen = new Set<string>();
  const result: IngestAssetRef[] = [];
  for (const asset of assets) {
    const key =
      asset.source_url ??
      asset.external_asset_id ??
      asset.inline_text_content ??
      `${asset.mime_type}:${asset.original_filename ?? ""}:${JSON.stringify(asset)}`;
    if (seen.has(key)) continue;
    seen.add(key);
    result.push(asset);
  }
  return result;
}

export function normalizeRole(value: unknown): MessageRole {
  const role = asString(value).trim().toLowerCase();
  switch (role) {
    case "system":
    case "developer":
      return "system";
    case "user":
    case "human":
      return "user";
    case "tool":
    case "function":
      return "tool";
    case "assistant":
    case "model":
    case "bot":
    case "ai":
      return "assistant";
    default:
      return "assistant";
  }
}

export interface MessageInput {
  id: string;
  parent?: string | null;
  role: MessageRole;
  content?: string;
  thinking?: string | null;
  model?: string | null;
  createdAt?: number;
  assets?: IngestAssetRef[];
}

export function makeMessage(input: MessageInput): IngestMessage {
  const assets = dedupeAssets(input.assets ?? []);
  return {
    external_message_id: input.id,
    external_parent_id: input.parent ?? null,
    role: input.role,
    content_markdown: input.content ?? "",
    thinking_markdown: input.thinking?.trim() ? input.thinking : null,
    model_slug: input.model?.trim() ? input.model : null,
    created_at: Math.max(0, Math.round(input.createdAt ?? 0)),
    assets,
  };
}

export interface PayloadInput {
  platform: Platform;
  externalId: string;
  title?: string;
  modelSlug?: string | null;
  createdAt?: number;
  updatedAt?: number;
  messages: IngestMessage[];
  metadata?: Record<string, unknown>;
  /** Complete authoritative snapshot: backend removes messages not present. */
  replaceMessages?: boolean;
}

export function finalizePayload(input: PayloadInput): IngestConversationPayload | null {
  const externalId = input.externalId.trim();
  if (!externalId) return null;

  const seen = new Set<string>();
  const messages: IngestMessage[] = [];
  for (const message of input.messages) {
    const id = message.external_message_id.trim();
    if (!id || seen.has(id)) continue;
    seen.add(id);
    const assets = dedupeAssets(message.assets ?? []);
    const hasContent = message.content_markdown.trim().length > 0 || Boolean(message.thinking_markdown) || assets.length > 0;
    if (!hasContent) continue;
    messages.push({
      ...message,
      external_message_id: id,
      external_parent_id: message.external_parent_id ?? null,
      content_markdown: message.content_markdown ?? "",
      thinking_markdown: message.thinking_markdown ?? null,
      model_slug: message.model_slug ?? null,
      created_at: Math.max(0, Math.round(message.created_at ?? 0)),
      assets,
    });
  }
  if (messages.length === 0) return null;

  const firstUser = messages.find((message) => message.role === "user" && message.content_markdown.trim());
  const title = truncateText(
    input.title?.trim() || firstUser?.content_markdown || "Untitled",
    120,
  );
  const modelSlug =
    input.modelSlug?.trim() ||
    messages.find((message) => message.model_slug)?.model_slug ||
    null;
  const minCreated = Math.min(...messages.map((message) => message.created_at));
  const maxCreated = Math.max(...messages.map((message) => message.created_at));
  const createdAt = input.createdAt && input.createdAt > 0 ? Math.round(input.createdAt) : Math.max(0, minCreated);
  const updatedAt =
    input.updatedAt && input.updatedAt > 0
      ? Math.round(input.updatedAt)
      : Math.max(createdAt, maxCreated);

  return {
    schema_version: 1,
    platform: input.platform,
    source_type: "web_extension",
    external_id: externalId,
    title,
    model_slug: modelSlug,
    workspace_path: null,
    created_at: createdAt,
    updated_at: updatedAt,
    ...(input.replaceMessages ? { replace_messages: true } : {}),
    metadata: input.metadata ?? { capturedVia: "browser_extension" },
    messages,
  };
}

export function renderToolBlock(name: string, input: unknown): string {
  let serialized: string;
  try {
    serialized = JSON.stringify(input ?? {}, null, 2);
  } catch {
    serialized = String(input);
  }
  return `**Tool: ${name}**\n\n\`\`\`json\n${serialized}\n\`\`\``;
}

export function domText(element: Element): string {
  const html = element as HTMLElement;
  const text = typeof html.innerText === "string" ? html.innerText : (element.textContent ?? "");
  return text.replace(/\r\n?/g, "\n").trim();
}

export function textFromValue(value: unknown): string {
  if (typeof value === "string") return value;
  if (Array.isArray(value)) {
    return value.map((item) => textFromValue(item)).filter(Boolean).join("\n");
  }
  if (isRecord(value)) {
    if (typeof value.text === "string") return value.text;
    if (typeof value.content === "string") return value.content;
    if (Array.isArray(value.content)) return textFromValue(value.content);
  }
  return "";
}

export function stripLeadingLabels(text: string, labels: string[]): string {
  let result = text.trim();
  for (const label of labels) {
    const pattern = new RegExp(`^(?:${label})\\s*[:\\n]\\s*`, "i");
    result = result.replace(pattern, "").trim();
  }
  return result;
}

/** Return elements matching `selector` in document order without nested duplicates. */
export function queryTopLevel(doc: Document, selector: string): Element[] {
  const candidates = Array.from(doc.querySelectorAll(selector));
  const selected: Element[] = [];
  for (const candidate of candidates) {
    if (selected.some((existing) => existing.contains(candidate))) continue;
    selected.push(candidate);
  }
  return selected;
}

export function timestampFromElement(root: Element): number {
  const time = root.querySelector("time[datetime], time");
  const datetime = time?.getAttribute("datetime");
  if (datetime) {
    const parsed = Date.parse(datetime);
    if (Number.isFinite(parsed) && parsed > 0) return parsed;
  }
  return 0;
}

export function collectDomImages(root: Element, doc: Document): IngestAssetRef[] {
  const assets: IngestAssetRef[] = [];
  const images = Array.from(root.querySelectorAll("img"));
  for (const image of images) {
    if (assets.length >= 24) break;
    const rawSrc = image.getAttribute("src") || image.currentSrc || "";
    if (!rawSrc || rawSrc.startsWith("data:")) continue;
    let absolute: string;
    try {
      absolute = new URL(rawSrc, doc.baseURI).href;
    } catch {
      continue;
    }
    if (!/^https?:\/\//i.test(absolute)) continue;
    if (/(avatar|emoji|icon|logo|sprite|favicon)/i.test(absolute)) continue;
    const width = image.width || image.naturalWidth;
    if (width > 0 && width < 48) continue;
    const mime = mimeFromUrl(absolute, "image/png");
    if (!mime.startsWith("image/")) continue;
    const ref = makeAssetRef({
      url: absolute,
      mimeType: mime,
      filename: image.getAttribute("alt")?.trim() || filenameFromUrl(absolute),
      assetType: "image",
    });
    if (ref) assets.push(ref);
  }
  return dedupeAssets(assets);
}

export function domConversationId(location: Location, fallbackSeed: string): string {
  const path = location.pathname || "/";
  const segments = path.split("/").filter(Boolean);
  const known = segments.find((segment) =>
    /^(c|chat|conversation|conversations|app)$/i.test(segment) ? false : segment.length >= 8,
  );
  if (known && /^[a-zA-Z0-9_-]+$/.test(known)) return `web-${known}`;
  return `web-${hashString(`${location.hostname}${path}:${fallbackSeed}`)}`;
}

export function sanitizeDocumentTitle(title: string, suffixes: RegExp[]): string {
  let cleaned = title.trim();
  for (const suffix of suffixes) cleaned = cleaned.replace(suffix, "").trim();
  return cleaned;
}
