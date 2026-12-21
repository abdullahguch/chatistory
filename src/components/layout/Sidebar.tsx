import {
  Database,
  FolderInput,
  HardDrive,
  Lock,
  PackageOpen,
  Settings2,
  ShieldCheck,
} from "lucide-react";
import { PLATFORMS } from "@chatistory/shared";
import { type VaultSummary } from "../../lib/tauri";
import { formatCount, platformLabel } from "../../lib/format";
import { cn } from "../../lib/utils";
import { ThemeToggle } from "./ThemeToggle";

export type UtilityPanel = "sources" | "archive" | "vault";

interface SidebarProps {
  vault: VaultSummary | null;
  selectedPlatform: string | null;
  onSelectPlatform: (platform: string | null) => void;
  onOpenPanel?: (panel: UtilityPanel) => void;
}

export function Sidebar({
  vault,
  selectedPlatform,
  onSelectPlatform,
  onOpenPanel,
}: SidebarProps) {
  return (
    <aside className="flex w-64 shrink-0 flex-col border-r border-line bg-sidebar px-4 py-6 backdrop-blur-xl">
      <div className="flex items-center gap-3 px-2">
        <div className="grid size-10 place-items-center rounded-xl bg-accent/15 text-accent ring-1 ring-accent/25">
          <Database className="size-5" aria-hidden />
        </div>
        <div className="min-w-0">
          <p className="truncate text-sm font-semibold tracking-wide text-ink-strong">Chatistory</p>
          <p className="text-[11px] text-ink-faint">Local AI archive</p>
        </div>
        <ThemeToggle className="ml-auto" />
      </div>

      <div className="mt-8 px-2">
        <p className="text-[10px] font-semibold uppercase tracking-[0.18em] text-ink-faint">
          Vault
        </p>
        {vault ? (
          <div className="mt-3 space-y-3 rounded-xl border border-line bg-field p-3">
            <div className="flex items-center gap-2 text-xs text-ok">
              <span className="size-1.5 rounded-full bg-ok" />
              Unlocked
            </div>
            <p
              className="truncate text-xs text-ink-muted"
              title={vault.root}
            >
              {vault.root}
            </p>
            <dl className="grid grid-cols-3 gap-2 text-center">
              <div className="rounded-lg bg-tint py-1.5">
                <dt className="text-[9px] uppercase tracking-wider text-ink-faint">Chats</dt>
                <dd className="text-xs font-semibold text-ink">
                  {formatCount(vault.conversations)}
                </dd>
              </div>
              <div className="rounded-lg bg-tint py-1.5">
                <dt className="text-[9px] uppercase tracking-wider text-ink-faint">Msgs</dt>
                <dd className="text-xs font-semibold text-ink">
                  {formatCount(vault.messages)}
                </dd>
              </div>
              <div className="rounded-lg bg-tint py-1.5">
                <dt className="text-[9px] uppercase tracking-wider text-ink-faint">Files</dt>
                <dd className="text-xs font-semibold text-ink">
                  {formatCount(vault.assets)}
                </dd>
              </div>
            </dl>
          </div>
        ) : (
          <p className="mt-2 px-1 text-xs leading-relaxed text-ink-faint">
            No vault open. Create a portable vault or open an existing folder.
          </p>
        )}
      </div>

      {onOpenPanel ? (
        <div className="mt-6 px-2">
          <p className="text-[10px] font-semibold uppercase tracking-[0.18em] text-ink-faint">
            Vault tools
          </p>
          <div className="mt-2 space-y-1">
            <button
              type="button"
              onClick={() => onOpenPanel("sources")}
              className="flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs text-ink-muted transition hover:bg-tint hover:text-ink-strong"
            >
              <FolderInput className="size-3.5" aria-hidden />
              Local sources
            </button>
            <button
              type="button"
              onClick={() => onOpenPanel("archive")}
              className="flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs text-ink-muted transition hover:bg-tint hover:text-ink-strong"
            >
              <PackageOpen className="size-3.5" aria-hidden />
              Export / Merge
            </button>
            <button
              type="button"
              onClick={() => onOpenPanel("vault")}
              className="flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs text-ink-muted transition hover:bg-tint hover:text-ink-strong"
            >
              <Settings2 className="size-3.5" aria-hidden />
              Vault &amp; bridge
            </button>
          </div>
        </div>
      ) : null}

      <div className="mt-8 min-h-0 flex-1 overflow-y-auto px-2">
        <p className="text-[10px] font-semibold uppercase tracking-[0.18em] text-ink-faint">
          Platforms
        </p>
        <div className="mt-3 space-y-1">
          <button
            type="button"
            onClick={() => onSelectPlatform(null)}
            className={cn(
              "flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs transition",
              selectedPlatform === null
                ? "bg-accent/15 text-accent ring-1 ring-accent/20"
                : "text-ink-muted hover:bg-tint hover:text-ink-strong",
            )}
          >
            <HardDrive className="size-3.5" aria-hidden />
            All platforms
          </button>
          {PLATFORMS.map((platform) => (
            <button
              key={platform}
              type="button"
              onClick={() => onSelectPlatform(platform)}
              className={cn(
                "flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs transition",
                selectedPlatform === platform
                  ? "bg-accent/15 text-accent ring-1 ring-accent/20"
                  : "text-ink-muted hover:bg-tint hover:text-ink-strong",
              )}
            >
              <span className="size-1.5 rounded-full bg-current opacity-60" />
              {platformLabel(platform)}
            </button>
          ))}
        </div>
      </div>

      <div className="mt-6 space-y-2 border-t border-line px-2 pt-4 text-[11px] leading-relaxed text-ink-faint">
        <p className="flex items-center gap-2 text-ink-muted">
          <Lock className="size-3.5 text-ok" aria-hidden />
          100% local. Zero telemetry.
        </p>
        <p className="flex items-center gap-2">
          <ShieldCheck className="size-3.5" aria-hidden />
          Loopback bindings only
        </p>
      </div>
    </aside>
  );
}
