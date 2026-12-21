import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { DatabaseZap, X } from "lucide-react";
import { Sidebar, type UtilityPanel } from "../components/layout/Sidebar";
import { VaultPanel } from "../components/vault/VaultPanel";
import { IngestBridgePanel } from "../components/vault/IngestBridgePanel";
import { LocalSourcesPanel } from "../components/vault/LocalSourcesPanel";
import { ArchivePanel } from "../components/vault/ArchivePanel";
import { ConversationPane } from "../components/chat/ConversationPane";
import { ConversationReader } from "../components/chat/ConversationReader";
import { useVault } from "../hooks/useVault";
import {
  api,
  isTauriRuntime,
  type ImportReport,
  type IngestServerStatus,
  type MergeReport,
  type VaultSummary,
  type WatcherStatusReport,
} from "../lib/tauri";

const PANEL_TITLES: Record<UtilityPanel, string> = {
  sources: "Local sources",
  archive: "Export & merge archives",
  vault: "Vault & ingest bridge",
};

export function VaultPage() {
  const {
    vault,
    busy,
    error,
    lastPath,
    setLastPath,
    createVault,
    openVault,
    validateVault,
    closeVault,
    refresh: refreshVault,
  } = useVault();
  const [platform, setPlatform] = useState<string | null>(null);
  const [panel, setPanel] = useState<UtilityPanel | null>(null);
  const [refreshToken, setRefreshToken] = useState(0);
  const [bridge, setBridge] = useState<IngestServerStatus | null>(null);
  const [bridgeLoading, setBridgeLoading] = useState(false);
  const [watchers, setWatchers] = useState<WatcherStatusReport | null>(null);
  const [watchersLoading, setWatchersLoading] = useState(false);
  const [selectedConversationId, setSelectedConversationId] = useState<string | null>(null);
  const [highlightMessageId, setHighlightMessageId] = useState<string | null>(null);
  const lastWatcherSignature = useRef("");

  const refreshWatchers = useCallback((silent = false) => {
    if (!isTauriRuntime()) {
      setWatchers({
        watchers: [],
        error: "File watchers are only available in the desktop app.",
      });
      return;
    }

    if (!silent) setWatchersLoading(true);
    api
      .watcherStatus()
      .then(setWatchers)
      .catch((cause: unknown) => {
        setWatchers({
          watchers: [],
          error: cause instanceof Error ? cause.message : String(cause),
        });
      })
      .finally(() => {
        if (!silent) setWatchersLoading(false);
      });
  }, []);

  const refreshBridge = useCallback(() => {
    if (!isTauriRuntime()) {
      setBridge({
        running: false,
        address: null,
        baseUrl: null,
        token: null,
        error: "The ingest bridge is only available in the desktop app.",
      });
      return;
    }

    setBridgeLoading(true);
    api
      .ingestServerStatus()
      .then(setBridge)
      .catch((cause: unknown) => {
        setBridge({
          running: false,
          address: null,
          baseUrl: null,
          token: null,
          error: cause instanceof Error ? cause.message : String(cause),
        });
      })
      .finally(() => setBridgeLoading(false));
  }, []);

  useEffect(() => {
    refreshBridge();
    refreshWatchers(false);
  }, [refreshBridge, refreshWatchers, refreshToken]);

  useEffect(() => {
    if (!vault || !isTauriRuntime()) return;
    const timer = window.setInterval(() => refreshWatchers(true), 4000);
    return () => window.clearInterval(timer);
  }, [vault, refreshWatchers]);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    let debounceTimer: number | null = null;
    let unlisten: (() => void) | null = null;
    let cancelled = false;

    void listen("chatistory:vault-updated", () => {
      if (debounceTimer !== null) window.clearTimeout(debounceTimer);
      debounceTimer = window.setTimeout(() => {
        debounceTimer = null;
        setRefreshToken((value) => value + 1);
        void refreshVault();
      }, 400);
    }).then((fn) => {
      if (cancelled) fn();
      else unlisten = fn;
    });

    return () => {
      cancelled = true;
      if (debounceTimer !== null) window.clearTimeout(debounceTimer);
      unlisten?.();
    };
  }, [refreshVault]);

  useEffect(() => {
    setSelectedConversationId(null);
    setHighlightMessageId(null);
    setPanel(null);
  }, [vault?.vaultId]);

  useEffect(() => {
    if (!panel) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setPanel(null);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [panel]);

  // When the watchers ingest new conversations/messages, refresh the open
  // conversation list and vault counters without disturbing the reader.
  const watcherSignature =
    watchers?.watchers
      .map(
        (watcher) =>
          `${watcher.adapter}:${watcher.conversationsIngested}:${watcher.messagesIngested}`,
      )
      .join("|") ?? "";

  useEffect(() => {
    if (!vault) {
      lastWatcherSignature.current = "";
      return;
    }
    if (!watcherSignature) return;
    if (watcherSignature !== lastWatcherSignature.current) {
      const hasCounts =
        watchers?.watchers.some(
          (watcher) => watcher.conversationsIngested > 0 || watcher.messagesIngested > 0,
        ) ?? false;
      if (lastWatcherSignature.current !== "" || hasCounts) {
        setRefreshToken((value) => value + 1);
        void refreshVault();
      }
      lastWatcherSignature.current = watcherSignature;
    }
  }, [watcherSignature, watchers, vault, refreshVault]);

  const afterVaultChange = (summary: VaultSummary | null) => {
    if (summary) {
      setRefreshToken((value) => value + 1);
      setPanel(null);
    }
    return summary;
  };

  const afterImport = (report: ImportReport) => {
    if (report.conversationsImported > 0) {
      setRefreshToken((value) => value + 1);
      void refreshVault();
    }
  };

  const afterMerge = (report: MergeReport) => {
    if (
      report.conversationsAdded > 0 ||
      report.conversationsUpdated > 0 ||
      report.messagesAdded > 0 ||
      report.messagesUpdated > 0 ||
      report.assetsAdded > 0
    ) {
      setRefreshToken((value) => value + 1);
      void refreshVault();
    }
  };

  const selectConversation = useCallback(
    (conversationId: string, messageId?: string | null) => {
      setSelectedConversationId(conversationId);
      setHighlightMessageId(messageId ?? null);
    },
    [],
  );

  const closeCurrentVault = async () => {
    await closeVault();
    setPanel(null);
    setSelectedConversationId(null);
    setHighlightMessageId(null);
    setRefreshToken((value) => value + 1);
  };

  const overlay = panel ? (
    <div
      className="fixed inset-0 z-40 flex items-start justify-center overflow-y-auto bg-black/60 p-4 backdrop-blur-sm sm:items-center sm:p-8"
      role="dialog"
      aria-modal="true"
      aria-label={PANEL_TITLES[panel]}
      onClick={() => setPanel(null)}
    >
      <div
        className="relative w-full max-w-4xl rounded-2xl border border-line bg-surface p-4 shadow-2xl sm:p-5"
        onClick={(event) => event.stopPropagation()}
      >
        <div className="mb-3 flex items-center justify-between gap-3 px-1">
          <h2 className="text-sm font-semibold text-ink-strong">{PANEL_TITLES[panel]}</h2>
          <button
            type="button"
            className="grid size-8 place-items-center rounded-lg border border-line bg-tint text-ink-muted transition hover:bg-tint-hover hover:text-ink-strong"
            onClick={() => setPanel(null)}
            aria-label="Close panel"
          >
            <X className="size-4" aria-hidden />
          </button>
        </div>

        <div className="space-y-4">
          {panel === "sources" ? (
            <LocalSourcesPanel
              vaultOpen={vault !== null}
              watchers={watchers}
              watchersLoading={watchersLoading}
              onRefreshWatchers={() => refreshWatchers(false)}
              onImported={afterImport}
            />
          ) : null}
          {panel === "archive" ? (
            <ArchivePanel vaultOpen={vault !== null} onMerged={afterMerge} />
          ) : null}
          {panel === "vault" ? (
            <>
              <VaultPanel
                vault={vault}
                busy={busy}
                error={error}
                initialPath={lastPath}
                onPathChange={setLastPath}
                onCreate={(path) => createVault(path).then(afterVaultChange)}
                onOpen={(path) => openVault(path).then(afterVaultChange)}
                onValidate={validateVault}
                onClose={closeCurrentVault}
              />
              <IngestBridgePanel
                status={bridge}
                loading={bridgeLoading}
                vaultOpen={vault !== null}
                onRefresh={refreshBridge}
              />
            </>
          ) : null}
        </div>
      </div>
    </div>
  ) : null;

  if (vault) {
    return (
      <>
        <div className="flex h-full min-h-0 overflow-hidden">
          <Sidebar
            vault={vault}
            selectedPlatform={platform}
            onSelectPlatform={setPlatform}
            onOpenPanel={setPanel}
          />
          <ConversationPane
            vaultOpen
            platform={platform}
            refreshToken={refreshToken}
            selectedConversationId={selectedConversationId}
            onSelectConversation={selectConversation}
          />
          <ConversationReader
            conversationId={selectedConversationId}
            highlightMessageId={highlightMessageId}
            refreshToken={refreshToken}
          />
        </div>
        {overlay}
      </>
    );
  }

  return (
    <>
      <div className="flex h-full min-h-0">
        <Sidebar vault={null} selectedPlatform={platform} onSelectPlatform={setPlatform} />

        <main className="min-w-0 flex-1 overflow-y-auto">
          <div className="mx-auto w-full max-w-5xl space-y-5 px-8 py-8">
            <header className="flex flex-wrap items-end justify-between gap-3">
              <div>
                <p className="flex items-center gap-2 text-[11px] font-medium uppercase tracking-[0.16em] text-accent">
                  <DatabaseZap className="size-3.5" aria-hidden />
                  Local-first archive
                </p>
                <h1 className="mt-1.5 text-2xl font-semibold tracking-tight text-ink-strong">
                  Your local AI archive
                </h1>
                <p className="mt-1 text-xs text-ink-muted">
                  Portable SQLite storage, tree-aware conversations, FTS5 search, a
                  loopback-only ingest bridge, local watchers and portable{" "}
                  <code className="rounded bg-tint px-1 py-0.5 font-mono text-[11px] text-ink-soft">.aivault</code> export/merge.
                </p>
              </div>
            </header>

            <VaultPanel
              vault={null}
              busy={busy}
              error={error}
              initialPath={lastPath}
              onPathChange={setLastPath}
              onCreate={(path) => createVault(path).then(afterVaultChange)}
              onOpen={(path) => openVault(path).then(afterVaultChange)}
              onValidate={validateVault}
              onClose={closeCurrentVault}
            />

            <IngestBridgePanel
              status={bridge}
              loading={bridgeLoading}
              vaultOpen={false}
              onRefresh={refreshBridge}
            />

            <LocalSourcesPanel
              vaultOpen={false}
              watchers={watchers}
              watchersLoading={watchersLoading}
              onRefreshWatchers={() => refreshWatchers(false)}
              onImported={afterImport}
            />
          </div>
        </main>
      </div>
      {overlay}
    </>
  );
}
