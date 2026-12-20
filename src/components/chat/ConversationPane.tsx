import { useEffect, useState, type FormEvent, type ReactNode } from "react";
import {
  Loader2,
  MessagesSquare,
  RefreshCw,
  Search,
  SearchX,
  X,
} from "lucide-react";
import {
  api,
  type ConversationSummary,
  type SearchHit,
} from "../../lib/tauri";
import { formatCount, formatDate, platformLabel } from "../../lib/format";
import { cn } from "../../lib/utils";

interface ConversationPaneProps {
  vaultOpen: boolean;
  platform: string | null;
  refreshToken: number;
  selectedConversationId: string | null;
  onSelectConversation: (conversationId: string, messageId?: string | null) => void;
}

const PAGE_SIZE = 100;

function renderSnippet(snippet: string): ReactNode {
  return snippet.split(/(\uE000[^\uE001]*\uE001)/g).map((part, index) =>
    part.startsWith("\uE000") && part.endsWith("\uE001") ? (
      <mark key={index} className="rounded bg-accent/25 px-0.5 text-accent-soft">
        {part.slice(1, -1)}
      </mark>
    ) : (
      <span key={index}>{part}</span>
    ),
  );
}

export function ConversationPane({
  vaultOpen,
  platform,
  refreshToken,
  selectedConversationId,
  onSelectConversation,
}: ConversationPaneProps) {
  const [query, setQuery] = useState("");
  const [activeQuery, setActiveQuery] = useState("");
  const [hits, setHits] = useState<SearchHit[]>([]);
  const [searching, setSearching] = useState(false);
  const [searchError, setSearchError] = useState<string | null>(null);
  const [conversations, setConversations] = useState<ConversationSummary[]>([]);
  const [listLoading, setListLoading] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [hasMore, setHasMore] = useState(false);
  const [listError, setListError] = useState<string | null>(null);
  const [reloadToken, setReloadToken] = useState(0);

  useEffect(() => {
    const trimmed = query.trim();
    if (!trimmed) {
      setActiveQuery("");
      return;
    }
    const timer = window.setTimeout(() => setActiveQuery(trimmed), 300);
    return () => window.clearTimeout(timer);
  }, [query]);

  useEffect(() => {
    if (!vaultOpen || !activeQuery) {
      setHits([]);
      setSearching(false);
      setSearchError(null);
      return;
    }

    let cancelled = false;
    setSearching(true);
    setSearchError(null);

    api
      .searchMessages(activeQuery, { limit: 100, platform })
      .then((results) => {
        if (!cancelled) {
          setHits(results);
          setSearching(false);
        }
      })
      .catch((cause: unknown) => {
        if (!cancelled) {
          setHits([]);
          setSearchError(cause instanceof Error ? cause.message : String(cause));
          setSearching(false);
        }
      });

    return () => {
      cancelled = true;
    };
  }, [activeQuery, platform, vaultOpen, refreshToken, reloadToken]);

  useEffect(() => {
    if (!vaultOpen) {
      setConversations([]);
      setHasMore(false);
      setListError(null);
      setListLoading(false);
      return;
    }

    let cancelled = false;
    setListLoading(true);
    setListError(null);

    api
      .listConversations(PAGE_SIZE, 0, platform)
      .then((rows) => {
        if (!cancelled) {
          setConversations(rows);
          setHasMore(rows.length === PAGE_SIZE);
          setListLoading(false);
        }
      })
      .catch((cause: unknown) => {
        if (!cancelled) {
          setListError(cause instanceof Error ? cause.message : String(cause));
          setListLoading(false);
        }
      });

    return () => {
      cancelled = true;
    };
  }, [vaultOpen, platform, refreshToken, reloadToken]);

  const loadMore = () => {
    if (!vaultOpen || loadingMore || !hasMore) return;
    setLoadingMore(true);
    api
      .listConversations(PAGE_SIZE, conversations.length, platform)
      .then((rows) => {
        setConversations((current) => {
          const seen = new Set(current.map((item) => item.id));
          return [...current, ...rows.filter((item) => !seen.has(item.id))];
        });
        setHasMore(rows.length === PAGE_SIZE);
      })
      .catch((cause: unknown) => {
        setListError(cause instanceof Error ? cause.message : String(cause));
      })
      .finally(() => setLoadingMore(false));
  };

  const submit = (event: FormEvent) => {
    event.preventDefault();
    setActiveQuery(query.trim());
  };

  const clearSearch = () => {
    setQuery("");
    setActiveQuery("");
    setHits([]);
    setSearchError(null);
  };

  return (
    <aside className="flex w-80 shrink-0 flex-col border-r border-white/8 bg-vault-900/35">
      <div className="shrink-0 border-b border-white/8 px-4 py-3.5">
        <div className="flex items-center justify-between gap-2">
          <div>
            <p className="text-[10px] font-semibold uppercase tracking-[0.18em] text-slate-500">
              Library
            </p>
            <h2 className="mt-0.5 text-sm font-semibold text-slate-100">
              {platform ? platformLabel(platform) : "All conversations"}
            </h2>
          </div>
          <button
            type="button"
            className="vault-button-ghost px-2 py-1.5 text-[11px]"
            disabled={listLoading || searching}
            onClick={() => setReloadToken((value) => value + 1)}
            title="Refresh list"
            aria-label="Refresh list"
          >
            <RefreshCw
              className={cn("size-3.5", (listLoading || searching) && "animate-spin")}
              aria-hidden
            />
          </button>
        </div>

        <form className="relative mt-3" onSubmit={submit}>
          <Search
            className="pointer-events-none absolute left-3 top-1/2 size-3.5 -translate-y-1/2 text-slate-500"
            aria-hidden
          />
          <input
            className="vault-input py-2 pl-8 pr-8 text-xs"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            placeholder="Search messages (FTS5)…"
            disabled={!vaultOpen}
            aria-label="Search messages"
          />
          {query ? (
            <button
              type="button"
              className="absolute right-2.5 top-1/2 grid size-5 -translate-y-1/2 place-items-center rounded text-slate-500 transition hover:bg-white/10 hover:text-slate-200"
              onClick={clearSearch}
              aria-label="Clear search"
            >
              <X className="size-3" aria-hidden />
            </button>
          ) : null}
        </form>
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto px-2 py-2">
        {activeQuery ? (
          <>
            <div className="flex items-center justify-between px-2 py-1.5 text-[10px] uppercase tracking-[0.14em] text-slate-500">
              <span>Search results</span>
              {searching ? (
                <Loader2 className="size-3 animate-spin" aria-hidden />
              ) : (
                <span>
                  {hits.length} match{hits.length === 1 ? "" : "es"}
                </span>
              )}
            </div>

            {searchError ? (
              <p className="mx-1 mt-2 rounded-xl border border-rose-500/25 bg-rose-500/10 px-3 py-2 text-[11px] text-rose-200">
                {searchError}
              </p>
            ) : null}

            {!searching && hits.length === 0 && !searchError ? (
              <p className="mt-8 flex flex-col items-center gap-2 px-4 text-center text-xs text-slate-500">
                <SearchX className="size-5 text-slate-600" aria-hidden />
                No messages match “{activeQuery}”.
              </p>
            ) : null}

            <ul className="space-y-1.5">
              {hits.map((hit) => (
                <li key={hit.messageId}>
                  <button
                    type="button"
                    onClick={() => onSelectConversation(hit.conversationId, hit.messageId)}
                    className={cn(
                      "w-full rounded-xl border px-3 py-2.5 text-left transition",
                      selectedConversationId === hit.conversationId
                        ? "border-accent/30 bg-accent/10"
                        : "border-white/6 bg-black/15 hover:border-white/12 hover:bg-white/[0.04]",
                    )}
                  >
                    <div className="flex items-center gap-1.5">
                      <span className="truncate text-xs font-medium text-slate-100">
                        {hit.conversationTitle || "Untitled"}
                      </span>
                      <span className="ml-auto shrink-0 text-[10px] text-slate-500">
                        {formatDate(hit.createdAt)}
                      </span>
                    </div>
                    <div className="mt-1 flex items-center gap-2 text-[10px] text-slate-500">
                      <span>{platformLabel(hit.platform)}</span>
                      <span className="uppercase tracking-wider">{hit.role}</span>
                    </div>
                    <p className="mt-1.5 line-clamp-3 text-[11px] leading-relaxed text-slate-400">
                      {renderSnippet(hit.snippet)}
                    </p>
                  </button>
                </li>
              ))}
            </ul>
          </>
        ) : (
          <>
            <div className="flex items-center justify-between px-2 py-1.5 text-[10px] uppercase tracking-[0.14em] text-slate-500">
              <span>Conversations</span>
              <span>{formatCount(conversations.length)}</span>
            </div>

            {listError ? (
              <p className="mx-1 mt-2 rounded-xl border border-rose-500/25 bg-rose-500/10 px-3 py-2 text-[11px] text-rose-200">
                {listError}
              </p>
            ) : null}

            {!listLoading && conversations.length === 0 && !listError ? (
              <p className="mt-8 flex flex-col items-center gap-2 px-4 text-center text-xs text-slate-500">
                <MessagesSquare className="size-5 text-slate-600" aria-hidden />
                No conversations yet. Use Local sources to import an archive or watch
                OpenCode / Claude Code sessions.
              </p>
            ) : null}

            <ul className="space-y-1">
              {conversations.map((conversation) => (
                <li key={conversation.id}>
                  <button
                    type="button"
                    onClick={() => onSelectConversation(conversation.id, null)}
                    className={cn(
                      "w-full rounded-xl border px-3 py-2.5 text-left transition",
                      selectedConversationId === conversation.id
                        ? "border-accent/30 bg-accent/10"
                        : "border-transparent hover:border-white/8 hover:bg-white/[0.04]",
                    )}
                  >
                    <p className="truncate text-xs font-medium text-slate-100">
                      {conversation.title || "Untitled"}
                    </p>
                    <div className="mt-1 flex items-center gap-2 text-[10px] text-slate-500">
                      <span>{platformLabel(conversation.platform)}</span>
                      <span>·</span>
                      <span>{formatCount(conversation.messageCount)} msgs</span>
                      <span className="ml-auto shrink-0">
                        {formatDate(conversation.updatedAt)}
                      </span>
                    </div>
                    {conversation.modelSlug ? (
                      <span className="mt-1.5 inline-block max-w-full truncate rounded bg-white/[0.05] px-1.5 py-0.5 text-[10px] text-slate-400">
                        {conversation.modelSlug}
                      </span>
                    ) : null}
                  </button>
                </li>
              ))}
            </ul>

            {hasMore ? (
              <div className="px-2 py-3">
                <button
                  type="button"
                  className="vault-button-ghost w-full justify-center py-1.5 text-xs"
                  onClick={loadMore}
                  disabled={loadingMore}
                >
                  {loadingMore ? (
                    <Loader2 className="size-3.5 animate-spin" aria-hidden />
                  ) : null}
                  {loadingMore ? "Loading…" : "Load more"}
                </button>
              </div>
            ) : null}
          </>
        )}
      </div>
    </aside>
  );
}
