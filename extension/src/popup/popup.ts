import {
  DEFAULT_PORT,
  loadSettings,
  platformDisplayName,
  platformFromUrl,
  saveSettings,
  type BulkJobStatus,
  type BulkStartResponse,
  type ExtensionPlatform,
  type HealthResult,
  type IngestResult,
  type LastStatus,
} from "../shared";

type MessageKind = "info" | "ok" | "warn" | "error";
type ConnectionKind = "idle" | "pending" | "ok" | "warn" | "error";

function byId<T extends HTMLElement>(id: string): T | null {
  return document.getElementById(id) as T | null;
}

const portInput = byId<HTMLInputElement>("port");
const tokenInput = byId<HTMLInputElement>("token");
const enabledInput = byId<HTMLInputElement>("enabled");
const saveButton = byId<HTMLButtonElement>("save");
const testButton = byId<HTMLButtonElement>("test");
const captureButton = byId<HTMLButtonElement>("capture");
const captureAllButton = byId<HTMLButtonElement>("capture-all");
const toggleTokenButton = byId<HTMLButtonElement>("toggle-token");
const platformBadge = byId<HTMLSpanElement>("platform");
const captureHint = byId<HTMLParagraphElement>("capture-hint");
const connectionStatus = byId<HTMLSpanElement>("connection-status");
const connectionDot = byId<HTMLSpanElement>("connection-dot");
const lastCapture = byId<HTMLDivElement>("last-capture");
const messageBox = byId<HTMLDivElement>("message");
const bulkCard = byId<HTMLElement>("bulk-card");
const bulkLine = byId<HTMLParagraphElement>("bulk-line");
const bulkBar = byId<HTMLDivElement>("bulk-bar");
const bulkDetail = byId<HTMLParagraphElement>("bulk-detail");
const bulkFailures = byId<HTMLParagraphElement>("bulk-failures");
const bulkCancelButton = byId<HTMLButtonElement>("bulk-cancel");

function showMessage(text: string, kind: MessageKind = "info"): void {
  if (!messageBox) return;
  messageBox.textContent = text;
  messageBox.className = `message ${kind}`;
}

function setConnection(text: string, kind: ConnectionKind): void {
  if (connectionStatus) connectionStatus.textContent = text;
  if (connectionDot) connectionDot.className = `dot ${kind}`;
}

function renderLastStatus(status: LastStatus): void {
  if (!lastCapture) return;
  lastCapture.className = `last-status ${status.ok ? "ok" : "error"}`;
  lastCapture.replaceChildren();

  const title = document.createElement("p");
  title.className = "last-title";
  title.textContent = status.title || platformDisplayName(status.platform);

  const body = document.createElement("p");
  body.className = "last-message";
  body.textContent = status.message;

  const meta = document.createElement("p");
  meta.className = "last-meta";
  const time = new Date(status.at);
  const timeLabel = Number.isNaN(time.getTime())
    ? ""
    : ` · ${time.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}`;
  meta.textContent = `${platformDisplayName(status.platform)}${timeLabel}`;

  lastCapture.append(title, body, meta);
}

function renderEmptyLastCapture(): void {
  if (!lastCapture) return;
  lastCapture.className = "last-status empty";
  lastCapture.textContent = "No captures yet.";
}

async function getActiveTab(): Promise<chrome.tabs.Tab | null> {
  try {
    const tabs = await chrome.tabs.query({ active: true, currentWindow: true });
    return tabs[0] ?? null;
  } catch {
    return null;
  }
}

let currentPlatform: ExtensionPlatform | null = null;
let bulkScanning = false;
let bulkRunning = false;

function updateCaptureButtons(): void {
  if (captureButton) captureButton.disabled = currentPlatform === null;
  if (captureAllButton) {
    captureAllButton.disabled = currentPlatform === null || bulkScanning || bulkRunning;
  }
}

async function refreshPageContext(): Promise<void> {
  const tab = await getActiveTab();
  currentPlatform = platformFromUrl(tab?.url);
  if (platformBadge) {
    platformBadge.textContent = currentPlatform
      ? platformDisplayName(currentPlatform)
      : "No supported page";
    platformBadge.className = `badge ${currentPlatform ? "supported" : "unsupported"}`;
  }
  updateCaptureButtons();
  if (captureHint) {
    captureHint.textContent = currentPlatform
      ? `Capture the visible ${platformDisplayName(currentPlatform)} conversation, or the whole history list loaded in this tab.`
      : "Open a ChatGPT, Claude, Gemini or Grok conversation to capture it.";
  }
}

function shortPath(rawUrl: string): string {
  try {
    const url = new URL(rawUrl);
    return `${url.pathname}${url.search}`.slice(0, 48);
  } catch {
    return rawUrl.slice(0, 48);
  }
}

