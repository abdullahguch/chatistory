import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "esbuild";

let tempDir;
let adapters;

before(async () => {
  tempDir = await mkdtemp(path.join(os.tmpdir(), "chatistory-extension-test-"));
  const outfile = path.join(tempDir, "adapters.mjs");
  const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
  await build({
    entryPoints: [path.join(root, "test", "entry.ts")],
    outfile,
    bundle: true,
    format: "esm",
    platform: "neutral",
    target: "es2022",
    logLevel: "silent",
    absWorkingDir: root,
    nodePaths: [path.resolve(root, "..", "node_modules")],
  });
  adapters = await import(pathToFileURL(outfile).href);
});

after(async () => {
  if (tempDir) await rm(tempDir, { recursive: true, force: true });
});

test("chatgpt normalizes mapping DAG, branches and multimodal parts", () => {
  const raw = {
    conversation_id: "conv-1",
    title: "Tree test",
    create_time: 1700000000,
    update_time: 1700000100,
    default_model_slug: "gpt-4o",
    mapping: {
      root: { id: "root", parent: null, children: ["u1"], message: null },
      u1: {
        id: "u1",
        parent: "root",
        message: {
          id: "u1",
          author: { role: "user" },
          create_time: 1700000001,
          content: { content_type: "text", parts: ["Hello"] },
        },
      },
      a1: {
        id: "a1",
        parent: "u1",
        message: {
          id: "a1",
          author: { role: "assistant" },
          create_time: 1700000002,
          metadata: { model_slug: "gpt-4o" },
          content: { content_type: "text", parts: ["Answer A"] },
        },
      },
      a2: {
        id: "a2",
        parent: "u1",
        message: {
          id: "a2",
          author: { role: "assistant" },
          create_time: 1700000003,
          content: {
            content_type: "text",
            parts: [
              "Answer B",
              {
                content_type: "image_asset_pointer",
                asset_pointer: "file-service://file-123",
                mime_type: "image/png",
              },
            ],
          },
        },
      },
    },
  };

  const url = new URL("https://chatgpt.com/backend-api/conversation/conv-1");
  assert.equal(adapters.chatgptAdapter.matchesNetwork(url, "GET"), true);
  assert.equal(adapters.chatgptAdapter.matchesNetwork(url, "POST"), false);

  const payloads = adapters.chatgptAdapter.parseNetwork(
    url,
    JSON.stringify(raw),
    "application/json",
  );
  assert.equal(payloads.length, 1);
  const payload = payloads[0];
  assert.equal(payload.platform, "chatgpt");
  assert.equal(payload.external_id, "conv-1");
  assert.equal(payload.title, "Tree test");
  assert.equal(payload.model_slug, "gpt-4o");
  assert.equal(payload.created_at, 1700000000000);
  assert.equal(payload.messages.length, 3);

  const u1 = payload.messages.find((message) => message.external_message_id === "u1");
  const a1 = payload.messages.find((message) => message.external_message_id === "a1");
  const a2 = payload.messages.find((message) => message.external_message_id === "a2");
  assert.equal(u1.role, "user");
  assert.equal(u1.external_parent_id, null);
  assert.equal(a1.external_parent_id, "u1");
  assert.equal(a2.external_parent_id, "u1");
  assert.equal(a2.content_markdown, "Answer B");
  assert.equal(a2.assets.length, 1);
  assert.equal(a2.assets[0].asset_type, "image");
  assert.equal(a2.assets[0].external_asset_id, "file-service://file-123");
  assert.equal(a2.assets[0].source_url, undefined);
  assert.equal(a2.created_at, 1700000003000);
});

test("chatgpt rejects malformed network bodies without throwing", () => {
  const url = new URL("https://chatgpt.com/backend-api/conversation/conv-1");
  assert.deepEqual(
    adapters.chatgptAdapter.parseNetwork(url, "not json", "application/json"),
    [],
  );
  assert.deepEqual(
    adapters.chatgptAdapter.parseNetwork(
      url,
      JSON.stringify({ mapping: { a: "broken" } }),
      "application/json",
    ),
    [],
  );
});

test("claude normalizes chat_messages, thinking, tool use and attachments", () => {
  const raw = {
    uuid: "claude-conv",
    name: "Claude test",
    model: "claude-sonnet-4-5",
    created_at: "2024-05-01T10:00:00.000Z",
    updated_at: "2024-05-01T10:05:00.000Z",
    chat_messages: [
      {
        uuid: "m1",
        parent_message_uuid: null,
        sender: "human",
        created_at: "2024-05-01T10:00:01.000Z",
        text: "Hi",
        content: [{ type: "text", text: "Hi" }],
      },
      {
        uuid: "m2",
        parent_message_uuid: "m1",
        sender: "assistant",
        created_at: "2024-05-01T10:00:02.000Z",
        text: "",
        content: [
          { type: "thinking", thinking: "Let me think" },
          { type: "text", text: "Hello!" },
          { type: "tool_use", name: "search", input: { q: "x" } },
        ],
        attachments: [
          {
            id: "att1",
            file_name: "notes.pdf",
            file_type: "application/pdf",
            extracted_content: "PDF text",
          },
        ],
      },
    ],
  };

  const url = new URL(
    "https://claude.ai/api/organizations/org-1/chat_conversations/claude-conv",
  );
  assert.equal(adapters.claudeAdapter.matchesNetwork(url, "GET"), true);
  const payloads = adapters.claudeAdapter.parseNetwork(
    url,
    JSON.stringify(raw),
    "application/json",
  );
  assert.equal(payloads.length, 1);
  const payload = payloads[0];
  assert.equal(payload.platform, "claude");
  assert.equal(payload.external_id, "claude-conv");
  assert.equal(payload.title, "Claude test");
  assert.equal(payload.model_slug, "claude-sonnet-4-5");
  assert.equal(payload.messages.length, 2);

  const [m1, m2] = payload.messages;
  assert.equal(m1.role, "user");
  assert.equal(m1.external_parent_id, null);
  assert.equal(m2.role, "assistant");
  assert.equal(m2.external_parent_id, "m1");
  assert.equal(m2.thinking_markdown, "Let me think");
  assert.match(m2.content_markdown, /Hello!/);
  assert.match(m2.content_markdown, /Tool: search/);
  assert.equal(m2.assets.length, 1);
  assert.equal(m2.assets[0].mime_type, "text/plain");
  assert.equal(m2.assets[0].inline_text_content, "PDF text");
  assert.equal(m2.assets[0].original_filename, "notes.pdf.txt");
});

test("claude rejects malformed payloads", () => {
  const url = new URL(
    "https://claude.ai/api/organizations/org-1/chat_conversations/claude-conv",
  );
  assert.deepEqual(adapters.claudeAdapter.parseNetwork(url, "{oops", "application/json"), []);
  assert.deepEqual(
    adapters.claudeAdapter.parseNetwork(
      url,
      JSON.stringify({ uuid: "x", chat_messages: [] }),
      "application/json",
    ),
    [],
  );
});

test("grok normalizes full conversation trees with generated media", () => {
  const raw = {
    conversation: {
      conversationId: "grok-conv",
      title: "Grok test",
      createTime: "2025-01-01T00:00:00Z",
      modifyTime: "2025-01-01T00:01:00Z",
      model: "grok-2",
    },
    responses: [
      {
        responseId: "u1",
        parentResponseId: null,
        sender: "human",
        message: "Explain quantum",
        createTime: "2025-01-01T00:00:01Z",
      },
      {
        responseId: "a1",
        parentResponseId: "u1",
        sender: "assistant",
        message: "Quantum...",
        createTime: "2025-01-01T00:00:02Z",
        generatedImageUrls: ["https://assets.grok.com/x.png"],
        fileAttachments: [
          {
            fileMetadata: {
              fileName: "data.csv",
              mimeType: "text/csv",
              url: "https://assets.grok.com/data.csv",
            },
          },
        ],
      },
      {
        responseId: "a2",
        parentResponseId: "u1",
        sender: "assistant",
        message: "Another answer",
        createTime: "2025-01-01T00:00:03Z",
      },
    ],
  };

  const url = new URL("https://grok.com/rest/app-chat/conversations/grok-conv");
  assert.equal(adapters.grokAdapter.matchesNetwork(url, "GET"), true);
  const payloads = adapters.grokAdapter.parseNetwork(
    url,
    JSON.stringify(raw),
    "application/json",
  );
  assert.equal(payloads.length, 1);
  const payload = payloads[0];
  assert.equal(payload.platform, "grok");
  assert.equal(payload.external_id, "grok-conv");
  assert.equal(payload.title, "Grok test");
  assert.equal(payload.model_slug, "grok-2");
  assert.equal(payload.messages.length, 3);

  const a1 = payload.messages.find((message) => message.external_message_id === "a1");
  const a2 = payload.messages.find((message) => message.external_message_id === "a2");
  assert.equal(a1.external_parent_id, "u1");
  assert.equal(a2.external_parent_id, "u1");
  assert.equal(a1.assets.length, 2);
  assert.ok(a1.assets.some((asset) => asset.asset_type === "image" && asset.source_url === "https://assets.grok.com/x.png"));
  assert.ok(a1.assets.some((asset) => asset.original_filename === "data.csv" && asset.source_url === "https://assets.grok.com/data.csv"));
});

test("grok merges NDJSON streaming chunks and synthesizes the request prompt", () => {
  const body = [
    JSON.stringify({
      result: {
        conversation: { conversationId: "stream-conv", title: "Streamed" },
      },
    }),
    JSON.stringify({
      result: {
        response: {
          responseId: "r1",
          parentResponseId: null,
          sender: "assistant",
          message: "Partial",
          createTime: "2025-01-02T00:00:01Z",
        },
      },
    }),
    JSON.stringify({
      result: {
        response: {
          responseId: "r1",
          parentResponseId: null,
          sender: "assistant",
          message: "Partial answer complete",
          createTime: "2025-01-02T00:00:01Z",
        },
      },
    }),
  ].join("\n");

  const url = new URL(
    "https://grok.com/rest/app-chat/conversations/stream-conv/responses",
  );
  const payloads = adapters.grokAdapter.parseNetwork(
    url,
    body,
    "application/json",
    JSON.stringify({ message: "Stream prompt" }),
  );
  assert.equal(payloads.length, 1);
  const payload = payloads[0];
  assert.equal(payload.external_id, "stream-conv");
  assert.equal(payload.title, "Streamed");
  assert.equal(payload.messages.length, 2);

  const user = payload.messages.find((message) => message.role === "user");
  const assistant = payload.messages.find((message) => message.role === "assistant");
  assert.equal(user.content_markdown, "Stream prompt");
  assert.equal(user.external_parent_id, null);
  assert.equal(assistant.content_markdown, "Partial answer complete");
  assert.equal(assistant.external_parent_id, user.external_message_id);
});

test("grok rejects malformed streaming bodies", () => {
  const url = new URL("https://grok.com/rest/app-chat/conversations/x/responses");
  assert.deepEqual(adapters.grokAdapter.parseNetwork(url, "garbage", "application/json"), []);
});

