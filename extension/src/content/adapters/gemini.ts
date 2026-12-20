import type {
  IngestAssetRef,
  IngestConversationPayload,
  IngestMessage,
} from "@chatistory/shared";
import { conversationUrlFromHref } from "../../shared";
import type { Adapter } from "./types";
import {
  assetTypeFromMime,
  collectDomImages,
  dedupeAssets,
  domConversationId,
  domText,
  filenameFromUrl,
  finalizePayload,
  hashString,
  isRecord,
  makeAssetRef,
  makeMessage,
  mimeFromUrl,
  queryTopLevel,
  sanitizeDocumentTitle,
  stripLeadingLabels,
  timestampFromElement,
  truncateText,
} from "./util";

type FetchLike = (input: string, init?: RequestInit) => Promise<Response>;

function tryParseJson(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

function collectWrb(value: unknown, out: unknown[]): boolean {
  if (!Array.isArray(value)) return false;
  if (value.length >= 3 && value[0] === "wrb.fr" && typeof value[2] === "string") {
    const parsed = tryParseJson(value[2]);
    if (parsed !== undefined) out.push(parsed);
    return true;
  }
  let found = false;
  for (const item of value) {
    if (Array.isArray(item) && collectWrb(item, out)) found = true;
  }
  return found;
}

/** Decode a `batchexecute` XSSI-protected response into inner RPC payloads. */
export function decodeBatchexecute(bodyText: string): unknown[] {
  const cleaned = bodyText.replace(/^\)\]\}'[^\n]*\n?/, "").trim();
  if (!cleaned) return [];
  const out: unknown[] = [];

  const whole = tryParseJson(cleaned);
  if (whole !== undefined) {
    collectWrb(whole, out);
    if (out.length > 0) return out;
  }

  const lines = cleaned.split(/\r?\n/);
  let index = 0;
  while (index < lines.length) {
    const trimmed = lines[index].trim();
    index += 1;
    if (!trimmed || /^\d+$/.test(trimmed)) continue;

    let parsed = tryParseJson(trimmed);
    if (parsed !== undefined) {
      collectWrb(parsed, out);
      continue;
    }

    if (!trimmed.startsWith("[") && !trimmed.startsWith("{")) continue;

    // Some responses pretty-print the JSON array across multiple lines.
    let combined = trimmed;
    while (index < lines.length && combined.length < 2_000_000) {
      const next = lines[index].trim();
      if (/^\d+$/.test(next)) break;
      combined += next;
      index += 1;
      parsed = tryParseJson(combined);
      if (parsed !== undefined) {
        collectWrb(parsed, out);
        break;
      }
    }
  }
  return out;
}

function atPath(value: unknown, path: number[]): unknown {
  let current = value;
  for (const index of path) {
    if (!Array.isArray(current)) return undefined;
    current = current[index];
  }
  return current;
}

function textAt(value: unknown, path: number[]): string {
  const found = atPath(value, path);
  return typeof found === "string" ? found : "";
}

function arrayAt(value: unknown, path: number[]): unknown[] {
  const found = atPath(value, path);
  return Array.isArray(found) ? found : [];
}

function joinTextChunks(value: unknown): string {
  if (typeof value === "string") return value;
  if (!Array.isArray(value)) return "";
  return value
    .map((item) => joinTextChunks(item))
    .filter(Boolean)
    .join("");
}

