import { useCallback, useEffect, useState } from "react";
import {
  AlertTriangle,
  FolderGit2,
  Loader2,
  MessagesSquare,
  RefreshCw,
} from "lucide-react";
import { api, type ConversationDetail } from "../../lib/tauri";
import { formatDate, formatCount, platformLabel } from "../../lib/format";
import { ChatThread } from "./ChatThread";

interface ConversationReaderProps {
  conversationId: string | null;
  highlightMessageId: string | null;
  refreshToken: number;
}

export function ConversationReader({
  conversationId,
  highlightMessageId,
  refreshToken,
}: ConversationReaderProps) {
  const [detail, setDetail] = useState<ConversationDetail | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [reloadToken, setReloadToken] = useState(0);

  const reload = useCallback(() => setReloadToken((value) => value + 1), []);

  useEffect(() => {
    setDetail(null);
  }, [conversationId]);

  useEffect(() => {
    if (!conversationId) {
      setDetail(null);
      setError(null);
      setLoading(false);
      return;
    }

    let cancelled = false;
    setLoading(true);
    setError(null);

    api
      .getConversation(conversationId)
      .then((result) => {
        if (!cancelled) {
          setDetail(result);
          setLoading(false);
        }
      })
      .catch((cause: unknown) => {
        if (!cancelled) {
          setError(cause instanceof Error ? cause.message : String(cause));
          setLoading(false);
        }
      });

    return () => {
      cancelled = true;
    };
  }, [conversationId, refreshToken, reloadToken]);

  if (!conversationId) {
    return (
      <section className="flex min-w-0 flex-1 items-center justify-center bg-vault-950/30 p-8">
        <div className="max-w-sm text-center">
          <div className="mx-auto grid size-14 place-items-center rounded-2xl border border-white/8 bg-white/[0.035] text-accent">
            <MessagesSquare className="size-6" aria-hidden />
          </div>
          <h2 className="mt-4 text-base font-semibold text-slate-100">
            Choose a conversation
          </h2>
          <p className="mt-2 text-xs leading-relaxed text-slate-400">
            Pick a chat on the left or search across your archive with full-text
            search. Branches, reasoning traces and media stay inside your local
            vault.
          </p>
        </div>
      </section>
    );
  }

  return (
    <section className="flex min-w-0 flex-1 flex-col bg-vault-950/30">
      <header className="shrink-0 border-b border-white/8 bg-vault-900/50 px-5 py-3.5">
        {detail ? (
          <div className="flex flex-wrap items-start justify-between gap-3">
            <div className="min-w-0 flex-1">
              <div className="flex flex-wrap items-center gap-2">
                <h1 className="truncate text-base font-semibold text-slate-50">
                  {detail.title || "Untitled"}
                </h1>
                <span className="vault-chip py-0.5 text-[10px]">
                  {platformLabel(detail.platform)}
                </span>
                {detail.modelSlug ? (
                  <span className="vault-chip py-0.5 text-[10px] normal-case tracking-normal">
                    {detail.modelSlug}
                  </span>
                ) : null}
              </div>
              <div className="mt-1.5 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] text-slate-500">
                <span>{formatCount(detail.messages.length)} messages</span>
                <span>Updated {formatDate(detail.updatedAt)}</span>
                <span className="capitalize">{detail.sourceType.replace(/_/g, " ")}</span>
                {detail.workspacePath ? (
                  <span
                    className="inline-flex max-w-[320px] items-center gap-1 truncate font-mono text-[10px] text-slate-500"
                    title={detail.workspacePath}
                  >
                    <FolderGit2 className="size-3 shrink-0" aria-hidden />
                    {detail.workspacePath}
                  </span>
                ) : null}
              </div>
            </div>
            <button
              type="button"
              className="vault-button-ghost px-2.5 py-1.5 text-xs"
              onClick={reload}
              disabled={loading}
              title="Reload conversation"
            >
              <RefreshCw
                className={`size-3.5 ${loading ? "animate-spin" : ""}`}
                aria-hidden
              />
              Reload
            </button>
          </div>
        ) : (
          <div className="h-5" />
        )}
      </header>

      <div className="min-h-0 flex-1 overflow-hidden flex flex-col">
        {error && detail ? (
          <div className="mx-5 mt-3 flex items-start gap-2 rounded-xl border border-amber-500/25 bg-amber-500/10 px-3 py-2 text-[11px] text-amber-100">
            <AlertTriangle className="mt-0.5 size-3.5 shrink-0" aria-hidden />
            <span>Refresh failed: {error}</span>
          </div>
        ) : null}
        {error && !detail ? (
          <div className="m-5 flex items-start gap-2 rounded-xl border border-rose-500/25 bg-rose-500/10 px-3 py-2.5 text-xs text-rose-200">
            <AlertTriangle className="mt-0.5 size-4 shrink-0" aria-hidden />
            <div>
              <p className="font-medium">Could not load this conversation</p>
              <p className="mt-0.5 text-rose-200/80">{error}</p>
            </div>
          </div>
        ) : !detail && loading ? (
          <div className="flex h-full items-center justify-center gap-2 text-xs text-slate-400">
            <Loader2 className="size-4 animate-spin" aria-hidden />
            Loading conversation…
          </div>
        ) : detail ? (
          <div className="min-h-0 flex-1">
            <ChatThread detail={detail} highlightMessageId={highlightMessageId} />
          </div>
        ) : null}
      </div>
    </section>
  );
}
