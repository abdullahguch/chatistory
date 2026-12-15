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

test("all adapters ignore unrelated URLs", () => {
  const url = new URL("https://example.com/api/whatever");
  assert.equal(adapters.chatgptAdapter.matchesNetwork(url, "GET"), false);
  assert.equal(adapters.claudeAdapter.matchesNetwork(url, "GET"), false);
  assert.equal(adapters.geminiAdapter.matchesNetwork(url, "POST"), false);
  assert.equal(adapters.grokAdapter.matchesNetwork(url, "POST"), false);
  assert.equal(adapters.deepseekAdapter.matchesNetwork(url, "GET"), false);
});
