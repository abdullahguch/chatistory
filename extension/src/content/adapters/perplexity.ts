import type { IngestConversationPayload } from "@chatistory/shared";
import type { Adapter } from "./types";
import { asArray, asString, hashString, isRecord } from "./util";
import {
  buildTurnPayload,
  captureDomConversation,
  cleanTitle,
  extractPromptText,
  finalizeWebPayload,
  mergeCumulativeText,
  normalizeWebMessages,
  parseJsonLines,
  requestRecord,
  toEpochMillis,
  tryParseJson,
} from "./web";

/**
 * Perplexity threads are a parent-linked list of entries: the user turn keeps
 * the prompt in `query_str` and the answer lives in `blocks[].markdown_block`.
 */
function entryRecords(raw: unknown): Record<string, unknown>[] {
  if (!isRecord(raw)) return [];
  return asArray(raw.entries).filter(isRecord);
}

function blockContent(blocks: unknown): unknown[] {
  const parts: unknown[] = [];
  for (const block of asArray(blocks)) {
    if (!isRecord(block)) continue;
    const markdown = isRecord(block.markdown_block) ? block.markdown_block : null;
    if (markdown) {
      const answer = asString(markdown.answer);
      if (answer) parts.push({ type: "text", text: answer });
      for (const chunk of asArray(markdown.chunks)) {
        if (typeof chunk === "string") {
          if (chunk.trim()) parts.push({ type: "text", text: chunk });
        } else if (isRecord(chunk)) {
          const text = asString(chunk.markdown) || asString(chunk.text);
          if (text) parts.push({ type: "text", text });
        }
      }
    }
    const media = isRecord(block.media_block) ? block.media_block : null;
    if (media) {
      for (const item of asArray(media.media_items ?? media.items)) {
        if (!isRecord(item)) continue;
        const url = asString(item.url) || asString(item.image_url);
        if (url) parts.push({ type: "image", image_url: { url } });
      }
    }
    const text = asString(block.text);
    if (text) parts.push({ type: "text", text });
  }
  return parts;
}

function threadMessages(raw: unknown): Record<string, unknown>[] {
  const records: Record<string, unknown>[] = [];
  let previousId: string | null = null;
  for (const entry of entryRecords(raw)) {
    const id =
      asString(entry.entry_uuid) ||
      asString(entry.uuid) ||
      asString(entry.id);
    if (!id) continue;
    const queryStr = typeof entry.query_str === "string" ? entry.query_str.trim() : "";
    const blocks = blockContent(entry.blocks);
    const fallbackAnswer =
      typeof entry.answer === "string" && entry.answer.trim()
        ? [{ type: "text", text: entry.answer }]
        : typeof entry.text === "string" && entry.text.trim()
          ? [{ type: "text", text: entry.text }]
          : [];
    const answerContent = blocks.length > 0 ? blocks : fallbackAnswer;
    const parent =
      asString(entry.parent_uuid) ||
      asString(entry.parent_entry_uuid) ||
      asString(entry.parent_id) ||
      previousId ||
      null;
    const createdAt = entry.entry_created_datetime ?? entry.created_at ?? entry.timestamp;

    if (queryStr && answerContent.length > 0) {
      const userId = `${id}-user`;
      const assistantId = `${id}-assistant`;
      records.push({
        id: userId,
        parent_id: parent,
        role: "user",
        content: queryStr,
        created_at: createdAt,
        model: entry.model,
      });
      records.push({
        id: assistantId,
        parent_id: userId,
        role: "assistant",
        content: answerContent,
        created_at: createdAt,
        model: entry.model,
      });
      previousId = assistantId;
    } else if (queryStr) {
      records.push({
        id,
        parent_id: parent,
        role: "user",
        content: queryStr,
        created_at: createdAt,
        model: entry.model,
      });
      previousId = id;
    } else if (answerContent.length > 0) {
      records.push({
        id,
        parent_id: parent,
        role: "assistant",
        content: answerContent,
        created_at: createdAt,
        model: entry.model,
      });
      previousId = id;
    }
  }
  return records;
}

/** `GET /api/thread/<id>` history payload. */
export function normalizeThread(
  raw: unknown,
  fallbackId?: string,
): IngestConversationPayload | null {
  if (!isRecord(raw)) return null;
  const records = threadMessages(raw);
  if (records.length === 0) return null;

  const externalId =
    asString(raw.thread_id) ||
    asString(raw.id) ||
    asString(fallbackId) ||
    "";
  if (!externalId) return null;

  const messages = normalizeWebMessages(records, {
    idPrefix: `${externalId}-msg`,
  });
  if (messages.length === 0) return null;

  const thread = isRecord(raw.thread) ? raw.thread : {};
  const title = cleanTitle(
    raw.thread_title ?? thread.title ?? raw.title ?? raw.query_str,
  );
  const model = asString(raw.model) || asString(thread.model) || null;

  return finalizeWebPayload({
    platform: "perplexity",
    externalId,
    title,
    modelSlug: model,
    createdAt: messages[0]?.created_at ?? 0,
    updatedAt: toEpochMillis(raw.updated_at ?? thread.updated_at, 0),
    messages,
    metadata: { source: "perplexity" },
  });
}

