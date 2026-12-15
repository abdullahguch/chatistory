import type { IngestConversationPayload, Platform } from "@chatistory/shared";

export interface Adapter {
  platform: Platform;
  /** Whether a network response from this URL should be inspected. */
  matchesNetwork(url: URL, method: string): boolean;
  /** Convert a raw response body into zero or more canonical payloads. */
  parseNetwork(
    url: URL,
    bodyText: string,
    contentType: string,
    requestBody?: string | null,
  ): IngestConversationPayload[];
  /** Best-effort capture of the currently rendered conversation. */
  captureFromDom(doc: Document, location: Location): IngestConversationPayload | null;
}

export const PAGE_MESSAGE_SOURCE = "chatistory-extension";
export const PAGE_CAPTURE_TYPE = "capture";
