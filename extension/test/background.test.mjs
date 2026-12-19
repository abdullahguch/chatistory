import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "esbuild";

let tempDir;
let background;

before(async () => {
  tempDir = await mkdtemp(path.join(os.tmpdir(), "chatistory-background-test-"));
  const outfile = path.join(tempDir, "background.mjs");
  const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
  await build({
    entryPoints: [path.join(root, "test", "background-entry.ts")],
    outfile,
    bundle: true,
    format: "esm",
    platform: "neutral",
    target: "es2022",
    logLevel: "silent",
    absWorkingDir: root,
    nodePaths: [path.resolve(root, "..", "node_modules")],
  });
  background = await import(pathToFileURL(outfile).href);
});

after(async () => {
  delete globalThis.chrome;
  if (tempDir) await rm(tempDir, { recursive: true, force: true });
});

function makeEvent() {
  const listeners = new Set();
  return {
    addListener: (listener) => listeners.add(listener),
    removeListener: (listener) => listeners.delete(listener),
    emit: (...args) => {
      for (const listener of [...listeners]) listener(...args);
    },
  };
}

function makeStorageArea(store) {
  return {
    async get(key) {
      if (typeof key === "string") return { [key]: store[key] };
      return { ...store };
    },
    async set(values) {
      Object.assign(store, values);
    },
    async remove(key) {
      delete store[key];
    },
  };
}

function createChromeMock(options = {}) {
  const storage = { local: {}, session: {} };
  const runtimeOnMessage = makeEvent();
  const runtimeOnConnect = makeEvent();
  const onUpdated = makeEvent();
  const onRemoved = makeEvent();
  const created = [];
  const removed = [];
  const sentMessages = [];
  let nextTabId = 1000;

  const tabs = {
    onUpdated,
    onRemoved,
    async create(properties) {
      const id = nextTabId;
      nextTabId += 1;
      created.push({ id, ...properties });
      setTimeout(() => onUpdated.emit(id, { status: "complete" }), 0);
      return { id, status: "loading" };
    },
    async get(id) {
      return { id, status: "loading" };
    },
    async remove(id) {
      removed.push(id);
      onRemoved.emit(id);
    },
    async sendMessage(tabId, message) {
      sentMessages.push({ tabId, message });
      if (message?.type === "chatistory:capture-url") {
        if (options.captureUrlHandler) {
          return options.captureUrlHandler(message, sentMessages);
        }
        const index = sentMessages.filter(
          (entry) => entry.message?.type === "chatistory:capture-url",
        ).length - 1;
        const result = options.captureUrlResults?.[index];
        if (result) return result;
        return { ok: false, unsupported: true };
      }
      if (message?.type === "chatistory:capture") {
        const index = created.findIndex((tab) => tab.id === tabId);
        const result = options.captureResults?.[index];
        if (result) return result;
        return { ok: false, error: "No conversation captured" };
      }
      return { ok: true };
    },
  };

  globalThis.chrome = {
    storage: {
      local: makeStorageArea(storage.local),
      session: makeStorageArea(storage.session),
    },
    tabs,
    runtime: {
      onMessage: runtimeOnMessage,
      onConnect: runtimeOnConnect,
    },
    action: {
      async setBadgeText() {},
      async setBadgeBackgroundColor() {},
    },
  };

  return {
    storage,
    runtimeOnMessage,
    runtimeOnConnect,
    tabs,
    created,
    removed,
    sentMessages,
  };
}