test("deepseek normalizes history_messages with branches, thinking and attachments", () => {
  const raw = {
    code: 0,
    msg: "",
    data: {
      biz_data: {
        chat_session: {
          id: "ds-session-1",
          title: "DeepSeek test",
          inserted_at: "2026-02-01T10:00:00.000Z",
          updated_at: "2026-02-01T10:05:00.000Z",
        },
        chat_messages: [
          {
            id: 1,
            parent_id: null,
            role: "USER",
            inserted_at: "2026-02-01T10:00:01.000Z",
            fragments: [
              { type: "REQUEST", content: "Summarize this report" },
              {
                type: "FILE",
                files: [
                  {
                    id: "file-1",
                    file_name: "report.pdf",
                    file_size: 1024,
                    is_image: false,
                    url: "https://cdn.deepseek.com/report.pdf",
                  },
                ],
              },
            ],
          },
          {
            id: 2,
            parent_id: 1,
            role: "ASSISTANT",
            inserted_at: "2026-02-01T10:00:02.000Z",
            fragments: [
              { type: "THINK", content: "Read the PDF first." },
              { type: "RESPONSE", content: "The report covers Q3." },
              {
                type: "SEARCH",
                results: [
                  { title: "Source", url: "https://example.com/source" },
                ],
              },
            ],
          },
          {
            id: 3,
            parent_id: 1,
            role: "ASSISTANT",
            inserted_at: "2026-02-01T10:00:03.000Z",
            fragments: [
              { type: "RESPONSE", content: "Regenerated answer." },
              {
                type: "FILE",
                files: [
                  {
                    id: "file-2",
                    file_name: "chart.png",
                    is_image: true,
                    url: "https://cdn.deepseek.com/chart.png",
                  },
                ],
              },
            ],
          },
        ],
      },
    },
  };

  const url = new URL(
    "https://chat.deepseek.com/api/v0/chat/history_messages?chat_session_id=ds-session-1",
  );
  assert.equal(adapters.deepseekAdapter.matchesNetwork(url, "GET"), true);
  assert.equal(adapters.deepseekAdapter.matchesNetwork(url, "DELETE"), false);

  const payloads = adapters.deepseekAdapter.parseNetwork(
    url,
    JSON.stringify(raw),
    "application/json",
  );
  assert.equal(payloads.length, 1);
  const payload = payloads[0];
  assert.equal(payload.platform, "deepseek");
  assert.equal(payload.external_id, "ds-session-1");
  assert.equal(payload.title, "DeepSeek test");
  assert.equal(payload.created_at, 1769940000000);
  assert.equal(payload.messages.length, 3);

  const request = payload.messages.find((message) => message.external_message_id === "1");
  const answer = payload.messages.find((message) => message.external_message_id === "2");
  const regenerated = payload.messages.find((message) => message.external_message_id === "3");
  assert.equal(request.role, "user");
  assert.equal(request.external_parent_id, null);
  assert.equal(request.content_markdown, "Summarize this report");
  assert.equal(request.assets.length, 1);
  assert.equal(request.assets[0].source_url, "https://cdn.deepseek.com/report.pdf");
  assert.equal(request.assets[0].asset_type, "document");

  assert.equal(answer.role, "assistant");
  assert.equal(answer.external_parent_id, "1");
  assert.equal(answer.thinking_markdown, "Read the PDF first.");
  assert.match(answer.content_markdown, /The report covers Q3\./);
  assert.match(answer.content_markdown, /\[Source\]\(https:\/\/example.com\/source\)/);

  // Regenerated answers stay siblings, preserving the branch.
  assert.equal(regenerated.external_parent_id, "1");
  assert.equal(regenerated.assets.length, 1);
  assert.equal(regenerated.assets[0].asset_type, "image");
});

test("deepseek accepts a bare biz_data body and infers roles from fragments", () => {
  const raw = {
    chat_session: { id: "ds-2", title: "" },
    chat_messages: [
      {
        id: "m1",
        fragments: [{ type: "REQUEST", content: "Hello" }],
      },
      {
        id: "m2",
        parent_id: "m1",
        fragments: [{ type: "RESPONSE", content: "Hi there" }],
      },
    ],
  };
  const url = new URL(
    "https://chat.deepseek.com/api/v0/chat/history_messages?chat_session_id=ds-2",
  );
  const payloads = adapters.deepseekAdapter.parseNetwork(
    url,
    JSON.stringify(raw),
    "application/json",
  );
  assert.equal(payloads.length, 1);
  assert.equal(payloads[0].messages.length, 2);
  assert.equal(payloads[0].messages[0].role, "user");
  assert.equal(payloads[0].messages[1].role, "assistant");
  assert.equal(payloads[0].messages[1].external_parent_id, "m1");
  assert.equal(payloads[0].title, "Hello");
});

test("deepseek rejects malformed or message-less bodies", () => {
  const url = new URL("https://chat.deepseek.com/api/v0/chat/history_messages");
  assert.deepEqual(adapters.deepseekAdapter.parseNetwork(url, "not json", "application/json"), []);
  assert.deepEqual(
    adapters.deepseekAdapter.parseNetwork(
      url,
      JSON.stringify({ code: 0, data: { biz_data: { chat_messages: [] } } }),
      "application/json",
    ),
    [],
  );
});

test("gemini decodes batchexecute responses, prompt and generated images", () => {
  const inner = [
    [
      [
        "c_abc12345",
        "r_resp999",
        "This is a generated Gemini answer about galaxies and stars.",
        "https://lh3.googleusercontent.com/abc123=s512",
      ],
    ],
  ];
  const rpcLine = JSON.stringify([
    ["wrb.fr", "rpcid", JSON.stringify(inner), null, null, null, "generic"],
  ]);
  const body = `)]}'\n\n123\n${rpcLine}\n45\n[["di",1]]\n`;
  const url = new URL(
    "https://gemini.google.com/_/BardChatUi/data/batchexecute?rpcids=abc",
  );
  const requestBody = `f.req=${encodeURIComponent(
    JSON.stringify([[["What is a galaxy?", null]]]),
  )}`;

  assert.equal(adapters.geminiAdapter.matchesNetwork(url, "POST"), true);
  const decoded = adapters.decodeBatchexecute(body);
  assert.equal(decoded.length, 1);

  const payloads = adapters.geminiAdapter.parseNetwork(
    url,
    body,
    "application/json",
    requestBody,
  );
  assert.equal(payloads.length, 1);
  const payload = payloads[0];
  assert.equal(payload.platform, "gemini");
  assert.equal(payload.external_id, "c_abc12345");
  assert.equal(payload.messages.length, 2);

  const [user, assistant] = payload.messages;
  assert.equal(user.role, "user");
  assert.equal(user.content_markdown, "What is a galaxy?");
  assert.equal(assistant.role, "assistant");
  assert.match(
    assistant.content_markdown,
    /generated Gemini answer about galaxies/,
  );
  assert.equal(assistant.external_parent_id, user.external_message_id);
  assert.equal(assistant.assets.length, 1);
  assert.equal(assistant.assets[0].asset_type, "image");
  assert.equal(
    assistant.assets[0].source_url,
    "https://lh3.googleusercontent.com/abc123=s512",
  );
});

function geminiHistoryTurn({
  rid,
  prompt,
  attachments = null,
  candidates = [],
  selected = "",
  model = "",
  timestamp = null,
}) {
  const turn = [];
  turn[0] = [null, rid];
  turn[2] = [[prompt, 0, null, null, attachments]];
  const assistant = [];
  assistant[0] = candidates.map((candidate) => {
    const block = [];
    block[0] = candidate.rcid;
    block[1] = [candidate.text];
    if (candidate.model) block[21] = candidate.model;
    return block;
  });
  assistant[3] = selected;
  if (model) assistant[21] = model;
  turn[3] = assistant;
  if (timestamp) turn[4] = timestamp;
  return turn;
}

function geminiRpcBody(rpcid, payload) {
  const row = ["wrb.fr", rpcid, JSON.stringify(payload), null, null, null, "generic"];
  return `)]}'\n\n123\n${JSON.stringify([row])}\n45\n[["di",1]]\n`;
}

test("gemini history RPC normalizes ordered turns, branches, attachments and pruning flag", () => {
  const attachment = [
    null,
    "image",
    "diagram.png",
    "https://example.test/diagram.png",
    null,
    "asset-token-1",
    null,
    null,
    null,
    null,
    null,
    "image/png",
  ];
  const history = [
    [
      // API returns newest turns first.
      geminiHistoryTurn({
        rid: "r_second",
        prompt: "Second prompt",
        attachments: [[null, null, null, [attachment], null]],
        candidates: [
          { rcid: "rc_second", text: "Selected second answer", model: "gemini-2.5-pro" },
          { rcid: "rc_second_alt", text: "Alternative second answer", model: "gemini-2.5-pro" },
        ],
        selected: "rc_second_alt",
        timestamp: [1700000200, 500000000],
      }),
      geminiHistoryTurn({
        rid: "r_first",
        prompt: "First prompt",
        candidates: [{ rcid: "rc_first", text: "First answer" }],
        selected: "rc_first",
        model: "gemini-2.5-pro",
        timestamp: [1700000100, 0],
      }),
    ],
    null,
  ];

  const url = new URL(
    "https://gemini.google.com/_/BardChatUi/data/batchexecute?rpcids=hNvQHb",
  );
  const requestBody = `f.req=${encodeURIComponent(
    JSON.stringify([[["hNvQHb", JSON.stringify(["c_abc123", 1000, null, 1, [0], [4], null, 1]), null, "generic"]]]),
  )}&at=token`;
  const payloads = adapters.geminiAdapter.parseNetwork(
    url,
    geminiRpcBody("hNvQHb", history),
    "application/json",
    requestBody,
  );
  assert.equal(payloads.length, 1);
  const payload = payloads[0];
  assert.equal(payload.platform, "gemini");
  assert.equal(payload.external_id, "c_abc123");
  assert.equal(payload.replace_messages, true);
  assert.equal(payload.metadata.source, "history_api");
  assert.equal(payload.metadata.truncated, false);
  assert.equal(payload.title, "First prompt");
  assert.equal(payload.model_slug, "gemini-2.5-pro");
  assert.equal(payload.created_at, 1700000100000);
  assert.equal(payload.updated_at, 1700000200500);

  const byId = new Map(payload.messages.map((message) => [message.external_message_id, message]));
  assert.equal(byId.size, 5);
  const roles = payload.messages.map((message) => `${message.role}:${message.external_message_id}`);
  assert.deepEqual(roles, [
    "user:u-r_first",
    "assistant:a-rc_first",
    "user:u-r_second",
    "assistant:a-rc_second",
    "assistant:a-rc_second_alt",
  ]);
  assert.equal(byId.get("u-r_first").external_parent_id, null);
  assert.equal(byId.get("a-rc_first").external_parent_id, "u-r_first");
  assert.equal(byId.get("u-r_second").external_parent_id, "a-rc_first");
  // Both regenerated candidates are siblings under the user prompt.
  assert.equal(byId.get("a-rc_second").external_parent_id, "u-r_second");
  assert.equal(byId.get("a-rc_second_alt").external_parent_id, "u-r_second");
  assert.equal(byId.get("a-rc_first").content_markdown, "First answer");
  assert.equal(byId.get("a-rc_second").content_markdown, "Selected second answer");
  assert.equal(byId.get("a-rc_second_alt").content_markdown, "Alternative second answer");
  assert.equal(byId.get("u-r_second").assets.length, 1);
  assert.equal(byId.get("u-r_second").assets[0].source_url, "https://example.test/diagram.png");
  assert.equal(byId.get("u-r_second").assets[0].mime_type, "image/png");
});

