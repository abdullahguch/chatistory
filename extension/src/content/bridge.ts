import type { IngestConversationPayload } from "@chatistory/shared";
import type { IngestResult } from "../shared";

/** Forward a normalized payload to the extension service worker. */
export async function sendIngestDetailed(
  payload: IngestConversationPayload,
): Promise<IngestResult> {
  try {
    const response: unknown = await chrome.runtime.sendMessage({
      type: "chatistory:ingest",
      payload,
    });
    if (response && typeof response === "object" && "ok" in response) {
      return response as IngestResult;
    }
    return { ok: false, error: "No response from the Chatistory background worker." };
  } catch (error: unknown) {
    return {
      ok: false,
      error: error instanceof Error ? error.message : String(error),
    };
  }
}

export async function sendIngest(payload: IngestConversationPayload): Promise<boolean> {
  const result = await sendIngestDetailed(payload);
  return result.ok;
}