function renderBulkStatus(status: BulkJobStatus | null | undefined): void {
  if (!bulkCard) return;
  if (!status || typeof status.state !== "string") {
    bulkCard.hidden = true;
    bulkRunning = false;
    updateCaptureButtons();
    return;
  }
  bulkCard.hidden = false;
  bulkRunning = status.state === "running";
  updateCaptureButtons();

  const platform = status.platform
    ? platformDisplayName(status.platform)
    : "this platform";
  const total = Math.max(0, status.total ?? 0);
  const processed = Math.max(0, status.processed ?? 0);
  const percent = total > 0 ? Math.min(100, Math.round((processed / total) * 100)) : 0;
  if (bulkBar) bulkBar.style.width = `${percent}%`;

  if (bulkLine) {
    if (status.state === "running") {
      bulkLine.textContent = `Capturing ${processed}/${total} from ${platform}…`;
    } else if (status.state === "done") {
      bulkLine.textContent = `Finished ${platform} — ${processed}/${total} conversations.`;
    } else if (status.state === "cancelled") {
      bulkLine.textContent = `Cancelled after ${processed}/${total} conversations.`;
    } else {
      bulkLine.textContent = `Bulk capture failed${status.error ? `: ${status.error}` : "."}`;
    }
  }

  if (bulkDetail) {
    const summary = [
      `${status.captured} captured`,
      `${status.skipped} already in vault`,
      `${status.failed} failed`,
    ].join(" · ");
    bulkDetail.textContent =
      status.state === "running" && status.currentUrl
        ? `${summary} · now: ${shortPath(status.currentUrl)}`
        : summary;
  }

  if (bulkFailures) {
    const failures = status.failures ?? [];
    bulkFailures.textContent =
      failures.length > 0 ? `Last errors: ${failures.slice(-2).join(" | ")}` : "";
  }

  if (bulkCancelButton) {
    bulkCancelButton.hidden = status.state !== "running";
    bulkCancelButton.disabled = status.state !== "running";
  }
}

async function refreshBulkStatus(): Promise<void> {
  try {
    const stored = await chrome.storage.local.get("bulkStatus");
    renderBulkStatus(stored.bulkStatus as BulkJobStatus | undefined);
  } catch {
    renderBulkStatus(undefined);
  }
}

async function hydrate(): Promise<void> {
  const settings = await loadSettings();
  if (portInput) portInput.value = String(settings.port || DEFAULT_PORT);
  if (tokenInput) tokenInput.value = settings.token;
  if (enabledInput) enabledInput.checked = settings.enabled;

  if (settings.token) {
    setConnection("Configured — run Test connection.", "idle");
  } else {
    setConnection("Not configured yet.", "idle");
  }

  const stored = await chrome.storage.local.get("lastStatus");
  const status = stored.lastStatus as LastStatus | undefined;
  if (status && typeof status === "object" && typeof status.message === "string") {
    renderLastStatus(status);
  } else {
    renderEmptyLastCapture();
  }

  await refreshBulkStatus();
  await refreshPageContext();
}

saveButton?.addEventListener("click", () => {
  void (async () => {
    const port = Number(portInput?.value ?? "");
    const token = tokenInput?.value.trim() ?? "";
    if (!Number.isInteger(port) || port < 1024 || port > 65535) {
      showMessage("Port must be a whole number between 1024 and 65535.", "error");
      return;
    }
    const wantEnabled = Boolean(enabledInput?.checked);
    const enabled = wantEnabled && token.length > 0;
    await saveSettings({ port, token, enabled });
    if (enabledInput) enabledInput.checked = enabled;
    try {
      await chrome.action.setBadgeText({ text: "" });
    } catch {
      // Badge clearing is best effort.
    }
    if (!token) {
      showMessage(
        "Saved without a token — capture stays disabled until you paste one from Chatistory.",
        "warn",
      );
      setConnection("Not configured yet.", "idle");
    } else if (enabled) {
      showMessage("Saved. Automatic capture is enabled.", "ok");
      setConnection("Configured — run Test connection.", "idle");
    } else {
      showMessage("Saved. Automatic capture is turned off.", "info");
      setConnection("Saved, capture disabled.", "idle");
    }
  })();
});

toggleTokenButton?.addEventListener("click", () => {
  if (!tokenInput) return;
  const show = tokenInput.type === "password";
  tokenInput.type = show ? "text" : "password";
  if (toggleTokenButton) toggleTokenButton.textContent = show ? "Hide" : "Show";
});