test("gemini history normalization marks truncated responses without pruning", () => {
  const history = [
    [
      geminiHistoryTurn({
        rid: "r_1",
        prompt: "Hello",
        candidates: [{ rcid: "rc_1", text: "Hi there" }],
        selected: "rc_1",
      }),
    ],
    "next-page-cursor",
  ];
  const payload = adapters.normalizeGeminiHistory(history, {
    externalId: "c_truncated1",
    title: "Truncated",
  });
  assert.ok(payload);
  assert.equal(payload.metadata.truncated, true);
  assert.equal(payload.replace_messages, undefined);
});

test("gemini stream generate merges cumulative frames into one assistant message", () => {
  const innerRequest = [];
  innerRequest[0] = ["hi", 0, null, null, null, null, 0];
  const requestBody = `f.req=${encodeURIComponent(
    JSON.stringify([null, JSON.stringify(innerRequest)]),
  )}&at=token`;
  const part = (text) => [
    null,
    ["c_stream1234", "r_stream1"],
    null,
    null,
    [["rc_stream1", [text]]],
  ];
  const frame = (payload) =>
    JSON.stringify([["wrb.fr", null, JSON.stringify(payload), null, null, null, "generic"]]);
  const body = `)]}'\n\n10\n${frame(part("Hel"))}\n12\n${frame(part("Hello world"))}\n`;
  const url = new URL(
    "https://gemini.google.com/_/BardChatUi/data/assistant.lamda.BardFrontendService/StreamGenerate?rt=c",
  );
  const payloads = adapters.geminiAdapter.parseNetwork(url, body, "text/plain", requestBody);
  assert.equal(payloads.length, 1);
  const payload = payloads[0];
  assert.equal(payload.external_id, "c_stream1234");
  assert.equal(payload.messages.length, 2);
  assert.equal(payload.messages[0].role, "user");
  assert.equal(payload.messages[0].content_markdown, "hi");
  assert.equal(payload.messages[1].role, "assistant");
  assert.equal(payload.messages[1].external_message_id, "a-rc_stream1");
  assert.equal(payload.messages[1].content_markdown, "Hello world");
  assert.equal(payload.messages[1].external_parent_id, payload.messages[0].external_message_id);
});

test("gemini API environment reads session tokens, build label and reqid", () => {
  const doc = {
    documentElement: {
      innerHTML:
        '<script>"SNlM0e":"TOKEN_abc123","cfb2h":"BL_FROM_HTML","FdrFJe":"-12345"</script>',
    },
  };
  const perf = {
    getEntriesByType: () => [
      {
        name: "https://gemini.google.com/_/BardChatUi/data/batchexecute?rpcids=abc&bl=BL_FROM_PERF&f.sid=98765&_reqid=70000",
      },
    ],
  };
  const env = adapters.buildGeminiApiEnv(
    doc,
    { origin: "https://gemini.google.com", pathname: "/u/2/app/c_abc123" },
    perf,
  );
  assert.deepEqual(env, {
    origin: "https://gemini.google.com",
    prefix: "/u/2",
    at: "TOKEN_abc123",
    bl: "BL_FROM_PERF",
    sid: "98765",
    reqid: 70000,
  });
});

test("gemini list RPC paginates through every conversation and caches titles", async () => {
  const calls = [];
  const fetchImpl = async (input, init) => {
    calls.push({ url: new URL(input), init });
    const payload =
      calls.length === 1
        ? [null, "cursor-2", [["c_aaaa1111", "First title"]]]
        : [null, "", [["c_bbbb2222", "Second title"]]];
    return {
      ok: true,
      text: async () => geminiRpcBody("MaZiqc", payload),
    };
  };
  const urls = await adapters.listGeminiConversationUrls(
    "https://gemini.google.com/u/2/app",
    {
      fetchImpl,
      retryDelayMs: 0,
      env: {
        origin: "https://gemini.google.com",
        prefix: "/u/2",
        at: "TOKEN_abc123",
        bl: "BL_TEST",
        sid: "98765",
        reqid: 50000,
      },
    },
  );
  assert.deepEqual(urls, [
    "https://gemini.google.com/u/2/app/aaaa1111",
    "https://gemini.google.com/u/2/app/bbbb2222",
  ]);
  assert.equal(calls.length, 2);
  for (const [index, call] of calls.entries()) {
    assert.equal(call.url.searchParams.get("rpcids"), "MaZiqc");
    assert.equal(call.url.searchParams.get("source-path"), "/u/2/app");
    assert.equal(call.url.searchParams.get("bl"), "BL_TEST");
    assert.equal(call.url.searchParams.get("f.sid"), "98765");
    assert.equal(call.init.method, "POST");
    assert.equal(call.init.credentials, "include");
    assert.equal(call.init.headers["X-Same-Domain"], "1");
    assert.equal(call.init.headers["x-goog-ext-73010989-jspb"], "[0]");
    assert.equal(call.init.headers["x-goog-ext-73010990-jspb"], "[0,0,0]");
    assert.match(
      call.init.headers["x-goog-ext-525001261-jspb"],
      /^\[1,null,null,null,null,null,null,null,\[4,5,6,8\],null,null,null,null,null,3,1,"[0-9A-F-]+"\]$/,
    );
    assert.match(call.init.headers["Content-Type"], /application\/x-www-form-urlencoded/);
    const form = new URLSearchParams(call.init.body);
    assert.equal(form.get("at"), "TOKEN_abc123");
    const outer = JSON.parse(form.get("f.req"));
    const rpc = outer[0][0];
    assert.equal(rpc[0], "MaZiqc");
    assert.equal(rpc[3], "generic");
    const args = JSON.parse(rpc[1]);
    assert.equal(args[0], 20);
    assert.equal(args[1], index === 0 ? null : "cursor-2");
    assert.deepEqual(args[2], [0, null, 1]);
    if (index > 0) {
      const previous = Number(calls[index - 1].url.searchParams.get("_reqid"));
      const current = Number(call.url.searchParams.get("_reqid"));
      assert.equal(current - previous, 100000);
    }
  }
});

test("gemini history fetch sends the structured RPC and returns replaceable payload", async () => {
  let captured;
  const fetchImpl = async (input, init) => {
    captured = { url: new URL(input), init };
    const history = [
      [
        geminiHistoryTurn({
          rid: "r_fetch",
          prompt: "Fetched prompt",
          candidates: [{ rcid: "rc_fetch", text: "Fetched answer" }],
          selected: "rc_fetch",
          model: "gemini-2.5-flash",
        }),
      ],
      null,
    ];
    return {
      ok: true,
      text: async () => geminiRpcBody("hNvQHb", history),
    };
  };
  const payload = await adapters.fetchGeminiConversationPayload(
    "https://gemini.google.com/app/c_abcd1234",
    {
      fetchImpl,
      retryDelayMs: 0,
      title: "Known title",
      env: {
        origin: "https://gemini.google.com",
        prefix: "",
        at: "TOKEN_abc123",
        bl: "BL_TEST",
        sid: "98765",
        reqid: 10000,
      },
    },
  );
  assert.ok(payload);
  assert.equal(payload.external_id, "c_abcd1234");
  assert.equal(payload.title, "Known title");
  assert.equal(payload.replace_messages, true);
  assert.equal(payload.messages.length, 2);
  assert.equal(payload.messages[1].content_markdown, "Fetched answer");

  assert.equal(captured.url.searchParams.get("rpcids"), "hNvQHb");
  assert.equal(captured.url.searchParams.get("source-path"), "/app/abcd1234");
  const form = new URLSearchParams(captured.init.body);
  const outer = JSON.parse(form.get("f.req"));
  const rpc = outer[0][0];
  assert.equal(rpc[0], "hNvQHb");
  const args = JSON.parse(rpc[1]);
  assert.equal(args[0], "c_abcd1234");
  assert.equal(args[1], 1000);
  assert.deepEqual(args.slice(2), [null, 1, [0], [4], null, 1]);
});

test("gemini returns nothing for malformed batchexecute bodies", () => {
  const url = new URL(
    "https://gemini.google.com/_/BardChatUi/data/batchexecute?rpcids=abc",
  );
  assert.deepEqual(adapters.geminiAdapter.parseNetwork(url, ")]}'\n\nnot json", "application/json"), []);
  assert.deepEqual(
    adapters.geminiAdapter.parseNetwork(url, ")]}'\n\n1\n[[\"wrb.fr\",\"id\",null]]", "application/json"),
    [],
  );
});

test("mistral keeps regenerated versions as sibling branches", () => {
  const raw = {
    id: "conv-m",
    title: "Le Chat test",
    model: "mistral-large-latest",
    createdAt: "2026-01-01T10:00:00.000Z",
    messages: [
      { id: "m1", role: "user", content: "Explain embeddings" },
      {
        id: "m2",
        role: "assistant",
        versions: [
          { id: "v1", content: "First draft" },
          { id: "v2", content: "Better answer", model: "mistral-large-latest" },
        ],
      },
    ],
  };

  const url = new URL("https://chat.mistral.ai/api/conversations/conv-m");
  assert.equal(adapters.mistralAdapter.matchesNetwork(url, "GET"), true);
  assert.equal(adapters.mistralAdapter.matchesNetwork(url, "POST"), false);

  const payloads = adapters.mistralAdapter.parseNetwork(
    url,
    JSON.stringify(raw),
    "application/json",
  );
  assert.equal(payloads.length, 1);
  const payload = payloads[0];
  assert.equal(payload.platform, "mistral");
  assert.equal(payload.external_id, "conv-m");
  assert.equal(payload.title, "Le Chat test");
  assert.equal(payload.model_slug, "mistral-large-latest");
  assert.equal(payload.created_at, 1767261600000);
  assert.equal(payload.messages.length, 3);

  const answer = payload.messages.find((message) => message.external_message_id === "v1");
  const regenerate = payload.messages.find((message) => message.external_message_id === "v2");
  assert.equal(answer.external_parent_id, "m1");
  assert.equal(regenerate.external_parent_id, "m1");
  assert.equal(regenerate.content_markdown, "Better answer");
  assert.equal(regenerate.model_slug, "mistral-large-latest");
});

test("mistral rejects malformed bodies", () => {
  const url = new URL("https://chat.mistral.ai/api/conversations/conv-m");
  assert.deepEqual(adapters.mistralAdapter.parseNetwork(url, "nope", "application/json"), []);
  assert.deepEqual(
    adapters.mistralAdapter.parseNetwork(url, JSON.stringify({ messages: [] }), "application/json"),
    [],
  );
});

