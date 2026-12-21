import { useState } from "react";
import {
  AlertTriangle,
  CheckCircle2,
  FolderInput,
  Loader2,
  RefreshCw,
  Upload,
  Watch,
} from "lucide-react";
import {
  api,
  type ImportReport,
  type WatcherStatusReport,
} from "../../lib/tauri";

interface LocalSourcesPanelProps {
  vaultOpen: boolean;
  watchers: WatcherStatusReport | null;
  watchersLoading?: boolean;
  onRefreshWatchers?: () => void;
  onImported?: (report: ImportReport) => void;
}

const ADAPTER_LABELS: Record<string, string> = {
  opencode: "OpenCode",
  claude_code: "Claude Code",
  codex: "Codex CLI",
  continue_dev: "Continue.dev",
  vscode_agents: "Cline · Roo · Kilo",
  lm_studio: "LM Studio",
  jan: "Jan",
  open_webui: "Open WebUI",
  anythingllm: "AnythingLLM",
  cursor: "Cursor",
  claude_desktop: "Claude Desktop",
  chatgpt_desktop: "ChatGPT Desktop",
  gemini_desktop: "Gemini Desktop",
  antigravity: "Antigravity",
};

const PLATFORMS = [
  { value: "chatgpt", label: "ChatGPT export (conversations.json)" },
  { value: "claude", label: "Claude export (conversations.json)" },
  { value: "gemini", label: "Google Takeout (MyActivity.json)" },
  { value: "aider", label: "Aider history (.aider.chat.history.md)" },
  { value: "continue", label: "Continue.dev sessions folder" },
  { value: "cline", label: "Cline tasks (globalStorage)" },
  { value: "roo_code", label: "Roo Code tasks (globalStorage)" },
  { value: "kilo_code", label: "Kilo Code tasks (globalStorage)" },
  { value: "lm_studio", label: "LM Studio home (conversations folder)" },
  { value: "jan", label: "Jan data folder (threads)" },
  { value: "open_webui", label: "Open WebUI data folder (webui.db)" },
  { value: "anythingllm", label: "AnythingLLM storage folder (anythingllm.db)" },
  { value: "cherry_studio", label: "Cherry Studio backup (.zip / .json / data folder)" },
  { value: "chatbox", label: "Chatbox session export (.json / sessions folder)" },
  { value: "cursor", label: "Cursor chat history (state.vscdb)" },
  { value: "local_llm", label: "Generic markdown/JSON/JSONL/HTML logs" },
];

