/**
 * Bulk capture orchestration.
 *
 * The active platform tab hands over a list of conversation URLs discovered
 * from its history sidebar (or the platform's list API). The service worker
 * then visits each URL sequentially in an inactive tab, waits for the page to
 * load, and asks the content script for a capture. Network hooks usually
 * ingest the conversation on load; the DOM capture request is a fallback for
 * providers whose network response shape is not recognized.
 */
import {
  conversationUrlFromHref,
  isWebPlatform,
  platformFromUrl,
  type BulkJobStatus,
  type BulkStartResponse,
  type ExtensionPlatform,
  type IngestResult,
} from "./shared";

const BULK_STATUS_KEY = "bulkStatus";
const JOB_SESSION_KEY = "bulkJob";
const KEEPALIVE_PORT = "chatistory-bulk-keepalive";
const MAX_URLS = 1000;
const MAX_FAILURES = 10;
const TAB_LOAD_TIMEOUT_MS = 25_000;
const SETTLE_MS = 2600;
const CAPTURE_ATTEMPTS = 4;
const CAPTURE_RETRY_MS = 1300;
const API_DELAY_MS = 220;

interface BulkTiming {
  tabLoadTimeoutMs: number;
  settleMs: number;
  captureAttempts: number;
  captureRetryMs: number;
  apiDelayMs: number;
}

let timing: BulkTiming = {
  tabLoadTimeoutMs: TAB_LOAD_TIMEOUT_MS,
  settleMs: SETTLE_MS,
  captureAttempts: CAPTURE_ATTEMPTS,
  captureRetryMs: CAPTURE_RETRY_MS,
  apiDelayMs: API_DELAY_MS,
};

interface PersistedJob {
  id: string;
  platform: ExtensionPlatform;
  urls: string[];
  index: number;
  captured: number;
  skipped: number;
  failed: number;
  failures: string[];
  startedAt: number;
  sourceTabId?: number;
  pendingTabId?: number;
  cancelled?: boolean;
}

let activeJob: PersistedJob | null = null;
let activeRun: Promise<void> | null = null;
let cancelRequested = false;
let currentTabId: number | null = null;
let currentRunId = 0;

async function writeStatus(status: BulkJobStatus): Promise<void> {
  try {
    await chrome.storage.local.set({ [BULK_STATUS_KEY]: status });
  } catch {
    // Status reporting is best effort.
  }
}

async function persistJob(job: PersistedJob): Promise<void> {
  try {
    await chrome.storage.session.set({ [JOB_SESSION_KEY]: job });
  } catch {
    // Session persistence is best effort.
  }
}

async function clearPersistedJob(): Promise<void> {
  try {
    await chrome.storage.session.remove(JOB_SESSION_KEY);
  } catch {
    // Session persistence is best effort.
  }
}

function buildStatus(
  job: PersistedJob,
  state: BulkJobStatus["state"],
  error?: string,
): BulkJobStatus {
  const total = job.urls.length;
  return {
    state,
    platform: job.platform,
    total,
    processed: Math.min(job.index, total),
    captured: job.captured,
    skipped: job.skipped,
    failed: job.failed,
    currentUrl: state === "running" ? job.urls[job.index] : undefined,
    startedAt: job.startedAt,
    finishedAt: state === "running" ? undefined : Date.now(),
    error,
    failures: job.failures.slice(-3),
  };
}

function shortUrl(rawUrl: string): string {
  try {
    const url = new URL(rawUrl);
    return url.pathname.length > 1 ? url.pathname : url.hostname;
  } catch {
    return rawUrl.slice(0, 60);
  }
}

function normalizeBulkUrls(platform: ExtensionPlatform, rawUrls: unknown[]): string[] {
  const urls: string[] = [];
  const seen = new Set<string>();
  for (const raw of rawUrls) {
    if (typeof raw !== "string") continue;
    const canonical = conversationUrlFromHref(platform, raw, raw);
    if (!canonical) continue;
    if (platformFromUrl(canonical) !== platform) continue;
    if (seen.has(canonical)) continue;
    seen.add(canonical);
    urls.push(canonical);
    if (urls.length >= MAX_URLS) break;
  }
  return urls;
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => {
    const startedAt = Date.now();
    const tick = (): void => {
      if (cancelRequested || Date.now() - startedAt >= ms) {
        resolve();
        return;
      }
      setTimeout(tick, Math.min(200, ms));
    };
    setTimeout(tick, Math.min(200, ms));
  });
}

async function safeRemoveTab(tabId: number): Promise<void> {
  try {
    await chrome.tabs.remove(tabId);
  } catch {
    // The user or the browser may already have closed the tab.
  }
}