test("qwen normalizes the id→message map with parents and generated images", () => {
  const raw = {
    success: true,
    data: {
      chat: {
        id: "qwen-1",
        title: "Qwen test",
        history: {
          messages: {
            q1: {
              id: "q1",
              parentId: null,
              role: "user",
              content: "Draw a cat",
              timestamp: 1767225600,
              content_list: [
                { phase: "image_gen", content: "https://cdn.qwen.ai/cat.png" },
              ],
            },
            q2: {
              id: "q2",
              parentId: "q1",
              role: "assistant",
              content: "Here is a cat",
              timestamp: 1767225601,
            },
            q3: {
              id: "q3",
              parentId: "q1",
              role: "assistant",
              content: "Regenerated cat",
              timestamp: 1767225602,
            },
          },
        },
      },
    },
  };

  const url = new URL("https://chat.qwen.ai/api/v2/chats/qwen-1");
  assert.equal(adapters.qwenAdapter.matchesNetwork(url, "GET"), true);
  assert.equal(adapters.qwenAdapter.matchesNetwork(url, "DELETE"), false);

  const payloads = adapters.qwenAdapter.parseNetwork(
    url,
    JSON.stringify(raw),
    "application/json",
  );
  assert.equal(payloads.length, 1);
  const payload = payloads[0];
  assert.equal(payload.platform, "qwen");
  assert.equal(payload.external_id, "qwen-1");
  assert.equal(payload.title, "Qwen test");
  assert.equal(payload.messages.length, 3);

  const request = payload.messages.find((message) => message.external_message_id === "q1");
  const retry = payload.messages.find((message) => message.external_message_id === "q3");
  assert.equal(request.role, "user");
  assert.equal(request.external_parent_id, null);
  assert.equal(request.created_at, 1767225600000);
  assert.equal(request.assets.length, 1);
  assert.equal(request.assets[0].asset_type, "image");
  assert.equal(retry.external_parent_id, "q1");
});

test("qwen turns streaming completions into a prompt/answer pair", () => {
  const body = [
    'data: {"choices":[{"delta":{"content":"Hello"}}]}',
    'data: {"choices":[{"delta":{"content":" from Qwen"}}]}',
    "data: [DONE]",
  ].join("\n");
  const url = new URL("https://chat.qwen.ai/api/v2/chat/completions?chat_id=qwen-live");
  const requestBody = JSON.stringify({
    chat_id: "qwen-live",
    model: "qwen3-max",
    messages: [{ role: "user", content: "Say hello" }],
  });

  assert.equal(adapters.qwenAdapter.matchesNetwork(url, "POST"), true);
  const payloads = adapters.qwenAdapter.parseNetwork(
    url,
    body,
    "text/event-stream",
    requestBody,
  );
  assert.equal(payloads.length, 1);
  const payload = payloads[0];
  assert.equal(payload.external_id, "qwen-live");
  assert.equal(payload.model_slug, "qwen3-max");
  assert.equal(payload.messages.length, 2);

  const [user, assistant] = payload.messages;
  assert.equal(user.role, "user");
  assert.equal(user.content_markdown, "Say hello");
  assert.equal(assistant.role, "assistant");
  assert.equal(assistant.content_markdown, "Hello from Qwen");
  assert.equal(assistant.external_parent_id, user.external_message_id);
});

test("kimi reverses newest-first ListMessages into chronological order", () => {
  const raw = {
    messages: [
      {
        id: "k3",
        role: "assistant",
        create_time: 1767225603,
        blocks: [{ type: "TEXT", text: { content: "Second answer" } }],
      },
      {
        id: "k2",
        role: "user",
        create_time: 1767225602,
        blocks: [{ type: "TEXT", text: { content: "Second question" } }],
      },
      {
        id: "k1",
        role: "assistant",
        create_time: 1767225601,
        scenario: "SCENARIO_K2D5",
        blocks: [{ type: "TEXT", text: { content: "First answer" } }],
      },
      {
        id: "k0",
        role: "user",
        create_time: 1767225600,
        blocks: [{ type: "TEXT", text: { content: "First question" } }],
      },
    ],
  };

  const url = new URL(
    "https://kimi.com/apiv2/kimi.gateway.chat.v1.ChatService/ListMessages",
  );
  assert.equal(adapters.kimiAdapter.matchesNetwork(url, "POST"), true);
  assert.equal(adapters.kimiAdapter.matchesNetwork(url, "GET"), false);

  const payloads = adapters.kimiAdapter.parseNetwork(
    url,
    JSON.stringify(raw),
    "application/json",
    JSON.stringify({ chat_id: "kimi-chat" }),
  );
  assert.equal(payloads.length, 1);
  const payload = payloads[0];
  assert.equal(payload.platform, "kimi");
  assert.equal(payload.external_id, "kimi-chat");
  assert.equal(payload.messages.length, 4);
  assert.deepEqual(
    payload.messages.map((message) => message.external_message_id),
    ["k0", "k1", "k2", "k3"],
  );
  assert.deepEqual(
    payload.messages.map((message) => message.role),
    ["user", "assistant", "user", "assistant"],
  );
  assert.equal(payload.messages[1].external_parent_id, "k0");
  assert.equal(payload.messages[1].content_markdown, "First answer");
  assert.equal(payload.messages[1].created_at, 1767225601000);
  assert.equal(payload.model_slug, "k2d5");
});

test("kimi returns nothing for metadata-only or malformed replies", () => {
  const url = new URL(
    "https://kimi.com/apiv2/kimi.gateway.chat.v1.ChatService/GetChat",
  );
  assert.deepEqual(
    adapters.kimiAdapter.parseNetwork(
      url,
      JSON.stringify({ chat: { id: "kimi-chat", title: "Empty" } }),
      "application/json",
      JSON.stringify({ chat_id: "kimi-chat" }),
    ),
    [],
  );
  assert.deepEqual(adapters.kimiAdapter.parseNetwork(url, "}{", "application/json"), []);
});

test("z.ai normalizes GLM chat history and streaming completions", () => {
  const history = {
    data: {
      chat: {
        id: "z1",
        title: "GLM test",
        messages: [
          { id: "z-m1", role: "user", content: "Hi GLM" },
          { id: "z-m2", parentId: "z-m1", role: "assistant", content: "Hello from GLM" },
        ],
      },
    },
  };

  const historyUrl = new URL("https://chat.z.ai/api/v1/chats/z1");
  assert.equal(adapters.zaiAdapter.matchesNetwork(historyUrl, "GET"), true);
  const payloads = adapters.zaiAdapter.parseNetwork(
    historyUrl,
    JSON.stringify(history),
    "application/json",
  );
  assert.equal(payloads.length, 1);
  assert.equal(payloads[0].platform, "zai");
  assert.equal(payloads[0].external_id, "z1");
  assert.equal(payloads[0].messages.length, 2);
  assert.equal(payloads[0].messages[1].external_parent_id, "z-m1");

  const body = [
    'data: {"data":{"delta":{"content":"GLM "}}}',
    'data: {"data":{"delta":{"content":"answer"}}}',
  ].join("\n");
  const streamUrl = new URL("https://chat.z.ai/api/v1/chat/completions");
  assert.equal(adapters.zaiAdapter.matchesNetwork(streamUrl, "POST"), true);
  const streamed = adapters.zaiAdapter.parseNetwork(
    streamUrl,
    body,
    "text/event-stream",
    JSON.stringify({
      chat_id: "z-live",
      model: "glm-4.6",
      messages: [{ role: "user", content: "Hello" }],
    }),
  );
  assert.equal(streamed.length, 1);
  assert.equal(streamed[0].external_id, "z-live");
  assert.equal(streamed[0].model_slug, "glm-4.6");
  assert.equal(streamed[0].messages[1].content_markdown, "GLM answer");
});

test("poe normalizes GraphQL message connections and skips chat breaks", () => {
  const raw = {
    data: {
      chatOfBot: {
        chatId: "poe-1",
        title: "Poe test",
        defaultBotObject: { displayName: "GPT-5" },
        messagesConnection: {
          edges: [
            {
              cursor: "c1",
              node: {
                messageId: 1001,
                author: "human",
                text: "Hello Poe",
                creationTime: 1767225600000000,
              },
            },
            {
              cursor: "c2",
              node: {
                messageId: 1002,
                author: "GPT-5",
                text: "Hello human",
                creationTime: 1767225601000000,
              },
            },
            {
              cursor: "c3",
              node: { messageId: 1003, author: "chat_break", text: "" },
            },
          ],
        },
      },
    },
  };

  const url = new URL("https://poe.com/api/gql_POST");
  assert.equal(adapters.poeAdapter.matchesNetwork(url, "POST"), true);
  assert.equal(adapters.poeAdapter.matchesNetwork(url, "GET"), false);

  const payloads = adapters.poeAdapter.parseNetwork(
    url,
    JSON.stringify(raw),
    "application/json",
  );
  assert.equal(payloads.length, 1);
  const payload = payloads[0];
  assert.equal(payload.platform, "poe");
  assert.equal(payload.external_id, "poe-1");
  assert.equal(payload.title, "Poe test");
  assert.equal(payload.model_slug, "GPT-5");
  assert.equal(payload.messages.length, 2);

  const [human, bot] = payload.messages;
  assert.equal(human.role, "user");
  assert.equal(human.external_message_id, "1001");
  assert.equal(human.created_at, 1767225600000);
  assert.equal(bot.role, "assistant");
  assert.equal(bot.external_parent_id, "1001");
  assert.equal(bot.content_markdown, "Hello human");
});

test("poe ignores unrelated GraphQL queries without throwing", () => {
  const url = new URL("https://poe.com/api/gql_POST");
  assert.deepEqual(adapters.poeAdapter.parseNetwork(url, "not json", "application/json"), []);
  assert.deepEqual(
    adapters.poeAdapter.parseNetwork(
      url,
      JSON.stringify({ data: { viewer: { id: 1 } } }),
      "application/json",
    ),
    [],
  );
});

test("meta ai normalizes persisted conversation edges", () => {
  const raw = {
    data: {
      conversation: {
        id: "meta-conv",
        displayTitle: "Meta test",
        createdAt: "2026-01-01T10:00:00.000Z",
        messages: {
          edges: [
            {
              node: {
                __typename: "UserMessage",
                messageId: "u1",
                userContent: "Hi Meta",
                createdAt: 1767261600000,
                branchPath: "0",
              },
            },
            {
              node: {
                __typename: "AssistantMessage",
                messageId: "a1",
                contentRenderer: { message: { content: "Hello from Meta" } },
                createdAt: 1767261601000,
                branchPath: "1",
              },
            },
          ],
        },
      },
    },
  };

  const url = new URL("https://meta.ai/api/graphql");
  assert.equal(adapters.metaAiAdapter.matchesNetwork(url, "POST"), true);
  assert.equal(adapters.metaAiAdapter.matchesNetwork(url, "GET"), false);

  const payloads = adapters.metaAiAdapter.parseNetwork(
    url,
    JSON.stringify(raw),
    "application/json",
  );
  assert.equal(payloads.length, 1);
  const payload = payloads[0];
  assert.equal(payload.platform, "meta_ai");
  assert.equal(payload.external_id, "meta-conv");
  assert.equal(payload.title, "Meta test");
  assert.equal(payload.created_at, 1767261600000);
  assert.equal(payload.messages.length, 2);
  assert.equal(payload.messages[0].role, "user");
  assert.equal(payload.messages[0].content_markdown, "Hi Meta");
  assert.equal(payload.messages[1].external_parent_id, "u1");
  assert.equal(payload.messages[1].content_markdown, "Hello from Meta");
});

