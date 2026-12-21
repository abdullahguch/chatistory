import { useState } from "react";
import {
  AlertTriangle,
  Check,
  Copy,
  Eye,
  EyeOff,
  Loader2,
  RadioTower,
  RefreshCw,
  ShieldCheck,
} from "lucide-react";
import type { IngestServerStatus } from "../../lib/tauri";

interface IngestBridgePanelProps {
  status: IngestServerStatus | null;
  loading?: boolean;
  vaultOpen: boolean;
  onRefresh?: () => void;
}

export function IngestBridgePanel({
  status,
  loading = false,
  vaultOpen,
  onRefresh,
}: IngestBridgePanelProps) {
  const [revealed, setRevealed] = useState(false);
  const [copied, setCopied] = useState<"address" | "token" | null>(null);

  const copy = async (value: string | null, which: "address" | "token") => {
    if (!value) return;
    try {
      await navigator.clipboard.writeText(value);
      setCopied(which);
      window.setTimeout(() => setCopied(null), 1500);
    } catch {
      setCopied(null);
    }
  };

  const token = status?.token ?? "";
  const maskedToken = token.length > 0 ? `${"•".repeat(24)}${token.slice(-6)}` : "—";

  return (
    <section className="vault-card p-6">
      <div className="flex items-start justify-between gap-4">
        <div>
          <h2 className="flex items-center gap-2 text-base font-semibold text-ink-strong">
            <RadioTower className="size-4 text-accent" aria-hidden />
            Local ingest bridge
          </h2>
          <p className="mt-1 max-w-2xl text-xs leading-relaxed text-ink-muted">
            The browser extension and local tools post conversations to a loopback-only
            HTTP endpoint. Every request needs the bearer token below; nothing is sent to
            an external server.
          </p>
        </div>
        <div className="flex items-center gap-2">
          {onRefresh ? (
            <button
              type="button"
              className="vault-button-ghost px-2.5 py-1.5 text-xs"
              onClick={onRefresh}
              disabled={loading}
              title="Re-check the ingest bridge"
            >
              <RefreshCw
                className={`size-3 ${loading ? "animate-spin" : ""}`}
                aria-hidden
              />
              Refresh
            </button>
          ) : null}
          <span className="vault-chip">
            <ShieldCheck className="size-3" aria-hidden />
            127.0.0.1
          </span>
        </div>
      </div>

      {status?.running ? (
        <div className="mt-5 space-y-3">
          <div className="grid gap-2 sm:grid-cols-[1fr_auto]">
            <div className="rounded-xl border border-line bg-field px-3 py-2">
              <p className="text-[10px] uppercase tracking-[0.12em] text-ink-faint">
                Base URL
              </p>
              <p className="mt-1 truncate font-mono text-xs text-ink">
                {status.baseUrl}
              </p>
            </div>
            <button
              type="button"
              className="vault-button-ghost self-end px-3 py-2 text-xs"
              onClick={() => void copy(status.baseUrl, "address")}
            >
              {copied === "address" ? (
                <Check className="size-3.5" aria-hidden />
              ) : (
                <Copy className="size-3.5" aria-hidden />
              )}
              Copy
            </button>
          </div>

          <div className="grid gap-2 sm:grid-cols-[1fr_auto_auto]">
            <div className="rounded-xl border border-line bg-field px-3 py-2">
              <p className="text-[10px] uppercase tracking-[0.12em] text-ink-faint">
                Bearer token
              </p>
              <p className="mt-1 truncate font-mono text-xs text-ink">
                {revealed || token.length === 0 ? token || "—" : maskedToken}
              </p>
            </div>
            <button
              type="button"
              className="vault-button-ghost self-end px-3 py-2 text-xs"
              onClick={() => setRevealed((value) => !value)}
              disabled={token.length === 0}
            >
              {revealed ? (
                <EyeOff className="size-3.5" aria-hidden />
              ) : (
                <Eye className="size-3.5" aria-hidden />
              )}
              {revealed ? "Hide" : "Reveal"}
            </button>
            <button
              type="button"
              className="vault-button-ghost self-end px-3 py-2 text-xs"
              onClick={() => void copy(token, "token")}
              disabled={token.length === 0}
            >
              {copied === "token" ? (
                <Check className="size-3.5" aria-hidden />
              ) : (
                <Copy className="size-3.5" aria-hidden />
              )}
              Copy
            </button>
          </div>

          <p className="text-[11px] leading-relaxed text-ink-faint">
            POST payloads to <code className="rounded bg-tint px-1 py-0.5 font-mono text-[10px] text-ink-soft">/v1/ingest</code>, upload
            raw media to <code className="rounded bg-tint px-1 py-0.5 font-mono text-[10px] text-ink-soft">/v1/ingest/asset</code>, and
            check connectivity at <code className="rounded bg-tint px-1 py-0.5 font-mono text-[10px] text-ink-soft">/v1/health</code>.
            {vaultOpen
              ? " A vault is open, so ingestion is ready."
              : " Open a vault to accept conversation ingestion."}
          </p>
        </div>
      ) : (
        <div className="mt-4 flex items-start gap-2 rounded-xl border border-warn/25 bg-warn/10 px-3 py-2 text-xs text-warn">
          {loading || !status ? (
            <Loader2 className="mt-0.5 size-3.5 shrink-0 animate-spin" aria-hidden />
          ) : (
            <AlertTriangle className="mt-0.5 size-3.5 shrink-0" aria-hidden />
          )}
          <span>
            {loading
              ? "Checking the local ingest bridge…"
              : status?.error
                ? `The ingest bridge is not running: ${status.error}`
                : "The ingest bridge is not running."}
          </span>
        </div>
      )}
    </section>
  );
}