function waitForTabLoad(tabId: number, timeoutMs = timing.tabLoadTimeoutMs): Promise<void> {
  return new Promise((resolve) => {
    let settled = false;
    const finish = (): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      chrome.tabs.onUpdated.removeListener(onUpdated);
      chrome.tabs.onRemoved.removeListener(onRemoved);
      resolve();
    };
    const onUpdated = (
      id: number,
      changeInfo: { status?: string },
    ): void => {
      if (id === tabId && changeInfo.status === "complete") finish();
    };
    const onRemoved = (id: number): void => {
      if (id === tabId) finish();
    };
    const timer = setTimeout(finish, timeoutMs);
    chrome.tabs.onUpdated.addListener(onUpdated);
    chrome.tabs.onRemoved.addListener(onRemoved);
    chrome.tabs
      .get(tabId)
      .then((tab) => {
        if (tab.status === "complete") finish();
      })
      .catch(() => finish());
  });
}

async function requestTabCapture(tabId: number): Promise<IngestResult | null> {
  try {
    const response: unknown = await chrome.tabs.sendMessage(tabId, {
      type: "chatistory:capture",
      skipIfNetworkCaptured: true,
    });
    if (response && typeof response === "object") return response as IngestResult;
  } catch {
    // Content script may still be loading or the tab navigated away.
  }
  return null;
}

async function requestTabUrlCapture(
  tabId: number,
  platform: ExtensionPlatform,
  url: string,
): Promise<IngestResult | null> {
  try {
    const response: unknown = await chrome.tabs.sendMessage(tabId, {
      type: "chatistory:capture-url",
      platform,
      url,
    });
    if (response && typeof response === "object") return response as IngestResult;
  } catch {
    // The source tab may have been closed or reloaded.
  }
  return null;
}

async function runJob(job: PersistedJob): Promise<void> {
  let state: BulkJobStatus["state"] = "done";
  let jobError: string | undefined;
  try {
    if (typeof job.pendingTabId === "number") {
      await safeRemoveTab(job.pendingTabId);
      job.pendingTabId = undefined;
    }

    while (job.index < job.urls.length) {
      if (cancelRequested) {
        state = "cancelled";
        break;
      }
      const url = job.urls[job.index];
      await writeStatus(buildStatus(job, "running"));

      let tabId: number | null = null;
      let captured = false;
      let failureMessage = "No conversation was captured";

      // Prefer the content script's direct history API fetch from the active
      // platform tab: complete conversation tree, no background tabs, no
      // virtualized DOM truncation.
      if (job.sourceTabId !== undefined) {
        const direct = await requestTabUrlCapture(job.sourceTabId, job.platform, url);
        if (direct?.ok && direct.viaApi) {
          captured = true;
          if (!direct.duplicate) {
            job.captured += 1;
          } else {
            job.skipped += 1;
          }
          job.index += 1;
          await persistJob(job);
          await writeStatus(buildStatus(job, "running"));
          if (job.index < job.urls.length && !cancelRequested) {
            await delay(timing.apiDelayMs);
          }
          continue;
        }
        if (direct && direct.ok === false && direct.unsupported !== true) {
          // The content script reached the bridge but the capture failed;
          // surface the real error instead of opening a doomed background tab.
          failureMessage = (direct.error ?? failureMessage).slice(0, 140);
          job.failed += 1;
          if (job.failures.length < MAX_FAILURES) {
            job.failures.push(`${shortUrl(url)} — ${failureMessage}`);
          }
          job.index += 1;
          await persistJob(job);
          await writeStatus(buildStatus(job, "running"));
          if (job.index < job.urls.length && !cancelRequested) {
            await delay(timing.apiDelayMs);
          }
          continue;
        }
      }

      try {
        const tab = await chrome.tabs.create({ url, active: false });
        tabId = tab.id ?? null;
        if (tabId === null) throw new Error("Could not open a background tab.");
        currentTabId = tabId;
        job.pendingTabId = tabId;
        await persistJob(job);

        await waitForTabLoad(tabId);
        if (!cancelRequested) await delay(timing.settleMs);

        let result: IngestResult | null = null;
        for (let attempt = 0; attempt < timing.captureAttempts; attempt += 1) {
          if (cancelRequested) break;
          result = await requestTabCapture(tabId);
          if (result?.ok) break;
          if (attempt < timing.captureAttempts - 1) await delay(timing.captureRetryMs);
        }

        if (cancelRequested) {
          state = "cancelled";
        } else if (result?.ok) {
          captured = true;
          if (result.viaNetwork || !result.duplicate) {
            job.captured += 1;
          } else {
            job.skipped += 1;
          }
        } else if (result?.error) {
          failureMessage = result.error.slice(0, 140);
        }
      } catch (error: unknown) {
        if (cancelRequested) {
          state = "cancelled";
        } else {
          failureMessage =
            error instanceof Error ? error.message.slice(0, 140) : String(error).slice(0, 140);
        }
      } finally {
        if (tabId !== null) await safeRemoveTab(tabId);
        currentTabId = null;
        job.pendingTabId = undefined;
      }

      if (!captured && state !== "cancelled" && !cancelRequested) {
        job.failed += 1;
        if (job.failures.length < MAX_FAILURES) {
          job.failures.push(`${shortUrl(url)} — ${failureMessage}`);
        }
      }
      job.index += 1;
      await persistJob(job);
      await writeStatus(buildStatus(job, cancelRequested ? "cancelled" : "running"));

      if (state === "cancelled" || cancelRequested) {
        state = "cancelled";
        break;
      }
    }
  } catch (error: unknown) {
    state = "error";
    jobError = error instanceof Error ? error.message : String(error);
  } finally {
    await clearPersistedJob();
    await writeStatus(buildStatus(job, state, jobError));
    if (job.sourceTabId !== undefined) {
      try {
        await chrome.tabs.sendMessage(job.sourceTabId, { type: "chatistory:bulk-done" });
      } catch {
        // The originating tab may have been closed.
      }
    }
  }
}