test("meta ai merges sendMessageStream envelopes into one answer", () => {
  const body = [
    'data: {"data":{"node":{"user_message":{"id":"meta-conv_1","content":"Draw a cat"}}}}',
    'data: {"data":{"node":{"bot_response_message":{"id":"meta-conv_2_0","composed_text":{"content":["A "]}}}}}',
    'data: {"data":{"node":{"bot_response_message":{"id":"meta-conv_2_0","composed_text":{"content":["A cat"]},"streaming_state":"OVERALL_DONE"}}}}',
  ].join("\n");

  const url = new URL("https://meta.ai/api/graphql");
  const payloads = adapters.metaAiAdapter.parseNetwork(
    url,
    body,
    "text/event-stream",
    JSON.stringify({
      doc_id: "abc",
      variables: { conversationId: "meta-conv" },
    }),
  );
  assert.equal(payloads.length, 1);
  const payload = payloads[0];
  assert.equal(payload.external_id, "meta-conv");
  assert.equal(payload.messages.length, 2);
  assert.equal(payload.messages[0].content_markdown, "Draw a cat");
  assert.equal(payload.messages[1].content_markdown, "A cat");
  assert.equal(
    payload.messages[1].external_parent_id,
    payload.messages[0].external_message_id,
  );
});

test("meta ai rejects malformed payloads", () => {
  const url = new URL("https://meta.ai/api/graphql");
  assert.deepEqual(adapters.metaAiAdapter.parseNetwork(url, "garbage", "application/json"), []);
  assert.deepEqual(
    adapters.metaAiAdapter.parseNetwork(
      url,
      JSON.stringify({ data: { conversation: { id: "x", messages: { edges: [] } } } }),
      "application/json",
    ),
    [],
  );
});


test("copilot normalizes persisted conversations and streamed text events", () => {
  const history = {
    conversationId: "cop-1",
    title: "Copilot test",
    messages: [
      {
        messageId: "c1",
        author: "user",
        text: "Help me refactor",
        createdAt: "2026-01-01T10:00:00.000Z",
      },
      {
        messageId: "c2",
        author: "bot",
        text: "Sure, start with modules.",
        createdAt: "2026-01-01T10:00:05.000Z",
      },
    ],
  };

  const historyUrl = new URL("https://copilot.microsoft.com/c/api/conversations/cop-1");
  assert.equal(adapters.copilotAdapter.matchesNetwork(historyUrl, "GET"), true);
  assert.equal(adapters.copilotAdapter.matchesNetwork(historyUrl, "POST"), false);

  const payloads = adapters.copilotAdapter.parseNetwork(
    historyUrl,
    JSON.stringify(history),
    "application/json",
  );
  assert.equal(payloads.length, 1);
  const payload = payloads[0];
  assert.equal(payload.platform, "copilot");
  assert.equal(payload.external_id, "cop-1");
  assert.equal(payload.title, "Copilot test");
  assert.equal(payload.messages.length, 2);
  assert.equal(payload.messages[1].external_parent_id, "c1");
  assert.equal(payload.messages[1].role, "assistant");

  const body = [
    'data: {"text":"Here "}',
    'data: {"text":"Here is the answer"}',
  ].join("\n");
  const streamUrl = new URL("https://copilot.microsoft.com/c/api/chat");
  assert.equal(adapters.copilotAdapter.matchesNetwork(streamUrl, "POST"), true);
  const streamed = adapters.copilotAdapter.parseNetwork(
    streamUrl,
    body,
    "text/event-stream",
    JSON.stringify({ conversationId: "cop-live", message: "Summarize" }),
  );
  assert.equal(streamed.length, 1);
  assert.equal(streamed[0].external_id, "cop-live");
  assert.equal(streamed[0].messages.length, 2);
  assert.equal(streamed[0].messages[0].content_markdown, "Summarize");
  assert.equal(streamed[0].messages[1].content_markdown, "Here is the answer");
});

test("copilot rejects malformed payloads", () => {
  const url = new URL("https://copilot.microsoft.com/c/api/conversations/cop-1");
  assert.deepEqual(adapters.copilotAdapter.parseNetwork(url, "nope", "application/json"), []);
  assert.deepEqual(
    adapters.copilotAdapter.parseNetwork(url, JSON.stringify({ title: "Empty" }), "application/json"),
    [],
  );
});

test("perplexity normalizes thread entries with media and parents", () => {
  const raw = {
    thread_id: "pp-1",
    thread_title: "Perplexity test",
    entries: [
      { entry_uuid: "e1", parent_uuid: null, query_str: "What is a vault?" },
      {
        entry_uuid: "e2",
        parent_uuid: "e1",
        blocks: [
          { intended_usage: "ask_text", markdown_block: { answer: "A portable folder." } },
          {
            intended_usage: "media",
            media_block: {
              media_items: [{ url: "https://ppl-ai-file-upload.s3.amazonaws.com/diagram.png" }],
            },
          },
        ],
      },
      { entry_uuid: "e3", parent_uuid: "e2", query_str: "Follow-up" },
    ],
  };

  const url = new URL("https://www.perplexity.ai/api/thread/pp-1");
  assert.equal(adapters.perplexityAdapter.matchesNetwork(url, "GET"), true);
  assert.equal(adapters.perplexityAdapter.matchesNetwork(url, "DELETE"), false);

  const payloads = adapters.perplexityAdapter.parseNetwork(
    url,
    JSON.stringify(raw),
    "application/json",
  );
  assert.equal(payloads.length, 1);
  const payload = payloads[0];
  assert.equal(payload.platform, "perplexity");
  assert.equal(payload.external_id, "pp-1");
  assert.equal(payload.title, "Perplexity test");
  assert.equal(payload.messages.length, 3);

  const request = payload.messages.find((message) => message.external_message_id === "e1");
  const answer = payload.messages.find((message) => message.external_message_id === "e2");
  assert.equal(request.role, "user");
  assert.equal(request.content_markdown, "What is a vault?");
  assert.equal(answer.role, "assistant");
  assert.equal(answer.content_markdown, "A portable folder.");
  assert.equal(answer.external_parent_id, "e1");
  assert.equal(answer.assets.length, 1);
  assert.equal(answer.assets[0].asset_type, "image");
});

test("perplexity merges the growing ask stream into one answer", () => {
  const body = [
    'data: {"backend_uuid":"pp-live","text":"The answer"}',
    'data: {"backend_uuid":"pp-live","text":"The answer is 4"}',
  ].join("\n");
  const url = new URL("https://www.perplexity.ai/rest/sse/perplexity_ask");
  assert.equal(adapters.perplexityAdapter.matchesNetwork(url, "POST"), true);

  const payloads = adapters.perplexityAdapter.parseNetwork(
    url,
    body,
    "text/event-stream",
    JSON.stringify({ query_str: "What is 2+2?", params: { model_preference: "sonar" } }),
  );
  assert.equal(payloads.length, 1);
  assert.equal(payloads[0].external_id, "pp-live");
  assert.equal(payloads[0].model_slug, "sonar");
  assert.equal(payloads[0].messages[0].content_markdown, "What is 2+2?");
  assert.equal(payloads[0].messages[1].content_markdown, "The answer is 4");
});

test("pi reads conversation history and cumulative stream text", () => {
  const history = {
    messages: [
      { id: "p1", role: "user", text: "Question" },
      { id: "p2", role: "assistant", text: "Answer" },
    ],
  };
  const historyUrl = new URL("https://pi.ai/api/conversations/pi-1");
  assert.equal(adapters.piAdapter.matchesNetwork(historyUrl, "GET"), true);

  const payloads = adapters.piAdapter.parseNetwork(
    historyUrl,
    JSON.stringify(history),
    "application/json",
  );
  assert.equal(payloads.length, 1);
  assert.equal(payloads[0].external_id, "pi-1");
  assert.equal(payloads[0].messages.length, 2);

  const body = [
    'data: {"text":"Hello"}',
    'data: {"text":"Hello there","conversation":{"id":"pi-live"}}',
  ].join("\n");
  const streamUrl = new URL("https://pi.ai/api/chat");
  assert.equal(adapters.piAdapter.matchesNetwork(streamUrl, "POST"), true);
  const streamed = adapters.piAdapter.parseNetwork(
    streamUrl,
    body,
    "text/event-stream",
    JSON.stringify({ text: "Say hi", conversation_id: "pi-live" }),
  );
  assert.equal(streamed.length, 1);
  assert.equal(streamed[0].external_id, "pi-live");
  assert.equal(streamed[0].messages[0].content_markdown, "Say hi");
  assert.equal(streamed[0].messages[1].content_markdown, "Hello there");
});

test("character ai normalizes history messages and streaming turns", () => {
  const history = {
    messages: [
      { id: "m1", text: "Hi bot", src__is_human: true, src__name: "User", src_char: { name: "Alex" } },
      { id: "m2", text: "Hi human", src__is_human: false, src_char: { name: "Alex" } },
    ],
  };
  const historyUrl = new URL(
    "https://plus.character.ai/chat/history/msgs/user/?history_external_id=char-1",
  );
  assert.equal(adapters.characterAiAdapter.matchesNetwork(historyUrl, "POST"), true);
  assert.equal(adapters.characterAiAdapter.matchesNetwork(historyUrl, "GET"), false);

  const payloads = adapters.characterAiAdapter.parseNetwork(
    historyUrl,
    JSON.stringify(history),
    "application/json",
  );
  assert.equal(payloads.length, 1);
  assert.equal(payloads[0].platform, "character_ai");
  assert.equal(payloads[0].external_id, "char-1");
  assert.equal(payloads[0].messages.length, 2);
  assert.equal(payloads[0].messages[0].role, "user");
  assert.equal(payloads[0].messages[1].role, "assistant");
  assert.equal(payloads[0].messages[1].external_parent_id, "m1");

  const body = [
    'data: {"turn":{"turn_key":{"turn_id":"t1","chat_id":"char-live"},"primary_candidate_id":"cand-1","candidates":[{"candidate_id":"cand-1","raw_content":"Hello"}]}}',
    'data: {"turn":{"turn_key":{"turn_id":"t1","chat_id":"char-live"},"primary_candidate_id":"cand-1","candidates":[{"candidate_id":"cand-1","raw_content":"Hello there"}]}}',
  ].join("\n");
  const streamUrl = new URL("https://plus.character.ai/chat/streaming/");
  assert.equal(adapters.characterAiAdapter.matchesNetwork(streamUrl, "POST"), true);
  const streamed = adapters.characterAiAdapter.parseNetwork(
    streamUrl,
    body,
    "text/event-stream",
    JSON.stringify({ history_external_id: "char-live", message: "Say hello" }),
  );
  assert.equal(streamed.length, 1);
  assert.equal(streamed[0].external_id, "char-live");
  assert.equal(streamed[0].messages[1].content_markdown, "Hello there");
});