export function LocalSourcesPanel({
  vaultOpen,
  watchers,
  watchersLoading = false,
  onRefreshWatchers,
  onImported,
}: LocalSourcesPanelProps) {
  const [platform, setPlatform] = useState("chatgpt");
  const [path, setPath] = useState("");
  const [importing, setImporting] = useState(false);
  const [importError, setImportError] = useState<string | null>(null);
  const [report, setReport] = useState<ImportReport | null>(null);

  const runImport = async () => {
    const trimmed = path.trim();
    if (!trimmed || !vaultOpen || importing) return;
    setImporting(true);
    setImportError(null);
    try {
      const result = await api.bulkImport(platform, trimmed);
      setReport(result);
      onImported?.(result);
    } catch (cause: unknown) {
      setReport(null);
      setImportError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setImporting(false);
    }
  };

  return (
    <section className="vault-card p-6">
      <div className="flex items-start justify-between gap-4">
        <div>
          <h2 className="flex items-center gap-2 text-base font-semibold text-ink-strong">
            <FolderInput className="size-4 text-accent" aria-hidden />
            Local sources
          </h2>
          <p className="mt-1 max-w-2xl text-xs leading-relaxed text-ink-muted">
            Live file watchers ingest OpenCode, Claude Code, Codex CLI, Continue.dev,
            Cline/Roo/Kilo tasks, LM Studio chats, Jan threads, Open WebUI, AnythingLLM,
            Cursor, Claude Desktop, ChatGPT Desktop (encrypted profiles need a local
            key), Antigravity and plaintext Gemini-family sessions as they change.
            Gemini Desktop's encrypted cache is detected and reported with guidance.
            Bulk import ChatGPT, Claude, Gemini Takeout, Aider histories, Continue
            stores, Chatbox and Cursor history, local AI app data and generic
            markdown/JSON logs without uploading anything off this machine.
          </p>
        </div>
        <div className="flex items-center gap-2">
          {onRefreshWatchers ? (
            <button
              type="button"
              className="vault-button-ghost px-2.5 py-1.5 text-xs"
              onClick={onRefreshWatchers}
              disabled={watchersLoading}
              title="Re-check local watchers"
            >
              <RefreshCw
                className={`size-3 ${watchersLoading ? "animate-spin" : ""}`}
                aria-hidden
              />
              Refresh
            </button>
          ) : null}
          <span className="vault-chip">
            <Watch className="size-3" aria-hidden />
            Local
          </span>
        </div>
      </div>

      <div className="mt-5 space-y-4">
        <div>
          <h3 className="text-[11px] font-medium uppercase tracking-[0.12em] text-ink-faint">
            File watchers
          </h3>
          {watchers?.error ? (
            <div className="mt-2 flex items-start gap-2 rounded-xl border border-warn/25 bg-warn/10 px-3 py-2 text-xs text-warn">
              <AlertTriangle className="mt-0.5 size-3.5 shrink-0" aria-hidden />
              <span>{watchers.error}</span>
            </div>
          ) : null}

          {!vaultOpen ? (
            <p className="mt-2 text-xs text-ink-muted">
              Open a vault to start watching local sessions.
            </p>
          ) : watchers && watchers.watchers.length > 0 ? (
            <div className="mt-2 grid gap-2 md:grid-cols-2">
              {watchers.watchers.map((watcher) => (
                <div
                  key={watcher.adapter}
                  className="rounded-xl border border-line bg-field px-3 py-2.5"
                >
                  <div className="flex items-center justify-between gap-2">
                    <p className="text-xs font-medium text-ink">
                      {ADAPTER_LABELS[watcher.adapter] ?? watcher.adapter}
                    </p>
                    <span
                      className={`inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-medium ${
                        watcher.running
                          ? "bg-ok/15 text-ok"
                          : "bg-warn/15 text-warn"
                      }`}
                    >
                      <span
                        className={`size-1.5 rounded-full ${
                          watcher.running ? "bg-ok" : "bg-warn"
                        }`}
                      />
                      {watcher.running ? "Watching" : "Waiting"}
                    </span>
                  </div>
                  <p
                    className="mt-1 truncate font-mono text-[10px] text-ink-faint"
                    title={watcher.root ?? ""}
                  >
                    {watcher.root ?? "No session directory resolved"}
                  </p>
                  <p className="mt-2 text-[11px] text-ink-muted">
                    {watcher.conversationsIngested} conversations ·{" "}
                    {watcher.messagesIngested} messages ingested
                  </p>
                  {watcher.lastError ? (
                    <p
                      className="mt-1 line-clamp-2 text-[11px] text-warn/90"
                      title={watcher.lastError}
                    >
                      {watcher.lastError}
                    </p>
                  ) : null}
                </div>
              ))}
            </div>
          ) : (
            <p className="mt-2 flex items-center gap-2 text-xs text-ink-muted">
              {watchersLoading ? (
                <Loader2 className="size-3.5 animate-spin" aria-hidden />
              ) : null}
              {watchersLoading ? "Checking watchers…" : "No watcher status available."}
            </p>
          )}
        </div>

        <div className="border-t border-line pt-4">
          <h3 className="text-[11px] font-medium uppercase tracking-[0.12em] text-ink-faint">
            Bulk import archive
          </h3>
          <form
            className="mt-2 grid gap-2 md:grid-cols-[minmax(0,200px)_1fr_auto]"
            onSubmit={(event) => {
              event.preventDefault();
              void runImport();
            }}
          >
            <select
              className="vault-input min-w-0 px-3 py-2 text-xs"
              value={platform}
              onChange={(event) => setPlatform(event.target.value)}
              disabled={importing}
              aria-label="Import platform"
            >
              {PLATFORMS.map((option) => (
                <option key={option.value} value={option.value}>
                  {option.label}
                </option>
              ))}
            </select>
            <input
              className="vault-input min-w-0 font-mono text-xs"
              value={path}
              onChange={(event) => setPath(event.target.value)}
              placeholder="/path/to/export-folder or conversations.json"
              disabled={importing}
              aria-label="Export file or folder path"
            />
            <button
              type="submit"
              className="vault-button-ghost justify-center px-3 py-2 text-xs"
              disabled={!vaultOpen || importing || path.trim().length === 0}
            >
              {importing ? (
                <Loader2 className="size-3.5 animate-spin" aria-hidden />
              ) : (
                <Upload className="size-3.5" aria-hidden />
              )}
              {importing ? "Importing…" : "Import"}
            </button>
          </form>
          <p className="mt-2 text-[11px] leading-relaxed text-ink-faint">
            {vaultOpen
              ? "Point at the extracted export folder (or its main JSON file). Re-importing the same archive is safe and idempotent."
              : "Open a vault before importing an archive."}
          </p>

          {importError ? (
            <div className="mt-3 flex items-start gap-2 rounded-xl border border-danger/25 bg-danger/10 px-3 py-2 text-xs text-danger">
              <AlertTriangle className="mt-0.5 size-3.5 shrink-0" aria-hidden />
              <span>{importError}</span>
            </div>
          ) : null}

          {report ? (
            <div className="mt-3 rounded-xl border border-ok/25 bg-ok/[0.07] px-3 py-3">
              <p className="flex items-center gap-2 text-xs font-medium text-ok">
                <CheckCircle2 className="size-3.5" aria-hidden />
                {report.platform} import finished
              </p>
              <p className="mt-1 truncate font-mono text-[10px] text-ink-faint" title={report.sourcePath}>
                {report.sourcePath}
              </p>
              <div className="mt-2 grid grid-cols-2 gap-x-4 gap-y-1 text-[11px] text-ink-soft sm:grid-cols-4">
                <span>Seen: {report.conversationsSeen}</span>
                <span>Imported: {report.conversationsImported}</span>
                <span>New conversations: {report.createdConversations}</span>
                <span>Skipped: {report.skipped}</span>
                <span>Messages inserted: {report.messagesInserted}</span>
                <span>Updated: {report.messagesUpdated}</span>
                <span>Unchanged: {report.messagesUnchanged}</span>
                <span>
                  Assets: {report.assetsStored} stored / {report.assetsDeduplicated} deduped
                  {report.pendingAssets > 0 ? ` / ${report.pendingAssets} pending` : ""}
                </span>
              </div>
              {report.errors.length > 0 ? (
                <details className="mt-2 text-[11px] text-warn">
                  <summary className="cursor-pointer select-none">
                    {report.errors.length} warning{report.errors.length === 1 ? "" : "s"}
                  </summary>
                  <ul className="mt-1 max-h-32 space-y-1 overflow-y-auto font-mono text-[10px] text-warn/80">
                    {report.errors.map((message, index) => (
                      <li key={index}>{message}</li>
                    ))}
                  </ul>
                </details>
              ) : null}
            </div>
          ) : null}
        </div>
      </div>
    </section>
  );
}
