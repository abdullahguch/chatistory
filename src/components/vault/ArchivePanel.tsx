import { useState } from "react";
import {
  AlertTriangle,
  Archive,
  CheckCircle2,
  GitMerge,
  Loader2,
  PackageOpen,
} from "lucide-react";
import {
  api,
  type ArchiveReport,
  type MergeReport,
} from "../../lib/tauri";
import { formatBytes, formatCount } from "../../lib/format";

interface ArchivePanelProps {
  vaultOpen: boolean;
  onMerged?: (report: MergeReport) => void;
}

export function ArchivePanel({ vaultOpen, onMerged }: ArchivePanelProps) {
  const [exportPath, setExportPath] = useState("");
  const [exporting, setExporting] = useState(false);
  const [exportError, setExportError] = useState<string | null>(null);
  const [exportReport, setExportReport] = useState<ArchiveReport | null>(null);

  const [mergePath, setMergePath] = useState("");
  const [merging, setMerging] = useState(false);
  const [mergeError, setMergeError] = useState<string | null>(null);
  const [mergeReport, setMergeReport] = useState<MergeReport | null>(null);

  const runExport = async () => {
    const trimmed = exportPath.trim();
    if (!vaultOpen || !trimmed || exporting) return;
    setExporting(true);
    setExportError(null);
    setExportReport(null);
    try {
      setExportReport(await api.exportAivault(trimmed));
    } catch (cause: unknown) {
      setExportError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setExporting(false);
    }
  };

  const runMerge = async () => {
    const trimmed = mergePath.trim();
    if (!vaultOpen || !trimmed || merging) return;
    setMerging(true);
    setMergeError(null);
    setMergeReport(null);
    try {
      const report = await api.mergeAivault(trimmed);
      setMergeReport(report);
      onMerged?.(report);
    } catch (cause: unknown) {
      setMergeError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setMerging(false);
    }
  };

  return (
    <section className="vault-card p-6">
      <div className="flex items-start justify-between gap-4">
        <div>
          <h2 className="flex items-center gap-2 text-base font-semibold text-ink-strong">
            <Archive className="size-4 text-accent" aria-hidden />
            Portable vault archive
          </h2>
          <p className="mt-1 max-w-2xl text-xs leading-relaxed text-ink-muted">
            Export a self-contained <code className="rounded bg-tint px-1 py-0.5 font-mono text-[11px] text-ink-soft">.aivault</code>{" "}
            ZIP (database + metadata + media) or merge another archive or vault folder
            into the open vault. Merging is deterministic and safe to repeat.
          </p>
        </div>
        <span className="vault-chip">
          <PackageOpen className="size-3" aria-hidden />
          .aivault
        </span>
      </div>

      <div className="mt-5 grid gap-5 lg:grid-cols-2">
        <div className="rounded-xl border border-line bg-field p-4">
          <h3 className="text-[11px] font-medium uppercase tracking-[0.12em] text-ink-faint">
            Export current vault
          </h3>
          <form
            className="mt-2 flex gap-2"
            onSubmit={(event) => {
              event.preventDefault();
              void runExport();
            }}
          >
            <input
              className="vault-input min-w-0 flex-1 font-mono text-xs"
              value={exportPath}
              onChange={(event) => setExportPath(event.target.value)}
              placeholder="~/Documents/chatistory-backup.aivault"
              disabled={exporting}
              aria-label="Export destination path"
            />
            <button
              type="submit"
              className="vault-button-primary shrink-0 px-3 py-2 text-xs"
              disabled={!vaultOpen || exporting || exportPath.trim().length === 0}
            >
              {exporting ? (
                <Loader2 className="size-3.5 animate-spin" aria-hidden />
              ) : (
                <Archive className="size-3.5" aria-hidden />
              )}
              {exporting ? "Exporting…" : "Export"}
            </button>
          </form>
          <p className="mt-2 text-[11px] leading-relaxed text-ink-faint">
            The destination gets a <code className="rounded bg-tint px-1 py-0.5 font-mono text-[11px] text-ink-soft">.aivault</code>{" "}
            suffix automatically when no extension is given.
          </p>

          {exportError ? (
            <div className="mt-3 flex items-start gap-2 rounded-xl border border-danger/25 bg-danger/10 px-3 py-2 text-xs text-danger">
              <AlertTriangle className="mt-0.5 size-3.5 shrink-0" aria-hidden />
              <span>{exportError}</span>
            </div>
          ) : null}

          {exportReport ? (
            <div className="mt-3 rounded-xl border border-ok/25 bg-ok/[0.07] px-3 py-2.5 text-[11px] text-ink-soft">
              <p className="flex items-center gap-2 font-medium text-ok">
                <CheckCircle2 className="size-3.5" aria-hidden />
                Archive written ({formatBytes(exportReport.bytes)})
              </p>
              <p
                className="mt-1 truncate font-mono text-[10px] text-ink-faint"
                title={exportReport.path}
              >
                {exportReport.path}
              </p>
              <p className="mt-1.5">
                {formatCount(exportReport.conversations)} conversations ·{" "}
                {formatCount(exportReport.messages)} messages ·{" "}
                {formatCount(exportReport.assets)} assets
              </p>
            </div>
          ) : null}
        </div>

        <div className="rounded-xl border border-line bg-field p-4">
          <h3 className="text-[11px] font-medium uppercase tracking-[0.12em] text-ink-faint">
            Merge archive or vault folder
          </h3>
          <form
            className="mt-2 flex gap-2"
            onSubmit={(event) => {
              event.preventDefault();
              void runMerge();
            }}
          >
            <input
              className="vault-input min-w-0 flex-1 font-mono text-xs"
              value={mergePath}
              onChange={(event) => setMergePath(event.target.value)}
              placeholder="/path/to/backup.aivault or vault folder"
              disabled={merging}
              aria-label="Merge source path"
            />
            <button
              type="submit"
              className="vault-button-ghost shrink-0 px-3 py-2 text-xs"
              disabled={!vaultOpen || merging || mergePath.trim().length === 0}
            >
              {merging ? (
                <Loader2 className="size-3.5 animate-spin" aria-hidden />
              ) : (
                <GitMerge className="size-3.5" aria-hidden />
              )}
              {merging ? "Merging…" : "Merge"}
            </button>
          </form>
          <p className="mt-2 text-[11px] leading-relaxed text-ink-faint">
            Conversations match by platform and external ID; messages keep their
            parent branches, and assets are verified by SHA-256 before copying.
          </p>

          {mergeError ? (
            <div className="mt-3 flex items-start gap-2 rounded-xl border border-danger/25 bg-danger/10 px-3 py-2 text-xs text-danger">
              <AlertTriangle className="mt-0.5 size-3.5 shrink-0" aria-hidden />
              <span>{mergeError}</span>
            </div>
          ) : null}

          {mergeReport ? (
            <div className="mt-3 rounded-xl border border-ok/25 bg-ok/[0.07] px-3 py-2.5 text-[11px] text-ink-soft">
              <p className="flex items-center gap-2 font-medium text-ok">
                <CheckCircle2 className="size-3.5" aria-hidden />
                Merge finished
              </p>
              <div className="mt-1.5 grid grid-cols-2 gap-x-4 gap-y-1">
                <span>Seen: {mergeReport.conversationsSeen}</span>
                <span>Added: {mergeReport.conversationsAdded}</span>
                <span>Updated: {mergeReport.conversationsUpdated}</span>
                <span>Messages added: {mergeReport.messagesAdded}</span>
                <span>Messages updated: {mergeReport.messagesUpdated}</span>
                <span>Assets added: {mergeReport.assetsAdded}</span>
                <span>Assets deduped: {mergeReport.assetsDeduplicated}</span>
                <span>Skipped: {mergeReport.skipped}</span>
              </div>
              {mergeReport.warnings.length > 0 ? (
                <details className="mt-2 text-[11px] text-warn">
                  <summary className="cursor-pointer select-none">
                    {mergeReport.warnings.length} warning
                    {mergeReport.warnings.length === 1 ? "" : "s"}
                  </summary>
                  <ul className="mt-1 max-h-32 space-y-1 overflow-y-auto font-mono text-[10px] text-warn/80">
                    {mergeReport.warnings.map((warning, index) => (
                      <li key={index}>{warning}</li>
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
