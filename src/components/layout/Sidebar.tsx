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
    <aside className="flex w-64 shrink-0 flex-col border-r border-white/8 bg-vault-900/60 px-4 py-6">
      <div className="flex items-center gap-3 px-2">
        <div className="grid size-10 place-items-center rounded-xl bg-accent/15 text-accent ring-1 ring-accent/30">
          <Database className="size-5" aria-hidden />
        </div>
        <div>
          <p className="text-sm font-semibold tracking-wide text-slate-100">Chatistory</p>
          <p className="text-[11px] text-slate-500">Local AI archive</p>
        </div>
      </div>

      <div className="mt-8 px-2">
        <p className="text-[10px] font-semibold uppercase tracking-[0.18em] text-slate-500">
          Vault
        </p>
        {vault ? (
          <div className="mt-3 space-y-3 rounded-xl border border-white/8 bg-black/20 p-3">
            <div className="flex items-center gap-2 text-xs text-emerald-300">
              <span className="size-1.5 rounded-full bg-emerald-400" />
              Unlocked
            </div>
            <p
              className="truncate text-xs text-slate-400"
              title={vault.root}
            >
              {vault.root}
            </p>
            <dl className="grid grid-cols-3 gap-2 text-center">
              <div className="rounded-lg bg-white/[0.03] py-1.5">
                <dt className="text-[9px] uppercase tracking-wider text-slate-500">Chats</dt>
                <dd className="text-xs font-semibold text-slate-200">
                  {formatCount(vault.conversations)}
                </dd>
              </div>
              <div className="rounded-lg bg-white/[0.03] py-1.5">
                <dt className="text-[9px] uppercase tracking-wider text-slate-500">Msgs</dt>
                <dd className="text-xs font-semibold text-slate-200">
                  {formatCount(vault.messages)}
                </dd>
              </div>
              <div className="rounded-lg bg-white/[0.03] py-1.5">
                <dt className="text-[9px] uppercase tracking-wider text-slate-500">Files</dt>
                <dd className="text-xs font-semibold text-slate-200">
                  {formatCount(vault.assets)}
                </dd>
              </div>
            </dl>
          </div>
        ) : (
          <p className="mt-2 px-1 text-xs leading-relaxed text-slate-500">
            No vault open. Create a portable vault or open an existing folder.
          </p>
        )}
      </div>

      {onOpenPanel ? (
        <div className="mt-6 px-2">
          <p className="text-[10px] font-semibold uppercase tracking-[0.18em] text-slate-500">
            Vault tools
          </p>
          <div className="mt-2 space-y-1">
            <button
              type="button"
              onClick={() => onOpenPanel("sources")}
              className="flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs text-slate-400 transition hover:bg-white/[0.05] hover:text-slate-200"
            >
              <FolderInput className="size-3.5" aria-hidden />
              Local sources
            </button>
            <button
              type="button"
              onClick={() => onOpenPanel("archive")}
              className="flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs text-slate-400 transition hover:bg-white/[0.05] hover:text-slate-200"
            >
              <PackageOpen className="size-3.5" aria-hidden />
              Export / Merge
            </button>
            <button
              type="button"
              onClick={() => onOpenPanel("vault")}
              className="flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs text-slate-400 transition hover:bg-white/[0.05] hover:text-slate-200"
            >
              <Settings2 className="size-3.5" aria-hidden />
              Vault &amp; bridge
            </button>
          </div>
        </div>
      ) : null}

      <div className="mt-8 min-h-0 flex-1 overflow-y-auto px-2">
        <p className="text-[10px] font-semibold uppercase tracking-[0.18em] text-slate-500">
          Platforms
        </p>
        <div className="mt-3 space-y-1">
          <button
            type="button"
            onClick={() => onSelectPlatform(null)}
            className={cn(
              "flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs transition",
              selectedPlatform === null
                ? "bg-accent/15 text-accent"
                : "text-slate-400 hover:bg-white/[0.05] hover:text-slate-200",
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
                  ? "bg-accent/15 text-accent"
                  : "text-slate-400 hover:bg-white/[0.05] hover:text-slate-200",
              )}
            >
              <span className="size-1.5 rounded-full bg-current opacity-60" />
              {platformLabel(platform)}
            </button>
          ))}
        </div>
      </div>

      <div className="mt-6 space-y-2 border-t border-white/8 px-2 pt-4 text-[11px] leading-relaxed text-slate-500">
        <p className="flex items-center gap-2 text-slate-400">
          <Lock className="size-3.5 text-emerald-400" aria-hidden />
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