test("you.com appends chat tokens into one prompt/answer pair", () => {
  const body = [
    'data: {"youChatToken":"Searching "}',
    'data: {"youChatToken":"done"}',
  ].join("\n");
  const url = new URL("https://you.com/api/streamingSearch?q=find+docs&chatId=you-1");
  assert.equal(adapters.youComAdapter.matchesNetwork(url, "GET"), true);
  assert.equal(adapters.youComAdapter.matchesNetwork(url, "POST"), false);

  const payloads = adapters.youComAdapter.parseNetwork(url, body, "text/event-stream");
  assert.equal(payloads.length, 1);
  assert.equal(payloads[0].platform, "you_com");
  assert.equal(payloads[0].external_id, "you-1");
  assert.equal(payloads[0].messages[0].content_markdown, "find docs");
  assert.equal(payloads[0].messages[1].content_markdown, "Searching done");
});

test("wave 4 adapters reject malformed payloads", () => {
  const cases = [
    [adapters.perplexityAdapter, "https://www.perplexity.ai/api/thread/pp-1"],
    [adapters.piAdapter, "https://pi.ai/api/conversations/pi-1"],
    [adapters.characterAiAdapter, "https://plus.character.ai/chat/history/msgs/user/?history_external_id=x"],
    [adapters.youComAdapter, "https://you.com/api/streamingSearch?q=x"],
  ];
  for (const [adapter, raw] of cases) {
    const url = new URL(raw);
    assert.deepEqual(adapter.parseNetwork(url, "}{ not json", "application/json"), []);
    assert.deepEqual(adapter.parseNetwork(url, "", "application/json"), []);
  }
});

test("platformFromUrl maps every supported web host", () => {
  assert.equal(adapters.platformFromUrl("https://chat.mistral.ai/chat/1"), "mistral");
  assert.equal(adapters.platformFromUrl("https://chat.qwen.ai/c/1"), "qwen");
  assert.equal(adapters.platformFromUrl("https://kimi.com/chat/1"), "kimi");
  assert.equal(adapters.platformFromUrl("https://chat.z.ai/c/1"), "zai");
  assert.equal(adapters.platformFromUrl("https://poe.com/chat/1"), "poe");
  assert.equal(adapters.platformFromUrl("https://meta.ai/prompt/1"), "meta_ai");
  assert.equal(adapters.platformFromUrl("https://copilot.microsoft.com/chats/1"), "copilot");
  assert.equal(adapters.platformFromUrl("https://www.perplexity.ai/search/1"), "perplexity");
  assert.equal(adapters.platformFromUrl("https://pi.ai/talk"), "pi");
  assert.equal(adapters.platformFromUrl("https://character.ai/chat/1"), "character_ai");
  assert.equal(adapters.platformFromUrl("https://you.com/chat/1"), "you_com");
  assert.equal(adapters.platformFromUrl("https://example.com/"), null);
  assert.equal(adapters.platformFromUrl("not a url"), null);
  for (const platform of [
    "mistral",
    "qwen",
    "kimi",
    "zai",
    "poe",
    "meta_ai",
    "copilot",
    "perplexity",
    "pi",
    "character_ai",
    "you_com",
  ]) {
    assert.ok(adapters.SUPPORTED_PLATFORMS.includes(platform));
  }
});

test("conversationUrlFromHref normalizes history links per platform", () => {
  assert.equal(
    adapters.conversationUrlFromHref(
      "gemini",
      "/app/c_abc123def",
      "https://gemini.google.com/app",
    ),
    "https://gemini.google.com/app/c_abc123def",
  );
  assert.equal(
    adapters.conversationUrlFromHref(
      "chatgpt",
      "/c/11111111-2222-3333-4444-555555555555?model=gpt-4o",
      "https://chatgpt.com/",
    ),
    "https://chatgpt.com/c/11111111-2222-3333-4444-555555555555",
  );
  assert.equal(
    adapters.conversationUrlFromHref("claude", "/chat/abc-def-123", "https://claude.ai/"),
    "https://claude.ai/chat/abc-def-123",
  );
  assert.equal(
    adapters.conversationUrlFromHref(
      "grok",
      "/i/grok?conversation=123456789",
      "https://x.com/i/grok",
    ),
    "https://x.com/i/grok?conversation=123456789",
  );
  assert.equal(
    adapters.conversationUrlFromHref("deepseek", "/a/chat/s/abc-1234", "https://chat.deepseek.com/"),
    "https://chat.deepseek.com/a/chat/s/abc-1234",
  );
  assert.equal(
    adapters.conversationUrlFromHref("claude", "/chat/new", "https://claude.ai/"),
    null,
  );
  assert.equal(
    adapters.conversationUrlFromHref("chatgpt", "/c/settings", "https://chatgpt.com/"),
    null,
  );
  assert.equal(
    adapters.conversationUrlFromHref(
      "chatgpt",
      "https://evil.example/c/11111111-2222",
      "https://chatgpt.com/",
    ),
    null,
  );
  assert.equal(
    adapters.conversationUrlFromHref("gemini", "javascript:void(0)", "https://gemini.google.com/app"),
    null,
  );
});

test("listChatGptConversationUrls pages through the backend conversation list", async () => {
  const calls = [];
  const mockFetch = async (url, init) => {
    calls.push({ url, init });
    if (url.endsWith("/api/auth/session")) {
      return { ok: true, json: async () => ({ accessToken: "secret-token" }) };
    }
    if (url.includes("/backend-api/conversations?")) {
      return {
        ok: true,
        json: async () => ({
          total: 2,
          items: [{ id: "11111111-aaaa-bbbb-cccc-111111111111" }, { id: "22222222-aaaa-bbbb-cccc-222222222222" }],
        }),
      };
    }
    return { ok: false, json: async () => null };
  };
  const urls = await adapters.listChatGptConversationUrls("https://chatgpt.com/", mockFetch);
  assert.deepEqual(urls, [
    "https://chatgpt.com/c/11111111-aaaa-bbbb-cccc-111111111111",
    "https://chatgpt.com/c/22222222-aaaa-bbbb-cccc-222222222222",
  ]);
  assert.equal(calls[1].init.headers.authorization, "Bearer secret-token");
  assert.match(calls[1].url, /offset=0&limit=100/);
});

test("listChatGptConversationUrls returns [] when the session is unavailable", async () => {
  const urls = await adapters.listChatGptConversationUrls("https://chatgpt.com/", async () => ({
    ok: false,
    json: async () => null,
  }));
  assert.deepEqual(urls, []);
});

test("listClaudeConversationUrls enumerates organization conversations", async () => {
  const calls = [];
  const mockFetch = async (url) => {
    calls.push(url);
    if (url.endsWith("/api/organizations")) {
      return { ok: true, json: async () => [{ uuid: "org-1" }] };
    }
    if (url.includes("/api/organizations/org-1/chat_conversations")) {
      if (url.includes("offset=0")) {
        return { ok: true, json: async () => [{ uuid: "conv-aaaa" }, { uuid: "conv-bbbb" }] };
      }
      return { ok: true, json: async () => [] };
    }
    return { ok: false, json: async () => null };
  };
  const urls = await adapters.listClaudeConversationUrls("https://claude.ai/", mockFetch);
  assert.deepEqual(urls, [
    "https://claude.ai/chat/conv-aaaa",
    "https://claude.ai/chat/conv-bbbb",
  ]);
  assert.ok(calls.some((url) => url.includes("offset=2")));
});

function fakeDocument(hrefs) {
  const anchors = hrefs.map((href) => ({
    getAttribute: (name) => (name === "href" ? href : null),
    parentElement: null,
  }));
  return {
    defaultView: null,
    body: null,
    documentElement: null,
    querySelectorAll: (selector) => (selector === "a[href]" ? anchors : []),
  };
}

test("collectConversationUrls scans sidebar links, dedupes and skips non-conversations", async () => {
  const doc = fakeDocument([
    "/app/c_abc123def",
    "/app/c_def456ghi",
    "/app/settings",
    "https://evil.example/app/c_hij789xyz",
    "/app/c_abc123def",
    "javascript:void(0)",
  ]);
  const urls = await adapters.collectConversationUrls(
    "gemini",
    doc,
    "https://gemini.google.com/app",
    {
      fetchImpl: async () => {
        throw new Error("gemini discovery must stay DOM-based");
      },
    },
  );
  assert.deepEqual(urls, [
    "https://gemini.google.com/app/c_abc123def",
    "https://gemini.google.com/app/c_def456ghi",
  ]);
});

test("collectConversationUrls merges API listing with DOM sidebar links", async () => {
  const doc = fakeDocument([
    "/c/22222222-aaaa-bbbb-cccc-222222222222",
    "/c/33333333-aaaa-bbbb-cccc-333333333333",
  ]);
  const mockFetch = async (url) => {
    if (url.endsWith("/api/auth/session")) {
      return { ok: true, json: async () => ({ accessToken: "token" }) };
    }
    if (url.includes("/backend-api/conversations?")) {
      return {
        ok: true,
        json: async () => ({
          total: 2,
          items: [{ id: "11111111-aaaa-bbbb-cccc-111111111111" }, { id: "22222222-aaaa-bbbb-cccc-222222222222" }],
        }),
      };
    }
    return { ok: false, json: async () => null };
  };
  const urls = await adapters.collectConversationUrls(
    "chatgpt",
    doc,
    "https://chatgpt.com/",
    { fetchImpl: mockFetch },
  );
  assert.deepEqual(urls, [
    "https://chatgpt.com/c/11111111-aaaa-bbbb-cccc-111111111111",
    "https://chatgpt.com/c/22222222-aaaa-bbbb-cccc-222222222222",
    "https://chatgpt.com/c/33333333-aaaa-bbbb-cccc-333333333333",
  ]);
});

test("all adapters ignore unrelated URLs", () => {
  const url = new URL("https://example.com/api/whatever");
  assert.equal(adapters.chatgptAdapter.matchesNetwork(url, "GET"), false);
  assert.equal(adapters.claudeAdapter.matchesNetwork(url, "GET"), false);
  assert.equal(adapters.geminiAdapter.matchesNetwork(url, "POST"), false);
  assert.equal(adapters.grokAdapter.matchesNetwork(url, "POST"), false);
  assert.equal(adapters.deepseekAdapter.matchesNetwork(url, "GET"), false);
  assert.equal(adapters.mistralAdapter.matchesNetwork(url, "GET"), false);
  assert.equal(adapters.qwenAdapter.matchesNetwork(url, "POST"), false);
  assert.equal(adapters.kimiAdapter.matchesNetwork(url, "POST"), false);
  assert.equal(adapters.zaiAdapter.matchesNetwork(url, "GET"), false);
  assert.equal(adapters.poeAdapter.matchesNetwork(url, "POST"), false);
  assert.equal(adapters.metaAiAdapter.matchesNetwork(url, "POST"), false);
  assert.equal(adapters.copilotAdapter.matchesNetwork(url, "GET"), false);
  assert.equal(adapters.perplexityAdapter.matchesNetwork(url, "GET"), false);
  assert.equal(adapters.piAdapter.matchesNetwork(url, "POST"), false);
  assert.equal(adapters.characterAiAdapter.matchesNetwork(url, "POST"), false);
  assert.equal(adapters.youComAdapter.matchesNetwork(url, "GET"), false);
});