async function waitUntil(predicate, timeoutMs = 3000) {
  const startedAt = Date.now();
  while (Date.now() - startedAt < timeoutMs) {
    if (await predicate()) return;
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  throw new Error("Timed out waiting for bulk job");
}

test("bulk capture walks validated URLs in background tabs and reports status", async () => {
  const mock = createChromeMock({
    captureResults: [
      { ok: true, viaNetwork: true, messages: 0 },
      { ok: true, duplicate: true, messages: 4 },
    ],
  });
  background.installBulkCapture({
    tabLoadTimeoutMs: 100,
    settleMs: 5,
    captureAttempts: 2,
    captureRetryMs: 5,
  });

  const response = await new Promise((resolve) => {
    mock.runtimeOnMessage.emit(
      {
        type: "chatistory:bulk-start",
        platform: "gemini",
        urls: [
          "https://gemini.google.com/app/c_aaa111",
          "https://gemini.google.com/app/c_bbb222",
          "https://evil.example/app/c_ccc333",
          "https://gemini.google.com/app/c_aaa111",
          "not a url",
        ],
      },
      { tab: { id: 99 } },
      resolve,
    );
  });
  assert.deepEqual(response, { ok: true, total: 2 });

  await waitUntil(
    () => mock.storage.local.bulkStatus?.state === "done",
  );

  const status = mock.storage.local.bulkStatus;
  assert.equal(status.total, 2);
  assert.equal(status.processed, 2);
  assert.equal(status.captured, 1);
  assert.equal(status.skipped, 1);
  assert.equal(status.failed, 0);
  assert.equal(status.platform, "gemini");

  assert.deepEqual(
    mock.created.map((tab) => tab.url),
    [
      "https://gemini.google.com/app/c_aaa111",
      "https://gemini.google.com/app/c_bbb222",
    ],
  );
  assert.ok(mock.created.every((tab) => tab.active === false));
  assert.deepEqual(mock.removed, mock.created.map((tab) => tab.id));

  const captureCalls = mock.sentMessages.filter(
    (entry) => entry.message?.type === "chatistory:capture",
  );
  assert.equal(captureCalls.length, 2);
  for (const call of captureCalls) {
    assert.equal(call.message.skipIfNetworkCaptured, true);
  }
  assert.ok(
    mock.sentMessages.some(
      (entry) =>
        entry.tabId === 99 && entry.message?.type === "chatistory:bulk-done",
    ),
  );
  assert.equal(mock.storage.session.bulkJob, undefined);
});

test("bulk capture rejects invalid requests and unsupported platforms", async () => {
  const mock = createChromeMock();
  background.installBulkCapture({
    tabLoadTimeoutMs: 100,
    settleMs: 5,
    captureAttempts: 1,
    captureRetryMs: 5,
  });

  const invalidPlatform = await new Promise((resolve) => {
    mock.runtimeOnMessage.emit(
      {
        type: "chatistory:bulk-start",
        platform: "lm_studio",
        urls: ["https://chatgpt.com/c/11111111-2222"],
      },
      {},
      resolve,
    );
  });
  assert.equal(invalidPlatform.ok, false);

  const noValidUrls = await new Promise((resolve) => {
    mock.runtimeOnMessage.emit(
      {
        type: "chatistory:bulk-start",
        platform: "chatgpt",
        urls: ["https://evil.example/c/11111111-2222"],
      },
      {},
      resolve,
    );
  });
  assert.equal(noValidUrls.ok, false);
  assert.equal(mock.created.length, 0);
});


test("bulk capture prefers direct history API from the source tab without opening tabs", async () => {
  const mock = createChromeMock({
    captureUrlResults: [
      { ok: true, viaApi: true, messages: 4 },
      { ok: true, viaApi: true, duplicate: true, messages: 4 },
      { ok: false, viaApi: true, error: "Bridge unreachable" },
    ],
  });
  background.installBulkCapture({
    tabLoadTimeoutMs: 100,
    settleMs: 5,
    captureAttempts: 1,
    captureRetryMs: 5,
    apiDelayMs: 0,
  });

  const response = await new Promise((resolve) => {
    mock.runtimeOnMessage.emit(
      {
        type: "chatistory:bulk-start",
        platform: "gemini",
        urls: [
          "https://gemini.google.com/app/c_aaa111",
          "https://gemini.google.com/app/c_bbb222",
          "https://gemini.google.com/app/c_ccc333",
        ],
      },
      { tab: { id: 77 } },
      resolve,
    );
  });
  assert.deepEqual(response, { ok: true, total: 3 });

  await waitUntil(() => mock.storage.local.bulkStatus?.state === "done");

  const status = mock.storage.local.bulkStatus;
  assert.equal(status.total, 3);
  assert.equal(status.processed, 3);
  assert.equal(status.captured, 1);
  assert.equal(status.skipped, 1);
  assert.equal(status.failed, 1);
  assert.match(status.failures[0], /Bridge unreachable/);
  assert.equal(mock.created.length, 0);
  assert.equal(mock.removed.length, 0);

  const directCalls = mock.sentMessages.filter(
    (entry) => entry.message?.type === "chatistory:capture-url",
  );
  assert.equal(directCalls.length, 3);
  assert.deepEqual(
    directCalls.map((entry) => entry.message.url),
    [
      "https://gemini.google.com/app/c_aaa111",
      "https://gemini.google.com/app/c_bbb222",
      "https://gemini.google.com/app/c_ccc333",
    ],
  );
  assert.ok(directCalls.every((entry) => entry.tabId === 77));
  assert.ok(directCalls.every((entry) => entry.message.platform === "gemini"));
  assert.equal(mock.storage.session.bulkJob, undefined);
});

test("bulk capture falls back to background tabs when direct API is unsupported", async () => {
  const mock = createChromeMock({
    captureUrlResults: [{ ok: false, unsupported: true }],
    captureResults: [{ ok: true, viaNetwork: true, messages: 0 }],
  });
  background.installBulkCapture({
    tabLoadTimeoutMs: 100,
    settleMs: 5,
    captureAttempts: 1,
    captureRetryMs: 5,
    apiDelayMs: 0,
  });

  const response = await new Promise((resolve) => {
    mock.runtimeOnMessage.emit(
      {
        type: "chatistory:bulk-start",
        platform: "gemini",
        urls: ["https://gemini.google.com/app/c_aaa111"],
      },
      { tab: { id: 88 } },
      resolve,
    );
  });
  assert.equal(response.ok, true);
  await waitUntil(() => mock.storage.local.bulkStatus?.state === "done");
  assert.equal(mock.created.length, 1);
  assert.equal(mock.storage.local.bulkStatus.captured, 1);
  assert.ok(
    mock.sentMessages.some(
      (entry) => entry.message?.type === "chatistory:capture-url",
    ),
  );
  assert.ok(
    mock.sentMessages.some(
      (entry) => entry.message?.type === "chatistory:capture",
    ),
  );
});