/**
 * `POST /rest/sse/perplexity_ask` streams the growing answer in `text` (the
 * full answer so far), so the last non-empty value wins.
 */
export function normalizeAskStream(
  bodyText: string,
  url: URL,
  requestBody?: string | null,
): IngestConversationPayload | null {
  let answer = "";
  let thinking = "";
  let backendId = "";
  let model = "";

  for (const value of parseJsonLines(bodyText)) {
    if (!isRecord(value)) continue;
    if (typeof value.text === "string" && value.text) {
      const maybeSteps = tryParseJson(value.text.trim());
      if (Array.isArray(maybeSteps)) {
        for (const step of maybeSteps) {
          if (!isRecord(step)) continue;
          const stepContent = isRecord(step.content) ? step.content : null;
          if (stepContent && typeof stepContent.answer === "string") {
            const inner = tryParseJson(stepContent.answer.trim());
            if (isRecord(inner) && typeof inner.answer === "string") {
              answer = mergeCumulativeText(answer, inner.answer);
            } else {
              answer = mergeCumulativeText(answer, stepContent.answer);
            }
          } else if (typeof step.answer === "string") {
            answer = mergeCumulativeText(answer, step.answer);
          }
        }
      } else {
        answer = mergeCumulativeText(answer, value.text);
      }
    }
    if (typeof value.answer === "string" && value.answer) {
      answer = mergeCumulativeText(answer, value.answer);
    }
    const blockParts = blockContent(value.blocks);
    if (blockParts.length > 0) {
      const combined = blockParts
        .filter((part): part is { text: string } => isRecord(part) && typeof part.text === "string")
        .map((part) => part.text)
        .join("");
      if (combined.trim()) answer = mergeCumulativeText(answer, combined);
    }
    const step = isRecord(value.step) ? value.step : null;
    if (step && typeof step.text === "string") {
      thinking = mergeCumulativeText(thinking, step.text);
    }
    backendId =
      asString(value.backend_uuid) ||
      asString(value.thread_id) ||
      backendId;
    if (isRecord(value.params)) model = asString(value.params.model_preference) || model;
  }
  if (!answer && !thinking) return null;

  const request = requestRecord(requestBody);
  const params = isRecord(request.params) ? request.params : {};
  const externalId =
    backendId ||
    asString(request.frontend_uuid) ||
    asString(request.thread_id) ||
    `web-perplexity-${hashString(`${url.pathname}:${bodyText.slice(0, 256)}`)}`;

  return buildTurnPayload({
    platform: "perplexity",
    externalId,
    prompt: extractPromptText(requestBody),
    answer,
    thinking,
    modelSlug: model || asString(params.model_preference) || null,
    metadata: { source: "perplexity" },
  });
}

function captureFromDom(
  doc: Document,
  location: Location,
): IngestConversationPayload | null {
  return captureDomConversation(doc, location, {
    platform: "perplexity",
    idPattern: /\/(?:search|thread)\/([0-9a-zA-Z-]{8,})/,
    titleSuffixes: [/\s*[-|·]\s*Perplexity\s*$/i],
    seed: "perplexity",
  });
}

export const perplexityAdapter: Adapter = {
  platform: "perplexity",
  matchesNetwork(url, method) {
    const upper = method.toUpperCase();
    if (upper === "GET") {
      return /^\/(?:api|rest)\/thread\/[^/?#]+\/?$/.test(url.pathname);
    }
    if (upper === "POST") {
      return /^\/rest\/sse\/perplexity_ask\/?$/.test(url.pathname);
    }
    return false;
  },
  parseNetwork(url, bodyText, _contentType, requestBody) {
    try {
      if (/perplexity_ask/.test(url.pathname)) {
        const payload = normalizeAskStream(bodyText, url, requestBody);
        return payload ? [payload] : [];
      }
      const match = url.pathname.match(/\/(?:api|rest)\/thread\/([^/?#]+)/);
      const parsed = tryParseJson(bodyText.trim());
      if (parsed === undefined) return [];
      const payload = normalizeThread(parsed, match?.[1]);
      return payload ? [payload] : [];
    } catch {
      return [];
    }
  },
  captureFromDom,
};
