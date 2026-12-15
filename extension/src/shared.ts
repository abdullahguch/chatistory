import type { Platform } from "@chatistory/shared";

export const DEFAULT_PORT = 47821;
export const EXTENSION_VERSION = "0.2.0";

export const SUPPORTED_PLATFORMS = [
  "chatgpt",
  "claude",
  "gemini",
  "grok",
  "deepseek",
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
] as const;
export type ExtensionPlatform = (typeof SUPPORTED_PLATFORMS)[number];

export interface BridgeSettings {
  port: number;
  token: string;
  enabled: boolean;
}

export interface IngestDetails {
  conversationId?: string;
  createdConversation?: boolean;
  insertedMessages?: number;
  updatedMessages?: number;
  unchangedMessages?: number;
  pendingAssets?: number;
  unresolvedParents?: number;
  assetsStored?: number;
  assetsDeduplicated?: number;
  assetsFailed?: number;
  assetsErrors?: string[];
}

export interface IngestResult {
  ok: boolean;
  duplicate?: boolean;
  status?: number;
  error?: string;
  details?: IngestDetails;
  conversationTitle?: string;
  platform?: string;
  messages?: number;
}

export interface LastStatus {
  at: number;
  ok: boolean;
  duplicate?: boolean;
  platform?: string;
  title?: string;
  message: string;
}

export interface HealthResult {
  ok: boolean;
  status?: number;
  error?: string;
  vaultOpen?: boolean;
  vaultId?: string | null;
  conversations?: number;
  messages?: number;
  assets?: number;
  version?: string;
}

export async function loadSettings(): Promise<BridgeSettings> {
  const stored = await chrome.storage.local.get(["port", "token", "enabled"]);
  const port =
    typeof stored.port === "number" && Number.isInteger(stored.port)
      ? stored.port
      : DEFAULT_PORT;
  const token = typeof stored.token === "string" ? stored.token : "";
  const enabled = stored.enabled !== false;
  return { port, token, enabled };
}

export async function saveSettings(settings: BridgeSettings): Promise<void> {
  await chrome.storage.local.set({
    port: settings.port,
    token: settings.token,
    enabled: settings.enabled,
  });
}

export function platformFromUrl(rawUrl: string | undefined | null): ExtensionPlatform | null {
  if (!rawUrl) return null;
  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return null;
  }
  if (parsed.protocol !== "https:" && parsed.protocol !== "http:") return null;
  const host = parsed.hostname.toLowerCase();
  if (host === "chatgpt.com" || host === "chat.openai.com") return "chatgpt";
  if (host === "claude.ai") return "claude";
  if (host === "gemini.google.com") return "gemini";
  if (host === "grok.com" || host === "www.grok.com") return "grok";
  if (host === "chat.deepseek.com" || host === "deepseek.com") return "deepseek";
  if (host === "chat.mistral.ai" || host === "mistral.ai") return "mistral";
  if (
    host === "chat.qwen.ai" ||
    host === "chat.qwenlm.ai" ||
    host === "qwen.ai" ||
    host === "tongyi.aliyun.com"
  ) {
    return "qwen";
  }
  if (host === "kimi.com" || host === "kimi.moonshot.cn" || host === "www.kimi.com") {
    return "kimi";
  }
  if (host === "chat.z.ai" || host === "z.ai" || host === "chat.zhipuai.cn") return "zai";
  if (host === "poe.com" || host === "www.poe.com") return "poe";
  if (host === "meta.ai" || host === "www.meta.ai") return "meta_ai";
  if (host === "copilot.microsoft.com") return "copilot";
  if (host === "perplexity.ai" || host === "www.perplexity.ai") return "perplexity";
  if (host === "pi.ai" || host === "www.pi.ai") return "pi";
  if (host === "character.ai" || host === "www.character.ai" || host === "beta.character.ai") {
    return "character_ai";
  }
  if (host === "you.com" || host === "www.you.com") return "you_com";
  if ((host === "x.com" || host === "twitter.com") && parsed.pathname.startsWith("/i/grok")) {
    return "grok";
  }
  return null;
}

export function isSupportedPlatform(value: unknown): value is Platform {
  return (
    typeof value === "string" &&
    (SUPPORTED_PLATFORMS as readonly string[]).includes(value)
  );
}

export function platformDisplayName(platform: string | null | undefined): string {
  switch (platform) {
    case "chatgpt":
      return "ChatGPT";
    case "claude":
      return "Claude";
    case "gemini":
      return "Gemini";
    case "grok":
      return "Grok";
    case "deepseek":
      return "DeepSeek";
    case "mistral":
      return "Mistral Le Chat";
    case "qwen":
      return "Qwen Chat";
    case "kimi":
      return "Kimi";
    case "zai":
      return "Z.ai";
    case "poe":
      return "Poe";
    case "meta_ai":
      return "Meta AI";
    case "copilot":
      return "Microsoft Copilot";
    case "perplexity":
      return "Perplexity";
    case "pi":
      return "Pi";
    case "character_ai":
      return "Character.AI";
    case "you_com":
      return "You.com";
    case "opencode":
      return "OpenCode";
    case "codex":
      return "Codex CLI";
    case "claude_code":
      return "Claude Code";
    case "aider":
      return "Aider";
    case "continue_dev":
      return "Continue.dev";
    case "cline":
      return "Cline";
    case "roo_code":
      return "Roo Code";
    case "kilo_code":
      return "Kilo Code";
    case "lm_studio":
      return "LM Studio";
    case "open_webui":
      return "Open WebUI";
    case "anythingllm":
      return "AnythingLLM";
    case "cherry_studio":
      return "Cherry Studio";
    case "jan":
      return "Jan";
    case "chatbox":
      return "Chatbox";
    case "cursor":
      return "Cursor";
    case "local_llm":
      return "Local LLM";
    default:
      return platform ? platform : "Unknown";
  }
}