function isProseText(value: string): boolean {
  const text = value.trim();
  if (text.length < 12 || text.length > 200_000) return false;
  if (/^https?:\/\//i.test(text)) return false;
  if (/^(c_|r_|rc_)[a-z0-9_-]+$/i.test(text)) return false;
  if (/^[A-Za-z0-9_-]{24,}$/.test(text)) return false;
  if (/^[\[{]/.test(text)) return false;
  if (/^\d+(\.\d+)?$/.test(text)) return false;
  const letters = (text.match(/[A-Za-zÀ-ÖØ-öø-ÿĞğİıŞşÇçÖöÜü]/g) ?? []).length;
  if (letters < 6) return false;
  const whitespace = (text.match(/\s/g) ?? []).length;
  if (whitespace === 0 && text.length < 40) return false;
  return true;
}

function isGeminiImageUrl(url: string): boolean {
  if (!/^https?:\/\//i.test(url)) return false;
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return false;
  }
  const host = parsed.hostname.toLowerCase();
  if (
    host === "lh3.googleusercontent.com" ||
    host === "lh4.googleusercontent.com" ||
    host === "lh5.googleusercontent.com"
  ) {
    if (/^\/a\//.test(parsed.pathname) || parsed.pathname.includes("/a-/")) return false;
    return true;
  }
  if (host.endsWith(".googleusercontent.com") || host.endsWith(".ggpht.com")) {
    return true;
  }
  return /\.(png|jpe?g|webp|gif|avif)(\?|#|$)/i.test(parsed.pathname);
}

function cleanGeminiText(text: string): string {
  return text
    .replace(/https?:\/\/googleusercontent\.com\/(?:\w+\/)*\d+\n*/g, "")
    .trim();
}

function candidateText(block: unknown): string {
  if (!Array.isArray(block)) return "";
  const raw = block[1];
  let text = typeof raw === "string" ? raw : joinTextChunks(raw);
  if (!text && Array.isArray(raw) && Array.isArray(raw[0])) {
    text = joinTextChunks(raw[0]);
  }
  return cleanGeminiText(text);
}

/** Collect image URLs referenced inside a candidate/turn block. */
function extractImageUrls(value: unknown): string[] {
  const urls = new Set<string>();
  const walk = (node: unknown, depth: number): void => {
    if (depth > 20) return;
    if (typeof node === "string") {
      const trimmed = node.trim();
      if (/^https?:\/\//i.test(trimmed) && isGeminiImageUrl(trimmed)) urls.add(trimmed);
      return;
    }
    if (Array.isArray(node)) {
      const candidate = node[3];
      if (typeof candidate === "string" && isGeminiImageUrl(candidate)) {
        const mime = node[11];
        if (typeof mime !== "string" || mime.startsWith("image/")) urls.add(candidate);
      }
      for (const item of node) walk(item, depth + 1);
      return;
    }
    if (isRecord(node)) {
      for (const item of Object.values(node)) walk(item, depth + 1);
    }
  };
  walk(value, 0);
  return Array.from(urls);
}

function fullSizeGeminiImageUrl(rawUrl: string): string {
  // lh3 URLs without a size suffix serve a thumbnail; `=s0` returns the
  // stored original. Keep any existing size/format suffix untouched.
  if (!/lh3\.googleusercontent\.com\//i.test(rawUrl)) return rawUrl;
  const queryIndex = rawUrl.indexOf("?");
  const head = queryIndex >= 0 ? rawUrl.slice(0, queryIndex) : rawUrl;
  const tail = queryIndex >= 0 ? rawUrl.slice(queryIndex) : "";
  const equalsIndex = head.lastIndexOf("=");
  const slashIndex = head.lastIndexOf("/");
  if (equalsIndex > slashIndex) return rawUrl;
  return `${head}=s0${tail}`;
}

function imageAssets(value: unknown): IngestAssetRef[] {
  const assets: IngestAssetRef[] = [];
  for (const rawUrl of extractImageUrls(value)) {
    const url = fullSizeGeminiImageUrl(rawUrl);
    const asset = makeAssetRef({
      url,
      mimeType: mimeFromUrl(url, "image/png"),
      filename: filenameFromUrl(url),
      assetType: "image",
    });
    if (asset) assets.push(asset);
  }
  return dedupeAssets(assets);
}

function extractUserAssets(turn: unknown): IngestAssetRef[] {
  const assets: IngestAssetRef[] = [];
  const seen = new Set<string>();
  const blocks = arrayAt(turn, [2, 0, 4]);
  for (const block of blocks) {
    if (!Array.isArray(block)) continue;
    for (const slot of [block[3], block[4]]) {
      if (!Array.isArray(slot)) continue;
      for (const entry of slot) {
        if (!Array.isArray(entry)) continue;
        const name = typeof entry[2] === "string" ? entry[2] : undefined;
        const token = typeof entry[5] === "string" ? entry[5] : undefined;
        const urls = Array.isArray(entry[7]) ? entry[7] : [];
        const url = [urls[1], urls[0], entry[3]].find(
          (candidate): candidate is string =>
            typeof candidate === "string" && /^https?:\/\//i.test(candidate),
        );
        if (!url && !name) continue;
        const mime =
          typeof entry[11] === "string" && entry[11].includes("/")
            ? entry[11]
            : mimeFromUrl(url ?? name ?? "", "application/octet-stream");
        const key = token || url || name || "";
        if (!key || seen.has(key)) continue;
        seen.add(key);
        const ref = makeAssetRef({
          externalId: token,
          mimeType: mime,
          filename: name,
          url,
          assetType: assetTypeFromMime(mime),
        });
        if (ref) assets.push(ref);
      }
    }
  }
  return dedupeAssets(assets);
}

function geminiTimestamp(value: unknown): number {
  if (!Array.isArray(value)) return 0;
  const seconds = Number(value[0]);
  const nanos = Number(value[1] ?? 0);
  if (!Number.isFinite(seconds) || seconds <= 0) return 0;
  return Math.round(seconds * 1000 + (Number.isFinite(nanos) ? nanos / 1e6 : 0));
}

interface ParsedGeminiTurn {
  index: number;
  rid: string;
  userText: string;
  userAssets: IngestAssetRef[];
  selectedId: string;
  timestamp: number;
  model: string | null;
  candidates: Array<{
    rcid: string;
    text: string;
    thinking: string;
    assets: IngestAssetRef[];
    model: string | null;
  }>;
}

function candidateThinking(block: unknown): string {
  if (!Array.isArray(block)) return "";
  const raw = block[37];
  if (typeof raw === "string") return cleanGeminiText(raw);
  if (Array.isArray(raw)) {
    const joined = joinTextChunks(raw);
    return cleanGeminiText(joined);
  }
  return "";
}

function parseHistoryTurn(turn: unknown, index: number): ParsedGeminiTurn | null {
  if (!Array.isArray(turn)) return null;
  const rid = textAt(turn, [0, 1]);
  const userText = textAt(turn, [2, 0, 0]).trim();
  const userAssets = extractUserAssets(turn);
  const selectedId = textAt(turn, [3, 3]);
  const rawCandidates = arrayAt(turn, [3, 0]);
  const turnModel = textAt(turn, [3, 21]) || null;

  const candidates: ParsedGeminiTurn["candidates"] = [];
  for (const block of rawCandidates) {
    if (!Array.isArray(block)) continue;
    const rcid = typeof block[0] === "string" ? block[0] : "";
    const blockModel = typeof block[21] === "string" && block[21].trim() ? block[21].trim() : null;
    const text = candidateText(block);
    const thinking = candidateThinking(block);
    const assets = imageAssets(block);
    if (!text && !thinking && assets.length === 0) continue;
    candidates.push({ rcid, text, thinking, assets, model: blockModel ?? turnModel });
  }

  if (!userText && userAssets.length === 0 && candidates.length === 0) return null;
  return {
    index,
    rid,
    userText,
    userAssets,
    selectedId,
    timestamp: geminiTimestamp(turn[4]),
    model: turnModel,
    candidates,
  };
}

export interface GeminiHistoryMeta {
  externalId?: string;
  title?: string;
  url?: string;
  capturedAt?: number;
}

/**
 * Normalize the `hNvQHb` conversation-history RPC payload into the canonical
 * tree. The API returns turns newest-first; each turn carries the user prompt
 * (with attachments) and one or more assistant candidates (branches).
 */
export function normalizeGeminiHistory(
  data: unknown,
  meta: GeminiHistoryMeta = {},
): IngestConversationPayload | null {
  if (!Array.isArray(data)) return null;
  const rawTurns = Array.isArray(data[0]) ? data[0] : [];
  if (rawTurns.length === 0) return null;

  const cursor = data[1];
  const truncated =
    typeof cursor === "string"
      ? cursor.length > 0
      : Array.isArray(cursor)
        ? cursor.length > 0
        : Boolean(cursor);

  const capturedAt = meta.capturedAt ?? Date.now();
  const turns = rawTurns
    .map((turn, index) => parseHistoryTurn(turn, index))
    .filter((turn): turn is ParsedGeminiTurn => turn !== null)
    .reverse();
  if (turns.length === 0) return null;

  let externalId = meta.externalId?.trim() || "";
  if (!externalId) {
    try {
      const match = JSON.stringify(data).match(/\bc_[a-z0-9]{4,}\b/i);
      if (match) externalId = match[0];
    } catch {
      // Ignore serialization failures on exotic payloads.
    }
  }
  if (!externalId) return null;

  const messages: IngestMessage[] = [];
  let activeParent: string | null = null;
  let modelSlug: string | null = null;
  let earliestTs = 0;
  let latestTs = 0;
  let sequence = 0;

  for (const turn of turns) {
    const fallbackTs = capturedAt + sequence * 1000;
    const ts = turn.timestamp || fallbackTs;
    if (turn.timestamp) {
      earliestTs = earliestTs ? Math.min(earliestTs, turn.timestamp) : turn.timestamp;
      latestTs = Math.max(latestTs, turn.timestamp);
    }

    let userId: string | null = null;
    if (turn.userText || turn.userAssets.length > 0) {
      userId = turn.rid
        ? `u-${turn.rid}`
        : `u-${hashString(`${externalId}:${turn.index}:${turn.userText.slice(0, 96)}`)}`;
      messages.push(
        makeMessage({
          id: userId,
          parent: activeParent,
          role: "user",
          content: turn.userText,
          createdAt: ts,
          assets: turn.userAssets,
        }),
      );
      activeParent = userId;
    }

    if (turn.candidates.length > 0) {
      const assistantParent = userId ?? activeParent;
      let selectedAssistant: string | null = null;
      let lastAssistant: string | null = null;
      turn.candidates.forEach((candidate, candidateIndex) => {
        const id = candidate.rcid
          ? `a-${candidate.rcid}`
          : turn.rid
            ? `a-${turn.rid}-${candidateIndex}`
            : `a-${hashString(
                `${externalId}:${turn.index}:${candidateIndex}:${candidate.text.slice(0, 96)}`,
              )}`;
        messages.push(
          makeMessage({
            id,
            parent: assistantParent,
            role: "assistant",
            content: candidate.text,
            thinking: candidate.thinking || null,
            model: candidate.model,
            createdAt: ts + 1 + candidateIndex,
            assets: candidate.assets,
          }),
        );
        lastAssistant = id;
        if (turn.selectedId ? candidate.rcid === turn.selectedId : candidateIndex === 0) {
          selectedAssistant = id;
        }
        if (!modelSlug && candidate.model) modelSlug = candidate.model;
      });
      activeParent = selectedAssistant ?? lastAssistant;
    }
    sequence += 1;
  }

  if (messages.length === 0) return null;
  const title =
    meta.title?.trim() ||
    truncateText(
      messages.find((message) => message.role === "user")?.content_markdown ?? "",
      100,
    );

  return finalizePayload({
    platform: "gemini",
    externalId,
    title,
    modelSlug,
    createdAt: earliestTs || messages[0]?.created_at || capturedAt,
    updatedAt: latestTs || messages[messages.length - 1]?.created_at || capturedAt,
    messages,
    // A complete history response is authoritative: prune old fragmented
    // messages from earlier captures of the same conversation.
    replaceMessages: !truncated,
    metadata: {
      capturedVia: "browser_extension",
      source: "history_api",
      url: meta.url ?? null,
      truncated,
    },
  });
}

function looksLikeGeminiHistory(payload: unknown): boolean {
  if (!Array.isArray(payload)) return false;
  const turns = payload[0];
  if (!Array.isArray(turns) || turns.length === 0) return false;
  return turns.some(
    (turn) =>
      Array.isArray(turn) &&
      Array.isArray(turn[3]) &&
      Array.isArray(turn[3][0]) &&
      (Array.isArray(turn[2]) || typeof turn[3][3] === "string"),
  );
}

function collectProse(value: unknown, out: string[], depth = 0): void {
  if (depth > 12) return;
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (!trimmed) return;
    if (
      (trimmed.startsWith("[") || trimmed.startsWith("{")) &&
      trimmed.length > 2
    ) {
      const nested = tryParseJson(trimmed);
      if (nested !== undefined) {
        collectProse(nested, out, depth + 1);
        return;
      }
    }
    if (isProseText(trimmed)) out.push(trimmed);
    return;
  }
  if (Array.isArray(value)) {
    for (const item of value) collectProse(item, out, depth + 1);
    return;
  }
  if (isRecord(value)) {
    for (const item of Object.values(value)) collectProse(item, out, depth + 1);
  }
}

function extractPrompt(requestBody?: string | null): string {
  if (!requestBody) return "";
  let decoded = requestBody;
  try {
    const params = new URLSearchParams(requestBody);
    const freq = params.get("f.req");
    if (freq) decoded = freq;
  } catch {
    // Not form-encoded; use the raw body.
  }

  const parsed = tryParseJson(decoded.trim());

  // StreamGenerate f.req shape: [null, "<inner JSON string>"] where
  // inner[0] is [prompt, 0, null, ...]. Read it directly so short prompts
  // ("merhaba", "hi") and prompts with symbols are not discarded by the
  // prose heuristic below.
  if (Array.isArray(parsed) && typeof parsed[1] === "string") {
    const inner = tryParseJson(parsed[1]);
    if (inner !== undefined) {
      const innerPrompt = atPath(inner, [0, 0]);
      if (typeof innerPrompt === "string" && innerPrompt.trim()) {
        return innerPrompt.trim().slice(0, 20_000);
      }
      const direct = atPath(inner, [0]);
      if (typeof direct === "string" && direct.trim()) {
        return direct.trim().slice(0, 20_000);
      }
    }
  }

  const candidates: string[] = [];
  if (parsed !== undefined) {
    collectProse(parsed, candidates);
  } else {
    // Some f.req payloads use form encoding inside the JSON string.
    try {
      const params = new URLSearchParams(decoded);
      const inner = params.get("f.req");
      if (inner) {
        const nested = tryParseJson(inner);
        if (nested !== undefined) collectProse(nested, candidates);
      }
    } catch {
      // Ignore malformed request bodies.
    }
  }

  candidates.sort((left, right) => right.length - left.length);
  const prompt = candidates.find((candidate) => candidate.length <= 20_000);
  return prompt ? prompt.trim() : "";
}

interface GeminiTurn {
  id: string;
  texts: Set<string>;
  images: Map<string, IngestAssetRef>;
}

interface GeminiExtraction {
  conversationId: string | null;
  turns: GeminiTurn[];
}

function extractFromPayloads(payloads: unknown[]): GeminiExtraction {
  let conversationId: string | null = null;
  const turns: GeminiTurn[] = [];
  const byId = new Map<string, GeminiTurn>();
  let current: GeminiTurn | null = null;
  let segment = 0;

  const ensureTurn = (id?: string): GeminiTurn => {
    const turnId = id ?? `seg-${++segment}`;
    const existing = byId.get(turnId);
    if (existing) return existing;
    const turn: GeminiTurn = { id: turnId, texts: new Set(), images: new Map() };
    byId.set(turnId, turn);
    turns.push(turn);
    return turn;
  };

  const visit = (value: unknown, depth: number): void => {
    if (depth > 24) return;
    if (typeof value === "string") {
      const trimmed = value.trim();
      if (!trimmed) return;
      if (/^c_[a-z0-9]{4,}$/i.test(trimmed)) {
        if (!conversationId) conversationId = trimmed;
        return;
      }
      if (/^r_[a-z0-9]{4,}$/i.test(trimmed) && trimmed.length <= 64) {
        current = ensureTurn(trimmed);
        return;
      }
      if (/^https?:\/\//i.test(trimmed)) {
        if (isGeminiImageUrl(trimmed)) {
          const target = current ?? ensureTurn();
          const asset = makeAssetRef({
            url: trimmed,
            mimeType: mimeFromUrl(trimmed, "image/png"),
            filename: filenameFromUrl(trimmed),
            assetType: "image",
          });
          if (asset) target.images.set(trimmed, asset);
        }
        return;
      }
      if (isProseText(trimmed)) {
        const target = current ?? ensureTurn();
        target.texts.add(trimmed);
      }
      return;
    }
    if (Array.isArray(value)) {
      for (const item of value) visit(item, depth + 1);
      return;
    }
    if (isRecord(value)) {
      for (const item of Object.values(value)) visit(item, depth + 1);
    }
  };

  for (const payload of payloads) visit(payload, 0);
  return { conversationId, turns };
}

function pickTurnText(turn: GeminiTurn): string {
  const texts = Array.from(turn.texts).sort((left, right) => right.length - left.length);
  if (texts.length === 0) return "";
  const longest = texts[0];
  const threshold = Math.max(16, Math.floor(longest.length * 0.6));
  const parts = texts.filter((text, index) => index === 0 || text.length >= threshold).slice(0, 4);
  // Preserve original payload encounter order when multiple chunks are kept.
  return Array.from(turn.texts)
    .filter((text) => parts.includes(text))
    .join("\n\n")
    .trim();
}

interface StreamCandidate {
  rcid: string;
  text: string;
  images: Map<string, IngestAssetRef>;
  model: string | null;
  order: number;
}

/**
 * Normalize streaming Gemini responses (StreamGenerate / chat frames).
 * Candidate text is cumulative per candidate id, so chunks update one message
 * instead of producing a chain of partial assistant messages.
 */
export function normalizeGeminiStream(
  payloads: unknown[],
  requestBody?: string | null,
  url?: URL,
): IngestConversationPayload | null {
  const prompt = extractPrompt(requestBody);
  let conversationId = "";
  let rid = "";
  let selectedRcid = "";
  let order = 0;
  let sawStructured = false;
  const candidates = new Map<string, StreamCandidate>();

  const visitPart = (part: unknown): void => {
    if (!Array.isArray(part)) return;
    const meta = Array.isArray(part[1]) ? part[1] : null;
    if (meta) {
      if (typeof meta[0] === "string" && /^c_/i.test(meta[0])) conversationId = meta[0];
      if (typeof meta[1] === "string" && /^r_/i.test(meta[1])) rid = meta[1];
      if (typeof meta[2] === "string" && meta[2]) selectedRcid = meta[2];
    }
    if (!Array.isArray(part[4])) return;

    for (const block of part[4] as unknown[]) {
      if (!Array.isArray(block)) continue;
      const rcid = typeof block[0] === "string" ? block[0] : "";
      const text = candidateText(block);
      const blockModel =
        typeof block[21] === "string" && block[21].trim() ? block[21].trim() : null;
      const images = extractImageUrls(block);
      if (!rcid && !text && images.length === 0) continue;
      sawStructured = true;
      const key = rcid || `candidate-${order}`;
      const factory = (): StreamCandidate => ({
        rcid: key,
        text: "",
        images: new Map(),
        model: blockModel,
        order: order++,
      });
      const target = candidates.get(key) ?? factory();
      if (!candidates.has(key)) candidates.set(key, target);
      if (text.length >= target.text.length || !target.text) target.text = text;
      if (!target.model && blockModel) target.model = blockModel;
      for (const imageUrl of images) {
        const asset = makeAssetRef({
          url: fullSizeGeminiImageUrl(imageUrl),
          mimeType: mimeFromUrl(imageUrl, "image/png"),
          filename: filenameFromUrl(imageUrl),
          assetType: "image",
        });
        if (asset) target.images.set(imageUrl, asset);
      }
    }
  };

  for (const payload of payloads) {
    visitPart(payload);
    if (Array.isArray(payload) && Array.isArray(payload[0])) {
      // Some batchexecute frames wrap the part payload one level deeper.
      for (const nested of payload[0] as unknown[]) visitPart(nested);
    }
  }

  let extraction: GeminiExtraction | null = null;
  if (!conversationId) {
    extraction = extractFromPayloads(payloads);
    if (extraction.conversationId) conversationId = extraction.conversationId;
  }

  if (!conversationId) {
    const pagePath =
      typeof window !== "undefined" && window.location ? window.location.pathname : "";
    const pathMatch = (url?.pathname || "").match(/\/app\/([^/?#]+)/) ??
      pagePath.match(/\/app\/([^/?#]+)/);
    if (pathMatch?.[1]) {
      conversationId = pathMatch[1].startsWith("c_") ? pathMatch[1] : `c_${pathMatch[1]}`;
    }
  }
  if (!conversationId) {
    conversationId = `web-gemini-${hashString(
      `${url?.pathname ?? ""}:${prompt.slice(0, 200)}:${JSON.stringify(payloads).slice(0, 512)}`,
    )}`;
  }

  const capturedAt = Date.now();
  const messages: IngestMessage[] = [];
  let previousId: string | null = null;

  if (prompt) {
    const userId = rid ? `u-${rid}` : `prompt-${hashString(`${conversationId}:${prompt}`)}`;
    messages.push(
      makeMessage({
        id: userId,
        parent: null,
        role: "user",
        content: prompt,
        createdAt: capturedAt,
      }),
    );
    previousId = userId;
  }

  let producedAssistant = false;
  if (sawStructured && candidates.size > 0) {
    const ordered = Array.from(candidates.values()).sort((left, right) => left.order - right.order);
    ordered.forEach((candidate, index) => {
      if (!candidate.text && candidate.images.size === 0) return;
      producedAssistant = true;
      const messageId = candidate.rcid.startsWith("candidate-")
        ? rid
          ? `a-${rid}-${index}`
          : `assistant-${index}`
        : `a-${candidate.rcid}`;
      messages.push(
        makeMessage({
          id: messageId,
          parent: previousId,
          role: "assistant",
          content: candidate.text,
          model: candidate.model,
          createdAt: capturedAt + 1 + index,
          assets: Array.from(candidate.images.values()),
        }),
      );
      if (candidate.rcid === selectedRcid) previousId = messageId;
    });
  } else {
    // Older/unknown response shapes: merge all prose into a single assistant
    // message so streamed chunks never become duplicate Assistant bubbles.
    const legacy = extraction ?? extractFromPayloads(payloads);
    const texts: string[] = [];
    const assets: IngestAssetRef[] = [];
    const seenAssets = new Set<string>();
    for (const turn of legacy.turns) {
      const text = pickTurnText(turn);
      if (text && !texts.includes(text)) texts.push(text);
      for (const [urlValue, asset] of turn.images) {
        if (seenAssets.has(urlValue)) continue;
        seenAssets.add(urlValue);
        assets.push(asset);
      }
    }
    const content = texts.join("\n\n").trim();
    if (content || assets.length > 0) {
      producedAssistant = true;
      const messageId = rid
        ? `a-${rid}`
        : `assistant-${hashString(`${conversationId}:${content.slice(0, 96)}`)}`;
      messages.push(
        makeMessage({
          id: messageId,
          parent: previousId,
          role: "assistant",
          content,
          createdAt: capturedAt + 1,
          assets,
        }),
      );
    }
  }

  if (!producedAssistant) return null;

  return finalizePayload({
    platform: "gemini",
    externalId: conversationId,
    title: prompt ? truncateText(prompt, 100) : "",
    createdAt: capturedAt,
    updatedAt: capturedAt + messages.length,
    messages,
    metadata: {
      capturedVia: "browser_extension",
      source: "network",
      url: url?.href ?? null,
    },
  });
}

function geminiHistoryCidFromRequest(requestBody?: string | null): string {
  if (!requestBody) return "";
  let freq = requestBody;
  try {
    const params = new URLSearchParams(requestBody);
    const value = params.get("f.req");
    if (value) freq = value;
  } catch {
    // Raw JSON f.req body.
  }
  const outer = tryParseJson(freq.trim());
  const call = atPath(outer, [0, 0]);
  if (!Array.isArray(call) || typeof call[1] !== "string") return "";
  const args = tryParseJson(call[1]);
  const cid = atPath(args, [0]);
  if (typeof cid !== "string") return "";
  const trimmed = cid.trim();
  if (!/^c_[A-Za-z0-9_-]{4,160}$/i.test(trimmed)) return "";
  return trimmed;
}

export function normalizeBatchexecute(
  bodyText: string,
  url: URL,
  requestBody?: string | null,
): IngestConversationPayload | null {
  const payloads = decodeBatchexecute(bodyText);
  if (payloads.length === 0) return null;

  const rpcids = (url.searchParams.get("rpcids") ?? "")
    .split(",")
    .map((value) => value.trim())
    .filter(Boolean);
  const historyPayload = payloads.find((payload) => looksLikeGeminiHistory(payload));

  if (rpcids.includes("hNvQHb") || historyPayload) {
    const data = historyPayload ?? payloads[0];
    const pathMatch = url.pathname.match(/\/app\/([^/?#]+)/);
    let externalId = "";
    if (pathMatch?.[1]) {
      externalId = pathMatch[1].startsWith("c_") ? pathMatch[1] : `c_${pathMatch[1]}`;
    }
    if (!externalId) externalId = geminiHistoryCidFromRequest(requestBody);
    if (!externalId) {
      try {
        const match = JSON.stringify(data).match(/\bc_[a-z0-9]{4,}\b/i);
        if (match) externalId = match[0];
      } catch {
        // Ignore malformed payloads.
      }
    }
    const payload = normalizeGeminiHistory(data, {
      externalId,
      url: url.href,
      title: takeCachedGeminiTitle(externalId),
      capturedAt: Date.now(),
    });
    return payload;
  }

  if (rpcids.includes("MaZiqc")) return null;

  return normalizeGeminiStream(payloads, requestBody, url);
}

function geminiRoleFor(node: Element, index: number): "user" | "assistant" {
  const tag = node.tagName.toLowerCase();
  if (tag === "user-query") return "user";
  if (tag === "model-response") return "assistant";
  const testId =
    node.getAttribute("data-test-id") ?? node.getAttribute("data-testid") ?? "";
  if (/user|query/i.test(testId)) return "user";
  if (/model|response/i.test(testId)) return "assistant";
  const className = typeof node.className === "string" ? node.className : "";
  if (/query|user/i.test(className)) return "user";
  if (/response|model/i.test(className)) return "assistant";
  return index % 2 === 0 ? "user" : "assistant";
}

function captureFromDom(doc: Document, location: Location): IngestConversationPayload | null {
  let nodes = queryTopLevel(doc, "user-query, model-response");
  if (nodes.length === 0) {
    nodes = queryTopLevel(
      doc,
      '[data-test-id="user-query"], [data-test-id="model-response"], .query-text, .model-response-text, .conversation-turn',
    );
  }
  if (nodes.length === 0) return null;

  const capturedAt = Date.now();
  const messages: IngestMessage[] = [];
  let parent: string | null = null;
  let index = 0;

  for (const node of nodes) {
    if (messages.length >= 500) break;
    const role = geminiRoleFor(node, index);
    let contentRoot: Element | null = null;
    if (role === "assistant") {
      contentRoot =
        node.querySelector(
          ".markdown, message-content, .response-content, .model-response-text, .markdown-main-panel",
        ) ?? node;
    } else {
      contentRoot = node.querySelector(".query-text, .query-content") ?? node;
    }
    const rawText = domText(contentRoot);
    const text = stripLeadingLabels(rawText, [
      "You said",
      "Gemini said",
      "You",
      "Gemini",
      "User",
    ]);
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

  const pathMatch = location.pathname.match(/\/app\/([^/?#]+)/);
  const externalId = pathMatch
    ? pathMatch[1].startsWith("c_")
      ? pathMatch[1]
      : `c_${pathMatch[1]}`
    : domConversationId(location, doc.title || "gemini");
  const title = sanitizeDocumentTitle(doc.title, [/\s*[-|·]\s*Gemini\s*$/i]);

  return finalizePayload({
    platform: "gemini",
    externalId,
    title: title && title.toLowerCase() !== "gemini" ? title : "",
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

// ---- Gemini RPC helpers (list + full history) ------------------------------

export interface GeminiApiEnv {
  origin: string;
  prefix: string;
  at: string;
  bl: string;
  sid: string;
  reqid?: number;
}

const geminiTitleCache = new Map<string, string>();
let geminiReqSeq = 0;

function normalizeGeminiCid(value: string): string {
  const trimmed = value.trim();
  if (!trimmed) return "";
  return trimmed.startsWith("c_") ? trimmed : `c_${trimmed}`;
}

function cacheGeminiTitle(cid: string, title: string): void {
  const normalized = normalizeGeminiCid(cid);
  if (!normalized || !title.trim()) return;
  geminiTitleCache.set(normalized, title.trim());
}

function takeCachedGeminiTitle(cid: string): string {
  const normalized = normalizeGeminiCid(cid);
  return normalized ? geminiTitleCache.get(normalized) ?? "" : "";
}

export function geminiCidFromUrl(rawUrl: string): string {
  try {
    const url = new URL(rawUrl);
    if (url.hostname !== "gemini.google.com") return "";
    const match = url.pathname.match(/^(?:\/u\/\d+)?\/app\/([^/?#]+)\/?$/);
    if (!match?.[1]) return "";
    return normalizeGeminiCid(match[1]);
  } catch {
    return "";
  }
}

function observedGeminiTraffic(
  perf?: Performance | null,
): { bl: string; sid: string; reqid: number } {
  let bl = "";
  let sid = "";
  let reqid = 0;
  try {
    const entries = perf?.getEntriesByType?.("resource") ?? [];
    for (const entry of entries) {
      if (typeof entry.name !== "string") continue;
      if (!/batchexecute|BardChatUi\/data/i.test(entry.name)) continue;
      const params = new URL(entry.name, "https://gemini.google.com").searchParams;
      const entryBl = params.get("bl");
      const entrySid = params.get("f.sid");
      const entryReqid = Number(params.get("_reqid"));
      if (entryBl) bl = entryBl;
      if (entrySid) sid = entrySid;
      if (Number.isFinite(entryReqid) && entryReqid > reqid) reqid = entryReqid;
    }
  } catch {
    // Resource timing can be unavailable or blocked.
  }
  return { bl, sid, reqid };
}

export function buildGeminiApiEnv(
  doc?: Document | null,
  loc?: Location | null,
  perf?: Performance | null,
): GeminiApiEnv {
  // Prefer `window.WIZ_global_data` or script contents instead of serializing
  // the entire `document.documentElement.innerHTML`.
  let at = "";
  let bl = "";
  let sid = "";
  const win = doc?.defaultView as unknown as { WIZ_global_data?: Record<string, unknown> } | null;
  const wiz = win?.WIZ_global_data;
  if (wiz && typeof wiz === "object") {
    if (typeof wiz.SNlM0e === "string") at = wiz.SNlM0e;
    if (typeof wiz.cfb2h === "string") bl = wiz.cfb2h;
    if (typeof wiz.FdrFJe === "string") sid = wiz.FdrFJe;
  }

  let scriptText = "";
  if ((!at || !bl || !sid) && doc) {
    const scripts = doc.scripts ?? doc.querySelectorAll?.("script") ?? [];
    for (let i = 0; i < scripts.length; i += 1) {
      const text = scripts[i]?.textContent ?? "";
      if (text && (text.includes("SNlM0e") || text.includes("cfb2h") || text.includes("FdrFJe"))) {
        scriptText += text + "\n";
      }
    }
    if (!scriptText && doc.documentElement?.innerHTML) {
      // Minimal test doubles may expose `innerHTML` without `scripts`.
      scriptText = doc.documentElement.innerHTML;
    }
  }

  if (!at && scriptText) {
    const atMatch = scriptText.match(/"SNlM0e":"((?:[^"\\]|\\.)*)"/);
    if (atMatch?.[1]) {
      try {
        at = JSON.parse(`"${atMatch[1]}"`) as string;
      } catch {
        at = atMatch[1];
      }
    }
  }
  if (!at && scriptText) {
    const fallback = scriptText.match(/[A-Za-z0-9_-]{20,}:\d{13}/);
    if (fallback) at = fallback[0];
  }

  const observed = observedGeminiTraffic(perf);
  if (!bl) bl = observed.bl;
  if (!sid) sid = observed.sid;
  if (!bl && scriptText) {
    const match = scriptText.match(/"cfb2h":"([^"]+)"/);
    if (match?.[1]) bl = match[1];
  }
  if (!sid && scriptText) {
    const match = scriptText.match(/"FdrFJe":"(-?\d+)"/);
    if (match?.[1]) sid = match[1];
  }

  const origin =
    loc?.origin && loc.origin !== "null" ? loc.origin : "https://gemini.google.com";
  let prefix = "";
  const prefixMatch = (loc?.pathname ?? "").match(/^\/u\/(\d+)(?:\/|$)/);
  if (prefixMatch?.[1] && prefixMatch[1] !== "0") prefix = `/u/${prefixMatch[1]}`;

  return { origin, prefix, at, bl, sid, reqid: observed.reqid };
}

export interface GeminiFetchOptions {
  fetchImpl?: FetchLike;
  env?: Partial<GeminiApiEnv>;
  pageDelayMs?: number;
  maxTurns?: number;
  title?: string;
  timeoutMs?: number;
  retryDelayMs?: number;
}

function resolveGeminiEnv(options?: GeminiFetchOptions): GeminiApiEnv {
  const doc = typeof document !== "undefined" ? document : null;
  const loc =
    typeof window !== "undefined" && window.location ? window.location : null;
  const perf = typeof performance !== "undefined" ? performance : null;
  return { ...buildGeminiApiEnv(doc, loc, perf), ...options?.env };
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function randomUuid(): string {
  try {
    if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
      return crypto.randomUUID().toUpperCase();
    }
  } catch {
    // Fall back to a constant below.
  }
  return "00000000-0000-4000-8000-000000000000";
}

function nextGeminiReqid(env: GeminiApiEnv): number {
  const observed = observedGeminiTraffic(
    typeof performance !== "undefined" ? performance : null,
  ).reqid;
  const floor = Math.max(geminiReqSeq, observed, env.reqid ?? 0);
  const base =
    floor > 0 ? floor + 100_000 : 10_000 + Math.floor(Math.random() * 90_000);
  geminiReqSeq = base;
  return base;
}

/** Decode a batchexecute response and pick a specific RPC's payload. */
export function extractBatchexecutePayload(
  bodyText: string,
  rpcid: string,
): unknown | null {
  const rows: unknown[] = [];
  const collect = (value: unknown): void => {
    if (!Array.isArray(value)) return;
    if (value.length >= 3 && value[0] === "wrb.fr" && typeof value[2] === "string") {
      rows.push(value);
      return;
    }
    for (const item of value) {
      if (Array.isArray(item)) collect(item);
    }
  };

  const cleaned = bodyText.replace(/^\)\]\}'[^\n]*\n?/, "").trim();
  if (!cleaned) return null;

  const whole = tryParseJson(cleaned);
  if (whole !== undefined) collect(whole);
  if (rows.length === 0) {
    const lines = cleaned.split(/\r?\n/);
    let index = 0;
    while (index < lines.length) {
      const trimmed = lines[index].trim();
      index += 1;
      if (!trimmed || /^\d+$/.test(trimmed)) continue;
      let parsed = tryParseJson(trimmed);
      if (parsed === undefined) {
        if (!trimmed.startsWith("[") && !trimmed.startsWith("{")) continue;
        // Pretty-printed JSON arrays span multiple lines.
        let combined = trimmed;
        while (index < lines.length && combined.length < 8_000_000) {
          const next = lines[index].trim();
          if (/^\d+$/.test(next)) break;
          combined += next;
          index += 1;
          parsed = tryParseJson(combined);
          if (parsed !== undefined) break;
        }
      }
      if (parsed !== undefined) collect(parsed);
    }
  }

  const match = rows.find(
    (row) => Array.isArray(row) && row[1] === rpcid && typeof row[2] === "string",
  );
  const target = match ?? rows[0];
  if (!Array.isArray(target) || typeof target[2] !== "string") return null;
  return tryParseJson(target[2]) ?? null;
}

async function geminiRpc(
  rpcid: string,
  args: unknown,
  sourcePath: string,
  env: GeminiApiEnv,
  fetchImpl: FetchLike,
  options: GeminiFetchOptions = {},
): Promise<unknown | null> {
  if (!env.at) return null;
  const body =
    `f.req=${encodeURIComponent(
      JSON.stringify([[[rpcid, JSON.stringify(args), null, "generic"]]]),
    )}&at=${encodeURIComponent(env.at)}`;
  const timeoutMs = options.timeoutMs ?? 25_000;
  const attempts = 2;

  for (let attempt = 0; attempt < attempts; attempt += 1) {
    const params = new URLSearchParams({
      rpcids: rpcid,
      "source-path": `${env.prefix}${sourcePath}`,
      hl: "en",
      _reqid: String(nextGeminiReqid(env)),
      rt: "c",
    });
    if (env.bl) params.set("bl", env.bl);
    if (env.sid) params.set("f.sid", env.sid);

    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), timeoutMs);
    try {
      const response = await fetchImpl(
        `${env.origin}${env.prefix}/_/BardChatUi/data/batchexecute?${params.toString()}`,
        {
          method: "POST",
          credentials: "include",
          cache: "no-store",
          signal: controller.signal,
          headers: {
            "Content-Type": "application/x-www-form-urlencoded;charset=utf-8",
            "X-Same-Domain": "1",
            "x-goog-ext-73010989-jspb": "[0]",
            "x-goog-ext-73010990-jspb": "[0,0,0]",
            "x-goog-ext-525001261-jspb": `[1,null,null,null,null,null,null,null,[4,5,6,8],null,null,null,null,null,3,1,"${randomUuid()}"]`,
          },
          body,
        },
      );
      if (response.ok) {
        const text = await response.text();
        const payload = extractBatchexecutePayload(text, rpcid);
        if (payload !== null) return payload;
      }
    } catch {
      // Retry once on network/abort errors; transient Google failures recover.
    } finally {
      clearTimeout(timer);
    }
    if (attempt < attempts - 1) await sleep(options.retryDelayMs ?? 450);
  }
  return null;
}

/**
 * Enumerate every Gemini conversation through the `MaZiqc` list RPC. Returns
 * an empty list when the page session token is unavailable so callers can fall
 * back to DOM link scanning.
 */
export async function listGeminiConversationUrls(
  baseHref: string,
  options: GeminiFetchOptions = {},
): Promise<string[]> {
  let base: URL;
  try {
    base = new URL(baseHref);
  } catch {
    return [];
  }
  const env = resolveGeminiEnv(options);
  env.origin = base.origin;
  const prefixMatch = base.pathname.match(/^\/u\/(\d+)(?:\/|$)/);
  if (prefixMatch?.[1] && prefixMatch[1] !== "0") env.prefix = `/u/${prefixMatch[1]}`;
  if (!env.at) return [];

  const doFetch: FetchLike =
    options.fetchImpl ?? ((input, init) => fetch(input, init));
  const urls: string[] = [];
  const seen = new Set<string>();
  let cursor = "";
  const pageDelay = options.pageDelayMs ?? 180;

  for (let page = 0; page < 100 && urls.length < 1000; page += 1) {
    const data = await geminiRpc(
      "MaZiqc",
      [20, cursor || null, [0, null, 1]],
      "/app",
      env,
      doFetch,
      options,
    ).catch(() => null);
    if (!Array.isArray(data)) break;
    const entries = Array.isArray(data[2]) ? data[2] : [];
    let added = 0;
    for (const entry of entries) {
      if (!Array.isArray(entry)) continue;
      const rawId = typeof entry[0] === "string" ? entry[0].replace(/^c_/, "") : "";
      const title = typeof entry[1] === "string" ? entry[1] : "";
      if (!rawId || !/^[A-Za-z0-9_-]{4,160}$/.test(rawId)) continue;
      const accountPrefix = base.pathname.match(/^\/u\/\d+/)?.[0] ?? "";
      const canonical = conversationUrlFromHref(
        "gemini",
        `${base.origin}${accountPrefix}/app/${rawId}`,
        baseHref,
      );
      if (!canonical || seen.has(canonical)) continue;
      seen.add(canonical);
      urls.push(canonical);
      cacheGeminiTitle(rawId, title);
      added += 1;
      if (urls.length >= 1000) break;
    }
    const next = typeof data[1] === "string" ? data[1] : "";
    if (!next || next === cursor || entries.length === 0) break;
    cursor = next;
    await sleep(pageDelay);
  }
  return urls;
}

/** Fetch the complete conversation history for one Gemini URL/cid. */
export async function fetchGeminiConversationPayload(
  rawUrl: string,
  options: GeminiFetchOptions = {},
): Promise<IngestConversationPayload | null> {
  const cid = geminiCidFromUrl(rawUrl);
  if (!cid) return null;
  let url: URL;
  try {
    url = new URL(rawUrl);
  } catch {
    return null;
  }
  const env = resolveGeminiEnv(options);
  if (options.env?.origin) env.origin = options.env.origin;
  if (!env.at) return null;

  const doFetch: FetchLike =
    options.fetchImpl ?? ((input, init) => fetch(input, init));
  const sourcePath = `/app/${cid.replace(/^c_/, "")}`;
  const allTurns: unknown[] = [];
  let cursor: string | null = null;
  let truncated = false;
  const pageSize = options.maxTurns ?? 1000;

  for (let page = 0; page < 50; page += 1) {
    const data: unknown = await geminiRpc(
      "hNvQHb",
      [cid, pageSize, cursor, 1, [0], [4], null, 1],
      sourcePath,
      env,
      doFetch,
      options,
    ).catch(() => null);
    if (!Array.isArray(data)) {
      if (page === 0) return null;
      truncated = true;
      break;
    }
    const turns = Array.isArray(data[0]) ? data[0] : [];
    if (turns.length === 0) break;
    allTurns.push(...turns);
    const nextCursor: string | null =
      typeof data[1] === "string" && data[1].length > 0 ? data[1] : null;
    if (!nextCursor || nextCursor === cursor) {
      truncated = false;
      break;
    }
    cursor = nextCursor;
    truncated = page === 49;
  }
  if (allTurns.length === 0) return null;
  const mergedData = [allTurns, truncated ? cursor : null];

  let title = options.title ?? takeCachedGeminiTitle(cid);
  if (!title && typeof window !== "undefined" && window.location) {
    const currentCid = geminiCidFromUrl(window.location.href);
    if (currentCid === cid && typeof document !== "undefined") {
      const pageTitle = sanitizeDocumentTitle(document.title ?? "", [
        /\s*[-|·]\s*Gemini\s*$/i,
      ]);
      if (pageTitle && pageTitle.toLowerCase() !== "gemini") title = pageTitle;
    }
  }
  return normalizeGeminiHistory(mergedData, {
    externalId: cid,
    url: url.href,
    title,
    capturedAt: Date.now(),
  });
}

export const geminiAdapter: Adapter = {
  platform: "gemini",
  matchesNetwork(url, method) {
    if (method.toUpperCase() !== "POST") return false;
    const target = `${url.hostname}${url.pathname}`;
    return /gemini\.google\.com/i.test(target) && /batchexecute|BardChatUi\/data/i.test(target);
  },
  parseNetwork(url, bodyText, _contentType, requestBody) {
    try {
      const payload = normalizeBatchexecute(bodyText, url, requestBody);
      if (!payload) return [];
      return [payload];
    } catch {
      return [];
    }
  },
  captureFromDom,
  fetchConversationByUrl(url) {
    return fetchGeminiConversationPayload(url);
  },
};
