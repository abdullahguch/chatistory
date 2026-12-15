import { useEffect, useState } from "react";
import { MessagesSquare, RefreshCw } from "lucide-react";
import { api, type ConversationSummary } from "../../lib/tauri";
import { formatDate, platformLabel } from "../../lib/format";

interface ConversationListProps {
  vaultOpen: boolean;
  refreshToken: number;
}

export function ConversationList({ vaultOpen, refreshToken }: ConversationListProps) {
  const [conversations, setConversations] = useState<ConversationSummary[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [reloadToken, setReloadToken] = useState(0);

  useEffect(() => {
    if (!vaultOpen) {
      setConversations([]);
      return;
    }

    let cancelled = false;
    setLoading(true);
    setError(null);

    api
      .listConversations(25, 0)
      .then((rows) => {
        if (!cancelled) setConversations(rows);
      })
      .catch((cause: unknown) => {
        if (!cancelled) setError(cause instanceof Error ? cause.message : String(cause));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });

    return () => {
      cancelled = true;
    };
  }, [vaultOpen, refreshToken, reloadToken]);

  if (!vaultOpen) return null;

  return (
    <section className="vault-card p-6">
      <div className="flex items-center justify-between gap-3">
        <div>
          <h2 className="text-base font-semibold text-slate-100">Recent conversations</h2>
          <p className="mt-1 text-xs text-slate-400">Newest activity first.</p>
        </div>
        <button
          type="button"
          className="vault-button-ghost px-3 py-1.5 text-xs"
          disabled={loading}
          onClick={() => setReloadToken((value) => value + 1)}
          aria-label="Refresh conversation list"
        >
          <RefreshCw className={loading ? "size-3.5 animate-spin" : "size-3.5"} aria-hidden />
          Refresh
        </button>
      </div>

      {error ? (
        <p className="mt-4 rounded-xl border border-rose-500/25 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
          {error}
        </p>
      ) : null}

      {conversations.length === 0 && !loading && !error ? (
        <p className="mt-6 flex items-center justify-center gap-2 rounded-xl border border-dashed border-white/10 py-8 text-xs text-slate-500">
          <MessagesSquare className="size-4" aria-hidden />
          No conversations ingested yet.
        </p>
      ) : null}

      {conversations.length > 0 ? (
        <ul className="mt-4 divide-y divide-white/5">
          {conversations.map((conversation) => (
            <li
              key={conversation.id}
              className="flex items-center gap-3 py-2.5 first:pt-0 last:pb-0"
            >
              <div className="min-w-0 flex-1">
                <p className="truncate text-xs font-medium text-slate-200">
                  {conversation.title || "Untitled"}
                </p>
                <p className="mt-0.5 truncate text-[10px] text-slate-500">
                  {platformLabel(conversation.platform)} ·{" "}
                  {conversation.messageCount} messages · {formatDate(conversation.updatedAt)}
                </p>
              </div>
              {conversation.modelSlug ? (
                <span className="vault-chip shrink-0 py-0.5 text-[10px] normal-case tracking-normal">
                  {conversation.modelSlug}
                </span>
              ) : null}
            </li>
          ))}
        </ul>
      ) : null}
    </section>
  );
}