function launchJob(job: PersistedJob): void {
  const runId = ++currentRunId;
  activeJob = job;
  cancelRequested = false;
  const run = runJob(job).catch(() => undefined);
  activeRun = run;
  void run.finally(() => {
    if (runId !== currentRunId) return;
    activeJob = null;
    activeRun = null;
    cancelRequested = false;
    currentTabId = null;
  });
}

async function resumePersistedJob(): Promise<void> {
  if (activeRun || cancelRequested) return;
  try {
    const stored = await chrome.storage.session.get(JOB_SESSION_KEY);
    const job = stored[JOB_SESSION_KEY] as PersistedJob | undefined;
    if (!job || typeof job !== "object") return;
    if (!isWebPlatform(job.platform) || !Array.isArray(job.urls)) return;
    if (job.cancelled) {
      await clearPersistedJob();
      await markStuckStatusCancelled();
      return;
    }
    if (job.index >= job.urls.length) {
      await clearPersistedJob();
      await writeStatus(buildStatus(job, "done"));
      return;
    }
    if (activeRun) return;
    launchJob(job);
  } catch {
    // Ignore unreadable session state.
  }
}

async function markStuckStatusCancelled(): Promise<void> {
  try {
    const stored = await chrome.storage.local.get(BULK_STATUS_KEY);
    const status = stored[BULK_STATUS_KEY] as BulkJobStatus | undefined;
    if (status && status.state === "running") {
      await writeStatus({
        ...status,
        state: "cancelled",
        finishedAt: Date.now(),
        currentUrl: undefined,
      });
    }
  } catch {
    // Status repair is best effort.
  }
}

export function installBulkCapture(overrides?: Partial<BulkTiming>): void {
  if (overrides) timing = { ...timing, ...overrides };
  chrome.runtime.onMessage.addListener(
    (
      message: unknown,
      sender: chrome.runtime.MessageSender,
      sendResponse: (response: BulkStartResponse | { ok: boolean }) => void,
    ) => {
      if (!message || typeof message !== "object") return false;
      const record = message as { type?: unknown; platform?: unknown; urls?: unknown };
      if (record.type === "chatistory:bulk-start") {
        if (!isWebPlatform(record.platform) || !Array.isArray(record.urls)) {
          sendResponse({ ok: false, error: "Invalid bulk capture request." });
          return false;
        }
        if (activeRun) {
          sendResponse({
            ok: false,
            error: "A bulk capture is already running. Cancel it or wait for it to finish.",
          });
          return false;
        }
        const urls = normalizeBulkUrls(record.platform, record.urls);
        if (urls.length === 0) {
          sendResponse({ ok: false, error: "No valid conversation links were found." });
          return false;
        }
        const job: PersistedJob = {
          id: `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`,
          platform: record.platform,
          urls,
          index: 0,
          captured: 0,
          skipped: 0,
          failed: 0,
          failures: [],
          startedAt: Date.now(),
          sourceTabId: sender.tab?.id,
        };
        void persistJob(job);
        launchJob(job);
        void writeStatus(buildStatus(job, "running"));
        sendResponse({ ok: true, total: urls.length });
        return false;
      }

      if (record.type === "chatistory:bulk-cancel") {
        cancelRequested = true;
        if (currentTabId !== null) void safeRemoveTab(currentTabId);
        if (activeJob) {
          const cancelledJob = { ...activeJob, cancelled: true };
          void chrome.storage.session
            .set({ [JOB_SESSION_KEY]: cancelledJob })
            .catch(() => undefined);
        } else {
          // The worker may have been restarted; mark any persisted job so it
          // cannot be resumed after cancellation.
          void (async () => {
            try {
              const stored = await chrome.storage.session.get(JOB_SESSION_KEY);
              const job = stored[JOB_SESSION_KEY] as PersistedJob | undefined;
              if (job) {
                await chrome.storage.session.set({
                  [JOB_SESSION_KEY]: { ...job, cancelled: true },
                });
              }
            } catch {
              // Ignore session storage errors.
            }
            await clearPersistedJob();
            await markStuckStatusCancelled();
          })();
        }
        sendResponse({ ok: true });
        return false;
      }

      return false;
    },
  );

  chrome.runtime.onConnect.addListener((port) => {
    if (port.name !== KEEPALIVE_PORT) return;
    port.onMessage.addListener(() => {
      void resumePersistedJob();
    });
    port.onDisconnect.addListener(() => undefined);
  });

  void resumePersistedJob();
}
