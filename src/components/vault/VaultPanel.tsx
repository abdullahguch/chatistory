import { useEffect, useState } from "react";
import {
  FolderOpen,
  FolderPlus,
  LogOut,
  ShieldCheck,
  Sparkles,
  XCircle,
  CheckCircle2,
} from "lucide-react";
import type { VaultSummary, VaultValidation } from "../../lib/tauri";
import { formatCount, formatDate } from "../../lib/format";
import { cn } from "../../lib/utils";

interface VaultPanelProps {
  vault: VaultSummary | null;
  busy: boolean;
  error: string | null;
  initialPath: string;
  onPathChange: (path: string) => void;
  onCreate: (path: string) => Promise<VaultSummary | null>;
  onOpen: (path: string) => Promise<VaultSummary | null>;
  onValidate: (path: string) => Promise<VaultValidation | null>;
  onClose: () => Promise<void>;
}

export function VaultPanel({
  vault,
  busy,
  error,
  initialPath,
  onPathChange,
  onCreate,
  onOpen,
  onValidate,
  onClose,
}: VaultPanelProps) {
  const [path, setPath] = useState(initialPath);
  const [validation, setValidation] = useState<VaultValidation | null>(null);

  useEffect(() => {
    setPath(initialPath);
  }, [initialPath]);

  const updatePath = (value: string) => {
    setPath(value);
    onPathChange(value);
  };

  const handleValidate = async () => {
    setValidation(await onValidate(path.trim()));
  };

  return (
    <section className="vault-card p-6">
      <div className="flex items-start justify-between gap-4">
        <div>
          <h2 className="text-base font-semibold text-ink-strong">
            {vault ? "Vault connected" : "Open or create a vault"}
          </h2>
          <p className="mt-1 max-w-xl text-xs leading-relaxed text-ink-muted">
            A vault is a single portable folder containing{" "}
            <code className="rounded bg-tint px-1 py-0.5 font-mono text-[11px] text-ink-soft">vault.db</code>,{" "}
            <code className="rounded bg-tint px-1 py-0.5 font-mono text-[11px] text-ink-soft">vault.meta.json</code> and an{" "}
            <code className="rounded bg-tint px-1 py-0.5 font-mono text-[11px] text-ink-soft">assets/</code> directory. Nothing leaves this
            machine.
          </p>
        </div>
        <span className="vault-chip">
          <ShieldCheck className="size-3" aria-hidden />
          Local only
        </span>
      </div>

      {vault ? (
        <div className="mt-5 grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
          <Metric label="Conversations" value={formatCount(vault.conversations)} />
          <Metric label="Messages" value={formatCount(vault.messages)} />
          <Metric label="Assets" value={formatCount(vault.assets)} />
          <Metric label="Last opened" value={formatDate(vault.updatedAt)} />
          <div className="sm:col-span-2 lg:col-span-4">
            <p className="truncate rounded-lg border border-line bg-field px-3 py-2 font-mono text-[11px] text-ink-muted">
              {vault.root}
            </p>
          </div>
        </div>
      ) : null}

      <form
        className="mt-5 flex flex-col gap-2 sm:flex-row"
        onSubmit={(event) => {
          event.preventDefault();
          if (!busy && path.trim().length > 0) {
            void onOpen(path.trim());
          }
        }}
      >
        <input
          className="vault-input font-mono text-xs sm:flex-1"
          value={path}
          onChange={(event) => updatePath(event.target.value)}
          placeholder="/Users/you/Documents/Chatistory"
          spellCheck={false}
          aria-label="Vault directory path"
        />
        <div className="flex gap-2">
          <button
            type="submit"
            className="vault-button-ghost text-xs"
            disabled={busy || path.trim().length === 0}
          >
            <FolderOpen className="size-4" aria-hidden />
            Open
          </button>
          <button
            type="button"
            className="vault-button-primary text-xs"
            disabled={busy || path.trim().length === 0}
            onClick={() => void onCreate(path.trim())}
          >
            <FolderPlus className="size-4" aria-hidden />
            Create
          </button>
        </div>
      </form>

      <div className="mt-3 flex flex-wrap items-center gap-2">
        <button
          type="button"
          className="vault-button-ghost px-3 py-1.5 text-xs"
          disabled={busy || path.trim().length === 0}
          onClick={() => void handleValidate()}
        >
          Validate folder
        </button>
        {vault ? (
          <button
            type="button"
            className="vault-button-ghost px-3 py-1.5 text-xs"
            disabled={busy}
            onClick={() => void onClose()}
          >
            <LogOut className="size-3.5" aria-hidden />
            Close vault
          </button>
        ) : null}
        {busy ? (
          <span className="flex items-center gap-1.5 text-xs text-ink-muted">
            <Sparkles className="size-3.5 animate-pulse" aria-hidden />
            Working…
          </span>
        ) : null}
      </div>

      {error ? (
        <p className="mt-4 flex items-start gap-2 rounded-xl border border-danger/25 bg-danger/10 px-3 py-2 text-xs text-danger">
          <XCircle className="mt-0.5 size-3.5 shrink-0" aria-hidden />
          {error}
        </p>
      ) : null}

      {validation ? (
        <div
          className={cn(
            "mt-4 rounded-xl border px-3 py-2.5 text-xs",
            validation.valid
              ? "border-ok/25 bg-ok/10 text-ok"
              : "border-warn/25 bg-warn/10 text-warn",
          )}
        >
          <p className="flex items-center gap-2 font-medium">
            {validation.valid ? (
              <CheckCircle2 className="size-3.5" aria-hidden />
            ) : (
              <XCircle className="size-3.5" aria-hidden />
            )}
            {validation.valid ? "Valid Chatistory vault" : "Not a valid vault"}
          </p>
          {validation.errors.length > 0 ? (
            <ul className="mt-1.5 list-disc space-y-0.5 pl-5">
              {validation.errors.map((message) => (
                <li key={message}>{message}</li>
              ))}
            </ul>
          ) : null}
          {validation.warnings.length > 0 ? (
            <ul className="mt-1.5 list-disc space-y-0.5 pl-5">
              {validation.warnings.map((message) => (
                <li key={message}>{message}</li>
              ))}
            </ul>
          ) : null}
        </div>
      ) : null}
    </section>
  );
}

function Metric({ label, value }: { label: string; value: string }) {
  return (
    <div className="rounded-xl border border-line bg-tint px-3 py-2.5">
      <p className="text-[10px] uppercase tracking-[0.12em] text-ink-faint">{label}</p>
      <p className="mt-1 truncate text-sm font-semibold text-ink-strong">{value}</p>
    </div>
  );
}