test("appendDeltaText keeps repeated prefix tokens and readOpenAiStream separates thinking", () => {
  assert.equal(adapters.appendDeltaText("I think ", "I"), "I think I");
  assert.equal(adapters.appendDeltaText("The quick ", "The"), "The quick The");
  const sse = [
    'data: {"choices":[{"delta":{"phase":"think","content":"I plan "}}]}',
    'data: {"choices":[{"delta":{"phase":"think","content":"I"}}]}',
    'data: {"choices":[{"delta":{"content":"The answer is "}}]}',
    'data: {"choices":[{"delta":{"content":"The"}}]}',
    'data: {"choices":[{"delta":{"content":" 42."}}]}',
    "data: [DONE]",
  ].join("\n");
  const parsed = adapters.readOpenAiStream(sse);
  assert.equal(parsed.thinking, "I plan I");
  assert.equal(parsed.text, "The answer is The 42.");
});

test("chatgpt walks skipped intermediate nodes, reads message.metadata.attachments and thoughts", () => {
  const payload = {
    conversation_id: "conv-p0-gpt",
    title: "Reasoning test",
    create_time: 1700000000,
    update_time: 1700000010,
    mapping: {
      root: { id: "root", parent: null, message: null },
      u1: {
        id: "u1",
        parent: "root",
        message: {
          id: "u1",
          author: { role: "user" },
          create_time: 1700000001,
          content: { content_type: "text", parts: ["Check this PDF"] },
          metadata: {
            attachments: [
              { id: "file-1", name: "spec.pdf", mime_type: "application/pdf" },
            ],
          },
        },
      },
      thought1: {
        id: "thought1",
        parent: "u1",
        message: {
          id: "thought1",
          author: { role: "assistant" },
          create_time: 1700000002,
          content: {
            content_type: "thoughts",
            thoughts: [{ summary: "Plan", content: "Inspect document carefully." }],
          },
        },
      },
      a1: {
        id: "a1",
        parent: "thought1",
        message: {
          id: "a1",
          author: { role: "assistant" },
          create_time: 1700000003,
          content: { content_type: "text", parts: ["Everything looks good."] },
        },
      },
    },
  };
  const results = adapters.chatgptAdapter.parseNetwork(
    new URL("https://chatgpt.com/backend-api/conversation/conv-p0-gpt"),
    JSON.stringify(payload),
    "application/json",
    null,
  );
  assert.equal(results.length, 1);
  const conv = results[0];
  assert.equal(conv.replace_messages, true);
  assert.equal(conv.messages.length, 2);
  assert.equal(conv.messages[0].assets.length, 1);
  assert.equal(conv.messages[0].assets[0].original_filename, "spec.pdf");
  assert.equal(conv.messages[1].external_parent_id, "u1");
  assert.match(conv.messages[1].thinking_markdown ?? "", /Inspect document carefully/);
});

test("chatgpt parses live POST completion SSE streams", () => {
  const url = new URL("https://chatgpt.com/backend-api/f/conversation");
  assert.equal(adapters.chatgptAdapter.matchesNetwork(url, "POST"), true);
  const reqBody = JSON.stringify({
    conversation_id: "conv-live-1",
    parent_message_id: "parent-0",
    model: "gpt-4o",
    messages: [{ id: "u-live", author: { role: "user" }, content: { parts: ["Hi there"] } }],
  });
  const sse = [
    'data: {"conversation_id":"conv-live-1","v":{"message":{"id":"a-live","author":{"role":"assistant"},"content":{"parts":["Hello"]},"create_time":1700000005}}}',
    'data: {"v":" world!","o":"append","p":"/message/content/parts/0"}',
    "data: [DONE]",
  ].join("\n");
  const results = adapters.chatgptAdapter.parseNetwork(url, sse, "text/event-stream", reqBody);
  assert.equal(results.length, 1);
  assert.equal(results[0].messages.length, 2);
  assert.equal(results[0].messages[0].content_markdown, "Hi there");
  assert.equal(results[0].messages[1].content_markdown, "Hello world!");
});

test("claude captures files_v2, relative URLs, artifacts and live completion SSE", () => {
  const conv = {
    uuid: "cl-v2-1",
    name: "Claude P0",
    chat_messages: [
      {
        uuid: "m1",
        sender: "human",
        text: "See attachment",
        created_at: "2026-01-01T00:00:00Z",
        files_v2: [
          {
            file_uuid: "fv2-1",
            file_name: "diagram.png",
            file_kind: "image",
            preview_asset: { url: "/api/organizations/org/files/fv2-1/preview" },
          },
        ],
      },
      {
        uuid: "m2",
        parent_message_uuid: "m1",
        sender: "assistant",
        created_at: "2026-01-01T00:00:01Z",
        content: [
          {
            type: "tool_use",
            name: "artifacts",
            input: { id: "art-1", title: "Demo", type: "text/html", content: "<h1>Hi</h1>" },
          },
        ],
      },
    ],
  };
  const [parsed] = adapters.claudeAdapter.parseNetwork(
    new URL("https://claude.ai/api/organizations/org/chat_conversations/cl-v2-1"),
    JSON.stringify(conv),
    "application/json",
    null,
  );
  assert.equal(parsed.messages[0].assets[0].source_url, "https://claude.ai/api/organizations/org/files/fv2-1/preview");
  assert.equal(parsed.messages[1].assets[0].asset_type, "code_artifact");
  assert.equal(parsed.messages[1].assets[0].inline_text_content, "<h1>Hi</h1>");

  const streamUrl = new URL("https://claude.ai/api/organizations/org/chat_conversations/cl-v2-1/completion");
  assert.equal(adapters.claudeAdapter.matchesNetwork(streamUrl, "POST"), true);
  const sse = [
    'data: {"delta":{"type":"thinking_delta","thinking":"Thinking..."}}',
    'data: {"delta":{"type":"text_delta","text":"Answer!"}}',
  ].join("\n");
  const [streamed] = adapters.claudeAdapter.parseNetwork(
    streamUrl,
    sse,
    "text/event-stream",
    JSON.stringify({ prompt: "Hello Claude" }),
  );
  assert.equal(streamed.messages[0].content_markdown, "Hello Claude");
  assert.equal(streamed.messages[1].thinking_markdown, "Thinking...");
  assert.equal(streamed.messages[1].content_markdown, "Answer!");
});

test("grok concatenates NDJSON token deltas and resolves relative image URLs", () => {
  const ndjson = [
    JSON.stringify({ result: { conversation: { conversationId: "grok-nd-1" } } }),
    JSON.stringify({ result: { response: { responseId: "r1", token: "Hello ", isThinking: false } } }),
    JSON.stringify({ result: { response: { responseId: "r1", token: "Hello", isThinking: false } } }),
    JSON.stringify({ result: { response: { responseId: "r1", token: " thinking", isThinking: true } } }),
    JSON.stringify({
      result: {
        response: {
          responseId: "r1",
          modelResponse: {
            responseId: "r1",
            sender: "assistant",
            generatedImageUrls: ["users/u1/generated/pic.png"],
          },
        },
      },
    }),
  ].join("\n");
  const [parsed] = adapters.grokAdapter.parseNetwork(
    new URL("https://grok.com/rest/app-chat/conversations/new"),
    ndjson,
    "application/x-ndjson",
    JSON.stringify({ message: "Draw something" }),
  );
  assert.equal(parsed.external_id, "grok-nd-1");
  const assistant = parsed.messages.find((m) => m.role === "assistant");
  assert.equal(assistant.content_markdown, "Hello Hello");
  assert.equal(assistant.thinking_markdown, "thinking");
  assert.equal(assistant.assets[0].source_url, "https://assets.grok.com/users/u1/generated/pic.png");
});

test("deepseek parses top-level content/files and live completion SSE", () => {
  const hist = {
    data: {
      biz_data: {
        chat_session: { id: "ds-top-1", title: "Top level" },
        chat_messages: [
          {
            message_id: 1,
            role: "USER",
            content: "Check file",
            files: [{ id: 10, file_name: "notes.txt", mime_type: "text/plain" }],
          },
          {
            message_id: 2,
            parent_id: 1,
            role: "ASSISTANT",
            reasoning_content: "Step 1",
            content: "Done.",
          },
        ],
      },
    },
  };
  const [parsed] = adapters.deepseekAdapter.parseNetwork(
    new URL("https://chat.deepseek.com/api/v0/chat/history_messages?chat_session_id=ds-top-1"),
    JSON.stringify(hist),
    "application/json",
    null,
  );
  assert.equal(parsed.messages[0].content_markdown, "Check file");
  assert.equal(parsed.messages[0].assets.length, 1);
  assert.equal(parsed.messages[1].thinking_markdown, "Step 1");
  assert.equal(parsed.messages[1].content_markdown, "Done.");

  const compUrl = new URL("https://chat.deepseek.com/api/v0/chat/completion");
  assert.equal(adapters.deepseekAdapter.matchesNetwork(compUrl, "POST"), true);
  const sse = [
    'data: {"p":"response/thinking_content","v":"hmm"}',
    'data: {"p":"response/content","v":"42"}',
  ].join("\n");
  const [streamed] = adapters.deepseekAdapter.parseNetwork(
    compUrl,
    sse,
    "text/event-stream",
    JSON.stringify({ chat_session_id: "ds-top-1", prompt: "What?" }),
  );
  assert.equal(streamed.messages[0].content_markdown, "What?");
  assert.equal(streamed.messages[1].thinking_markdown, "hmm");
  assert.equal(streamed.messages[1].content_markdown, "42");
});

test("P2.1 mistral handles Vercel AI SDK stream and tRPC envelopes", () => {
  const chatUrl = new URL("https://chat.mistral.ai/api/chat");
  assert.equal(adapters.mistralAdapter.matchesNetwork(chatUrl, "POST"), true);
  const stream = [
    '2:[{"chatId":"mis-1","model":"mistral-large"}]',
    'g:"Let me think."',
    '0:"Hello "',
    '0:"Mistral!"',
  ].join("\n");
  const [streamed] = adapters.mistralAdapter.parseNetwork(
    chatUrl,
    stream,
    "text/plain",
    JSON.stringify({ messages: [{ role: "user", content: "Hi" }] }),
  );
  assert.equal(streamed.external_id, "mis-1");
  assert.equal(streamed.messages[1].thinking_markdown, "Let me think.");
  assert.equal(streamed.messages[1].content_markdown, "Hello Mistral!");

  const trpcUrl = new URL("https://chat.mistral.ai/api/trpc/chat.get");
  assert.equal(adapters.mistralAdapter.matchesNetwork(trpcUrl, "GET"), true);
  const [trpc] = adapters.mistralAdapter.parseNetwork(
    trpcUrl,
    JSON.stringify({
      result: {
        data: {
          json: {
            id: "mis-trpc-1",
            title: "tRPC chat",
            messages: [{ id: "m1", role: "user", content: "Test" }],
          },
        },
      },
    }),
    "application/json",
  );
  assert.equal(trpc.external_id, "mis-trpc-1");
});

