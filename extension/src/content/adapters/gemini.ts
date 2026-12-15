import type {
  IngestAssetRef,
  IngestConversationPayload,
  IngestMessage,
} from "@chatistory/shared";
import type { Adapter } from "./types";
import {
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
  if (host === "lh3.googleusercontent.com" || host === "lh4.googleusercontent.com" || host === "lh5.googleusercontent.com") {
    if (/^\/a\//.test(parsed.pathname) || parsed.pathname.includes("/a-/")) return false;
    return true;
  }
  if (host.endsWith(".googleusercontent.com") || host.endsWith(".ggpht.com")) {
    return true;
  }
  return /\.(png|jpe?g|webp|gif|avif)(\?|#|$)/i.test(parsed.pathname);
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

  const candidates: string[] = [];
  const parsed = tryParseJson(decoded.trim());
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

export function normalizeBatchexecute(
  bodyText: string,
  url: URL,
  requestBody?: string | null,
): IngestConversationPayload | null {
  const payloads = decodeBatchexecute(bodyText);
  if (payloads.length === 0) return null;

  const extraction = extractFromPayloads(payloads);
  const prompt = extractPrompt(requestBody);

  let externalId = extraction.conversationId;
  if (!externalId) {
    const match = bodyText.match(/\bc_[a-z0-9]{4,}\b/i);
    if (match) externalId = match[0];
  }
  if (!externalId) {
    externalId = `web-gemini-${hashString(
      `${url.pathname}:${prompt.slice(0, 200)}:${bodyText.slice(0, 512)}`,
    )}`;
  }

  const capturedAt = Date.now();
  const messages: IngestMessage[] = [];
  let previousId: string | null = null;

  if (prompt) {
    const userId = `prompt-${hashString(`${externalId}:${prompt}`)}`;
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
  let index = 0;
  for (const turn of extraction.turns) {
    const text = pickTurnText(turn);
    const assets = dedupeAssets(Array.from(turn.images.values()));
    if (!text && assets.length === 0) continue;
    producedAssistant = true;
    index += 1;
    const messageId = turn.id.startsWith("r_") ? turn.id : `assistant-${index}`;
    messages.push(
      makeMessage({
        id: messageId,
        parent: previousId,
        role: "assistant",
        content: text,
        createdAt: capturedAt + index,
        assets,
      }),
    );
    previousId = messageId;
  }

  if (!producedAssistant) {
    // A response carrying only an extracted prompt is not enough to capture.
    return null;
  }

  return finalizePayload({
    platform: "gemini",
    externalId,
    title: prompt ? truncateText(prompt, 100) : "",
    createdAt: capturedAt,
    updatedAt: capturedAt + index,
    messages,
    metadata: {
      capturedVia: "browser_extension",
      source: "network",
      url: url.href,
    },
  });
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
    ? pathMatch[1]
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
};