testButton?.addEventListener("click", () => {
  void (async () => {
    setConnection("Testing connection…", "pending");
    try {
      const result = (await chrome.runtime.sendMessage({
        type: "chatistory:health",
      })) as HealthResult | undefined;
      if (result?.ok) {
        if (result.vaultOpen) {
          setConnection(
            `Connected — vault open · ${result.conversations ?? 0} conversations · ${result.messages ?? 0} messages`,
            "ok",
          );
          showMessage("Local bridge reachable and vault is open.", "ok");
        } else {
          setConnection("Bridge reachable, but no vault is open in the app.", "warn");
          showMessage("Open or create a vault in Chatistory to start ingesting.", "warn");
        }
      } else {
        const error = result?.error ?? "Connection failed.";
        setConnection(error, "error");
        showMessage(error, "error");
      }
    } catch (error: unknown) {
      const detail = error instanceof Error ? error.message : String(error);
      setConnection(detail, "error");
      showMessage(detail, "error");
    }
  })();
});

captureButton?.addEventListener("click", () => {
  void (async () => {
    const tab = await getActiveTab();
    const platform = platformFromUrl(tab?.url);
    if (!tab?.id || !platform) {
      showMessage("Open a ChatGPT, Claude, Gemini or Grok conversation first.", "error");
      return;
    }

    const settings = await loadSettings();
    if (!settings.enabled || !settings.token) {
      showMessage("Save a bearer token and enable the bridge before capturing.", "error");
      return;
    }

    if (captureButton) captureButton.disabled = true;
    showMessage("Capturing visible conversation…", "info");
    try {
      const result = (await chrome.tabs.sendMessage(tab.id, {
        type: "chatistory:capture",
      })) as IngestResult | undefined;
      if (!result) {
        showMessage(
          "The page did not respond. Reload the conversation tab and try again.",
          "error",
        );
        return;
      }
      if (result.ok) {
        const title = result.conversationTitle || "conversation";
        if (result.duplicate) {
          showMessage(`Already captured “${title}” moments ago.`, "info");
        } else {
          const details = result.details;
          const messageCount =
            result.messages ?? details?.insertedMessages ?? payloadCount(result);
          showMessage(
            `Captured “${title}”${messageCount ? ` · ${messageCount} messages` : ""}.`,
            "ok",
          );
        }
      } else {
        showMessage(result.error ?? "Capture failed.", "error");
      }
    } catch (error: unknown) {
      const detail = error instanceof Error ? error.message : String(error);
      showMessage(
        `Could not reach the page script (${detail}). Reload the tab after installing or reloading the extension.`,
        "error",
      );
    } finally {
      await refreshPageContext();
    }
  })();
});

captureAllButton?.addEventListener("click", () => {
  void (async () => {
    const tab = await getActiveTab();
    const platform = platformFromUrl(tab?.url);
    if (!tab?.id || !platform) {
      showMessage("Open a ChatGPT, Claude, Gemini or Grok history page first.", "error");
      return;
    }

    const settings = await loadSettings();
    if (!settings.enabled || !settings.token) {
      showMessage("Save a bearer token and enable the bridge before capturing.", "error");
      return;
    }

    bulkScanning = true;
    updateCaptureButtons();
    showMessage("Scanning conversation history in this tab…", "info");
    try {
      const result = (await chrome.tabs.sendMessage(tab.id, {
        type: "chatistory:bulk-capture",
      })) as BulkStartResponse | undefined;
      if (!result) {
        showMessage(
          "The page did not respond. Reload the history tab and try again.",
          "error",
        );
        return;
      }
      if (result.ok) {
        showMessage(
          `Found ${result.total ?? 0} conversations. Capturing in background tabs — you can close this popup; reopen it to see progress.`,
          "ok",
        );
      } else {
        showMessage(result.error ?? "Bulk capture could not start.", "error");
      }
    } catch (error: unknown) {
      const detail = error instanceof Error ? error.message : String(error);
      showMessage(
        `Could not reach the page script (${detail}). Reload the tab after installing or reloading the extension.`,
        "error",
      );
    } finally {
      bulkScanning = false;
      updateCaptureButtons();
      await refreshBulkStatus();
    }
  })();
});

bulkCancelButton?.addEventListener("click", () => {
  void (async () => {
    if (bulkCancelButton) bulkCancelButton.disabled = true;
    showMessage("Cancelling bulk capture…", "info");
    try {
      await chrome.runtime.sendMessage({ type: "chatistory:bulk-cancel" });
    } catch {
      // The background worker may already be idle.
    }
    await refreshBulkStatus();
  })();
});

function payloadCount(result: IngestResult): number | null {
  const details = result.details;
  if (!details) return null;
  return (details.insertedMessages ?? 0) + (details.updatedMessages ?? 0) || null;
}

chrome.storage.onChanged.addListener((changes, areaName) => {
  if (areaName !== "local") return;
  const statusChange = changes.lastStatus?.newValue as LastStatus | undefined;
  if (statusChange && typeof statusChange === "object") {
    renderLastStatus(statusChange);
  }
  if ("bulkStatus" in changes) {
    renderBulkStatus(changes.bulkStatus?.newValue as BulkJobStatus | undefined);
  }
});

void hydrate();
