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
          <h2 className="flex items-center gap-2 text-base font-semibold text-slate-100">
            <FolderInput className="size-4 text-accent" aria-hidden />
            Local sources
          </h2>
          <p className="mt-1 max-w-2xl text-xs leading-relaxed text-slate-400">
            Live file watchers ingest OpenCode, Claude Code, Codex CLI, Continue.dev,
            Cline/Roo/Kilo tasks, LM Studio chats, Jan threads, Open WebUI and
            AnythingLLM conversations as they change. Bulk import ChatGPT, Claude,
            Gemini Takeout, Aider histories, Continue stores, Chatbox and Cursor
            history, local AI app data and generic markdown/JSON logs without
            uploading anything off this machine.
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
          <h3 className="text-[11px] font-medium uppercase tracking-[0.12em] text-slate-500">
            File watchers
          </h3>
          {watchers?.error ? (
            <div className="mt-2 flex items-start gap-2 rounded-xl border border-amber-500/25 bg-amber-500/10 px-3 py-2 text-xs text-amber-100">
              <AlertTriangle className="mt-0.5 size-3.5 shrink-0" aria-hidden />
              <span>{watchers.error}</span>
            </div>
          ) : null}

          {!vaultOpen ? (
            <p className="mt-2 text-xs text-slate-400">
              Open a vault to start watching local sessions.
            </p>
          ) : watchers && watchers.watchers.length > 0 ? (
            <div className="mt-2 grid gap-2 md:grid-cols-2">
              {watchers.watchers.map((watcher) => (
                <div
                  key={watcher.adapter}
                  className="rounded-xl border border-white/8 bg-black/20 px-3 py-2.5"
                >
                  <div className="flex items-center justify-between gap-2">
                    <p className="text-xs font-medium text-slate-200">
                      {ADAPTER_LABELS[watcher.adapter] ?? watcher.adapter}
                    </p>
                    <span
                      className={`inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-medium ${
                        watcher.running
                          ? "bg-emerald-500/15 text-emerald-200"
                          : "bg-amber-500/15 text-amber-100"
                      }`}
                    >
                      <span
                        className={`size-1.5 rounded-full ${
                          watcher.running ? "bg-emerald-400" : "bg-amber-400"
                        }`}
                      />
                      {watcher.running ? "Watching" : "Waiting"}
                    </span>
                  </div>
                  <p
                    className="mt-1 truncate font-mono text-[10px] text-slate-500"
                    title={watcher.root ?? ""}
                  >
                    {watcher.root ?? "No session directory resolved"}
                  </p>
                  <p className="mt-2 text-[11px] text-slate-400">
                    {watcher.conversationsIngested} conversations ·{" "}
                    {watcher.messagesIngested} messages ingested
                  </p>
                  {watcher.lastError ? (
                    <p className="mt-1 line-clamp-2 text-[11px] text-amber-200/90">
                      {watcher.lastError}
                    </p>
                  ) : null}
                </div>
              ))}
            </div>
          ) : (
            <p className="mt-2 flex items-center gap-2 text-xs text-slate-400">
              {watchersLoading ? (
                <Loader2 className="size-3.5 animate-spin" aria-hidden />
              ) : null}
              {watchersLoading ? "Checking watchers…" : "No watcher status available."}
            </p>
          )}
        </div>

        <div className="border-t border-white/8 pt-4">
          <h3 className="text-[11px] font-medium uppercase tracking-[0.12em] text-slate-500">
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
              className="rounded-xl border border-white/10 bg-black/25 px-3 py-2 text-xs text-slate-200 outline-none focus:border-accent/60"
              value={platform}
              onChange={(event) => setPlatform(event.target.value)}
              disabled={importing}
              aria-label="Import platform"
            >
              {PLATFORMS.map((option) => (
                <option key={option.value} value={option.value} className="bg-slate-900">
                  {option.label}
                </option>
              ))}
            </select>
            <input
              className="min-w-0 rounded-xl border border-white/10 bg-black/25 px-3 py-2 font-mono text-xs text-slate-200 outline-none placeholder:text-slate-600 focus:border-accent/60"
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
          <p className="mt-2 text-[11px] leading-relaxed text-slate-500">
            {vaultOpen
              ? "Point at the extracted export folder (or its main JSON file). Re-importing the same archive is safe and idempotent."
              : "Open a vault before importing an archive."}
          </p>

          {importError ? (
            <div className="mt-3 flex items-start gap-2 rounded-xl border border-rose-500/25 bg-rose-500/10 px-3 py-2 text-xs text-rose-100">
              <AlertTriangle className="mt-0.5 size-3.5 shrink-0" aria-hidden />
              <span>{importError}</span>
            </div>
          ) : null}

          {report ? (
            <div className="mt-3 rounded-xl border border-emerald-500/20 bg-emerald-500/5 px-3 py-3">
              <p className="flex items-center gap-2 text-xs font-medium text-emerald-100">
                <CheckCircle2 className="size-3.5" aria-hidden />
                {report.platform} import finished
              </p>
              <p className="mt-1 truncate font-mono text-[10px] text-slate-500" title={report.sourcePath}>
                {report.sourcePath}
              </p>
              <div className="mt-2 grid grid-cols-2 gap-x-4 gap-y-1 text-[11px] text-slate-300 sm:grid-cols-4">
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
                <details className="mt-2 text-[11px] text-amber-100">
                  <summary className="cursor-pointer select-none">
                    {report.errors.length} warning{report.errors.length === 1 ? "" : "s"}
                  </summary>
                  <ul className="mt-1 max-h-32 space-y-1 overflow-y-auto font-mono text-[10px] text-amber-200/80">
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
