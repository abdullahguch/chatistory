const PLATFORM_LABELS: Record<string, string> = {
  chatgpt: "ChatGPT",
  claude: "Claude",
  gemini: "Gemini",
  grok: "Grok",
  deepseek: "DeepSeek",
  mistral: "Mistral Le Chat",
  qwen: "Qwen Chat",
  kimi: "Kimi",
  zai: "Z.ai",
  poe: "Poe",
  meta_ai: "Meta AI",
  copilot: "Microsoft Copilot",
  perplexity: "Perplexity",
  pi: "Pi",
  character_ai: "Character.AI",
  you_com: "You.com",
  codex: "Codex",
  opencode: "OpenCode",
  claude_code: "Claude Code",
  aider: "Aider",
  continue_dev: "Continue",
  cline: "Cline",
  roo_code: "Roo Code",
  kilo_code: "Kilo Code",
  lm_studio: "LM Studio",
  open_webui: "Open WebUI",
  anythingllm: "AnythingLLM",
  cherry_studio: "Cherry Studio",
  jan: "Jan",
  chatbox: "Chatbox",
  cursor: "Cursor",
  local_llm: "Local LLM",
};

export function platformLabel(platform: string): string {
  return PLATFORM_LABELS[platform] ?? platform;
}

export function formatDate(epochMs: number): string {
  if (!Number.isFinite(epochMs) || epochMs <= 0) return "—";
  return new Intl.DateTimeFormat(undefined, {
    dateStyle: "medium",
    timeStyle: "short",
  }).format(new Date(epochMs));
}

export function formatCount(value: number): string {
  return new Intl.NumberFormat().format(value);
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "—";
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value >= 10 ? value.toFixed(0) : value.toFixed(1)} ${units[unit]}`;
}

export function roleLabel(role: string): string {
  switch (role) {
    case "user":
      return "You";
    case "assistant":
      return "Assistant";
    case "system":
      return "System";
    case "tool":
      return "Tool";
    default:
      return role;
  }
}