test("P2.1 perplexity emits both user and assistant when entry has query_str and blocks", () => {
  const url = new URL("https://www.perplexity.ai/rest/thread/my-slug");
  assert.equal(adapters.perplexityAdapter.matchesNetwork(url, "GET"), true);
  const [payload] = adapters.perplexityAdapter.parseNetwork(
    url,
    JSON.stringify({
      thread_id: "pplx-1",
      entries: [
        {
          entry_uuid: "e1",
          query_str: "What is Rust?",
          blocks: [{ markdown_block: { answer: "A systems language." } }],
        },
      ],
    }),
    "application/json",
  );
  assert.equal(payload.messages.length, 2);
  assert.equal(payload.messages[0].role, "user");
  assert.equal(payload.messages[0].content_markdown, "What is Rust?");
  assert.equal(payload.messages[1].role, "assistant");
  assert.equal(payload.messages[1].content_markdown, "A systems language.");
  assert.equal(payload.messages[1].external_parent_id, payload.messages[0].external_message_id);

  const askUrl = new URL("https://www.perplexity.ai/rest/sse/perplexity_ask");
  const sse = 'data: {"backend_uuid":"pplx-sse","blocks":[{"markdown_block":{"chunks":["Hi"," there"]}}]}';
  const [ask] = adapters.perplexityAdapter.parseNetwork(
    askUrl,
    sse,
    "text/event-stream",
    JSON.stringify({ query: "Greet me" }),
  );
  assert.equal(ask.external_id, "pplx-sse");
  assert.equal(ask.messages[1].content_markdown, "Hi there");
});

test("P2.1 copilot supports /history results and WS frames", () => {
  const histUrl = new URL("https://copilot.microsoft.com/c/api/conversations/cop-1/history");
  assert.equal(adapters.copilotAdapter.matchesNetwork(histUrl, "GET"), true);
  const [hist] = adapters.copilotAdapter.parseNetwork(
    histUrl,
    JSON.stringify({
      results: [
        { id: "c1", author: "user", text: "Hello" },
        { id: "c2", author: "bot", text: "World" },
      ],
    }),
    "application/json",
  );
  assert.equal(hist.external_id, "cop-1");
  assert.equal(hist.messages.length, 2);

  const wsUrl = new URL("wss://copilot.microsoft.com/c/api/chat");
  assert.equal(adapters.copilotAdapter.matchesNetwork(wsUrl, "WS"), true);
  const wsBody = [
    JSON.stringify({ event: "appendText", text: "Hi ", conversationId: "cop-ws" }),
    JSON.stringify({ event: "appendText", text: "Copilot!", conversationId: "cop-ws" }),
  ].join("\n");
  const [ws] = adapters.copilotAdapter.parseNetwork(
    wsUrl,
    wsBody,
    "application/x-ndjson",
    JSON.stringify({ prompt: "Say hi" }),
  );
  assert.equal(ws.external_id, "cop-ws");
  assert.equal(ws.messages[1].content_markdown, "Hi Copilot!");
});

test("P2.1 character_ai supports Neo /turns/ with sibling candidates and WS", () => {
  const url = new URL("https://neo.character.ai/turns/cai-chat-1/");
  assert.equal(adapters.characterAiAdapter.matchesNetwork(url, "GET"), true);
  const [payload] = adapters.characterAiAdapter.parseNetwork(
    url,
    JSON.stringify({
      turns: [
        {
          turn_key: { chat_id: "cai-chat-1", turn_id: "t1" },
          author: { is_human: true, name: "User" },
          candidates: [{ candidate_id: "u0", raw_content: "Hi!" }],
          primary_candidate_id: "u0",
          create_time: "2025-01-02T10:00:00Z",
        },
        {
          turn_key: { chat_id: "cai-chat-1", turn_id: "t2" },
          author: { is_human: false, name: "HelperBot" },
          candidates: [
            { candidate_id: "a1", raw_content: "Hello!" },
            { candidate_id: "a2", raw_content: "Greetings!" },
          ],
          primary_candidate_id: "a1",
          create_time: "2025-01-02T10:00:01Z",
        },
      ],
    }),
    "application/json",
  );
  assert.equal(payload.messages.length, 3);
  assert.equal(payload.messages[1].external_parent_id, "t1");
  assert.equal(payload.messages[2].external_parent_id, "t1");

  const wsUrl = new URL("wss://neo.character.ai/ws/");
  assert.equal(adapters.characterAiAdapter.matchesNetwork(wsUrl, "WS"), true);
  const wsBody = JSON.stringify({
    turn: {
      turn_key: { chat_id: "cai-ws" },
      primary_candidate_id: "c1",
      candidates: [{ candidate_id: "c1", raw_content: "Live reply" }],
    },
  });
  const [ws] = adapters.characterAiAdapter.parseNetwork(wsUrl, wsBody, "application/x-ndjson");
  assert.equal(ws.external_id, "cai-ws");
  assert.equal(ws.messages[0].content_markdown, "Live reply");
});

test("P2.1 meta_ai strips XSSI prefix, parses form variables, and reads imagine_card", () => {
  const url = new URL("https://www.meta.ai/api/graphql/");
  const body =
    "for (;;);" +
    JSON.stringify({
      data: {
        xab_abra_conversation: {
          id: "meta-1",
          messages: {
            edges: [
              {
                node: {
                  __typename: "AssistantMessage",
                  id: "mn1",
                  branchPath: "0",
                  content: "Here is your image",
                  imagine_card: { uri: "https://scontent.xx.fbcdn.net/img.jpg" },
                },
              },
            ],
          },
        },
      },
    });
  const reqBody = new URLSearchParams({
    variables: JSON.stringify({ conversationId: "meta-1" }),
  }).toString();
  const [payload] = adapters.metaAiAdapter.parseNetwork(url, body, "application/json", reqBody);
  assert.equal(payload.external_id, "meta-1");
  assert.equal(payload.messages[0].assets.length, 1);
  assert.equal(payload.messages[0].assets[0].source_url, "https://scontent.xx.fbcdn.net/img.jpg");
});

test("P2.1 poe traverses chatOfCode and handles WS frames", () => {
  const gqlUrl = new URL("https://poe.com/api/gql_POST");
  const [gql] = adapters.poeAdapter.parseNetwork(
    gqlUrl,
    JSON.stringify({
      data: {
        node: {
          chatOfCode: {
            chatId: "poe-code-1",
            title: "Code chat",
            messagesConnection: {
              edges: [{ node: { messageId: "pm1", author: "human", text: "Ping" } }],
            },
          },
        },
      },
    }),
    "application/json",
  );
  assert.equal(gql.external_id, "poe-code-1");

  const wsUrl = new URL("wss://tch123.tch.poe.com/up/chan/updates");
  assert.equal(adapters.poeAdapter.matchesNetwork(wsUrl, "WS"), true);
  const wsBody = JSON.stringify({
    messages: [
      JSON.stringify({
        payload: {
          data: { messageAdded: { chatId: "poe-ws-1", messageId: "pw1", author: "bot", text: "Pong" } },
        },
      }),
    ],
  });
  const [ws] = adapters.poeAdapter.parseNetwork(wsUrl, wsBody, "application/x-ndjson");
  assert.equal(ws.external_id, "poe-ws-1");
  assert.equal(ws.messages[0].content_markdown, "Pong");
});

test("P2.1 kimi supports GET messages in chronological order and Connect-RPC framing", () => {
  const getUrl = new URL("https://kimi.moonshot.cn/api/chat/kimi-get-1/messages");
  assert.equal(adapters.kimiAdapter.matchesNetwork(getUrl, "GET"), true);
  const [payload] = adapters.kimiAdapter.parseNetwork(
    getUrl,
    JSON.stringify({
      messages: [
        { id: "k1", role: "user", content: "First", create_time: 1000 },
        { id: "k2", role: "assistant", content: "Second", create_time: 2000 },
      ],
    }),
    "application/json",
  );
  assert.equal(payload.messages[0].content_markdown, "First");
  assert.equal(payload.messages[1].content_markdown, "Second");

  const rpcUrl = new URL("https://kimi.moonshot.cn/apiv2/kimi.gateway.chat.v1.ChatService/ListMessages");
  const json = JSON.stringify({
    chat_id: "kimi-rpc-1",
    messages: [{ id: "kr1", role: "user", content: "RPC hello" }],
  });
  const framed = "\x00\x00\x00\x00\x01" + json;
  const [rpc] = adapters.kimiAdapter.parseNetwork(rpcUrl, framed, "application/connect+json");
  assert.equal(rpc.external_id, "kimi-rpc-1");
});

test("P2.1 pi matches /api/chat/history", () => {
  const url = new URL("https://pi.ai/api/chat/history?conversation=pi-hist-1");
  assert.equal(adapters.piAdapter.matchesNetwork(url, "GET"), true);
  const [payload] = adapters.piAdapter.parseNetwork(
    url,
    JSON.stringify({
      messages: [
        { id: "p1", role: "user", text: "Hi Pi" },
        { id: "p2", role: "assistant", text: "Hello!" },
      ],
    }),
    "application/json",
  );
  assert.equal(payload.external_id, "pi-hist-1");
  assert.equal(payload.messages.length, 2);
});

test("P2.1 zai handles delta_content phase thinking and chatglm backend-api", () => {
  const streamUrl = new URL("https://chat.z.ai/api/v2/chat/completions");
  const sse = [
    'data: {"data":{"phase":"thinking","delta_content":"Reasoning..."}}',
    'data: {"data":{"phase":"answer","delta_content":"Final."}}',
  ].join("\n");
  const [streamed] = adapters.zaiAdapter.parseNetwork(
    streamUrl,
    sse,
    "text/event-stream",
    JSON.stringify({ chat_id: "zai-2", prompt: "Q" }),
  );
  assert.equal(streamed.messages[1].thinking_markdown, "Reasoning...");
  assert.equal(streamed.messages[1].content_markdown, "Final.");

  const glmUrl = new URL("https://chatglm.cn/chatglm/backend-api/assistant/conversation/glm-1");
  assert.equal(adapters.zaiAdapter.matchesNetwork(glmUrl, "GET"), true);
});

test("P2.1 you_com reads cid query parameter and qwen handles delta.phase think", () => {
  const youUrl = new URL("https://you.com/api/streamingSearch?q=test&cid=you-cid-9");
  assert.equal(adapters.youComAdapter.matchesNetwork(youUrl, "GET"), true);
  const [you] = adapters.youComAdapter.parseNetwork(
    youUrl,
    'data: {"youChatToken":"Hello You"}',
    "text/event-stream",
  );
  assert.equal(you.external_id, "you-cid-9");
  assert.equal(you.messages[1].content_markdown, "Hello You");

  const qwenUrl = new URL("https://chat.qwen.ai/api/v2/chat/completions");
  const qwenSse = [
    'data: {"chat_id":"qwen-t-1","choices":[{"delta":{"phase":"think","content":"Plan"}}]}',
    'data: {"chat_id":"qwen-t-1","choices":[{"delta":{"phase":"answer","content":"Result"}}]}',
  ].join("\n");
  const [qwen] = adapters.qwenAdapter.parseNetwork(
    qwenUrl,
    qwenSse,
    "text/event-stream",
    JSON.stringify({ messages: [{ role: "user", content: "Do it" }] }),
  );
  assert.equal(qwen.external_id, "qwen-t-1");
  assert.equal(qwen.messages[1].thinking_markdown, "Plan");
  assert.equal(qwen.messages[1].content_markdown, "Result");
});
