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
  /**
   * Optional direct fetch of a complete conversation using the provider's own
   * API from the active tab. Returns null when unavailable so callers can fall
   * back to tab-based capture or DOM extraction.
   */
  fetchConversationByUrl?(
    url: string,
  ): Promise<IngestConversationPayload | null>;
}

export const PAGE_MESSAGE_SOURCE = "chatistory-extension";
export const PAGE_CAPTURE_TYPE = "capture";
