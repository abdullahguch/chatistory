import { useEffect, useState, type FormEvent, type ReactNode } from "react";
import { Loader2, Search, SearchX } from "lucide-react";
import { api, type SearchHit } from "../../lib/tauri";
import { formatDate, platformLabel } from "../../lib/format";

interface SearchResultsProps {
  vaultOpen: boolean;
  platform: string | null;
  refreshToken: number;
}

export function SearchResults({ vaultOpen, platform, refreshToken }: SearchResultsProps) {
  const [query, setQuery] = useState("");
  const [activeQuery, setActiveQuery] = useState("");
  const [hits, setHits] = useState<SearchHit[]>([]);
  const [searching, setSearching] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!activeQuery || !vaultOpen) {
      setHits([]);
      return;
    }

    let cancelled = false;
    setSearching(true);
    setError(null);

    api
      .searchMessages(activeQuery, { limit: 75, platform })
      .then((results) => {
        if (!cancelled) setHits(results);
      })
      .catch((cause: unknown) => {
        if (!cancelled) {
          setHits([]);
          setError(cause instanceof Error ? cause.message : String(cause));
        }
      })
      .finally(() => {
        if (!cancelled) setSearching(false);
      });

    return () => {
      cancelled = true;
    };
  }, [activeQuery, platform, vaultOpen, refreshToken]);

  const submit = (event: FormEvent) => {
    event.preventDefault();
    const trimmed = query.trim();
    setActiveQuery(trimmed);
    if (!trimmed) setHits([]);
  };

  return (
    <section className="vault-card p-6">
      <div className="flex items-center justify-between gap-3">
        <div>
          <h2 className="text-base font-semibold text-ink-strong">Full-text search</h2>
          <p className="mt-1 text-xs text-ink-muted">
            FTS5 across message bodies and conversation titles.
          </p>
        </div>
        {platform ? (
          <span className="vault-chip text-accent">{platformLabel(platform)}</span>
        ) : (
          <span className="vault-chip">All platforms</span>
        )}
      </div>

      <form className="mt-4 flex gap-2" onSubmit={submit}>
        <div className="relative flex-1">
          <Search
            className="pointer-events-none absolute left-3 top-1/2 size-4 -translate-y-1/2 text-ink-faint"
            aria-hidden
          />
          <input
            className="vault-input pl-9"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            placeholder={vaultOpen ? "Search your archive…" : "Open a vault to search"}
            disabled={!vaultOpen}
            aria-label="Search messages"
          />
        </div>
        <button
          type="submit"
          className="vault-button-primary"
          disabled={!vaultOpen || searching || query.trim().length === 0}
        >
          {searching ? (
            <Loader2 className="size-4 animate-spin" aria-hidden />
          ) : (
            <Search className="size-4" aria-hidden />
          )}
          Search
        </button>
      </form>

      {error ? (
        <p className="mt-4 rounded-xl border border-danger/25 bg-danger/10 px-3 py-2 text-xs text-danger">
          {error}
        </p>
      ) : null}

      {activeQuery && !searching && hits.length === 0 && !error ? (
        <p className="mt-6 flex items-center justify-center gap-2 py-8 text-xs text-ink-faint">
          <SearchX className="size-4" aria-hidden />
          No messages match “{activeQuery}”.
        </p>
      ) : null}

      {hits.length > 0 ? (
        <ul className="mt-5 space-y-2">
          {hits.map((hit) => (
            <li
              key={hit.messageId}
              className="rounded-xl border border-line bg-panel p-3.5 transition hover:border-line-strong hover:bg-tint"
            >
              <div className="flex flex-wrap items-center gap-2">
                <span className="text-xs font-medium text-ink-strong">
                  {hit.conversationTitle || "Untitled"}
                </span>
                <span className="vault-chip py-0.5 text-[10px]">
                  {platformLabel(hit.platform)}
                </span>
                <span className="text-[10px] uppercase tracking-wider text-ink-faint">
                  {hit.role}
                </span>
                <span className="ml-auto text-[10px] text-ink-faint">
                  {formatDate(hit.createdAt)}
                </span>
              </div>
              <p className="mt-2 text-xs leading-relaxed text-ink-muted">
                {renderSnippet(hit.snippet)}
              </p>
            </li>
          ))}
        </ul>
      ) : null}
    </section>
  );
}

function renderSnippet(snippet: string): ReactNode {
  return snippet.split(/(\[[^\]]*\])/g).map((part, index) =>
    part.startsWith("[") && part.endsWith("]") ? (
      <mark
        key={index}
        className="rounded bg-accent/20 px-0.5 font-medium text-accent-soft"
      >
        {part.slice(1, -1)}
      </mark>
    ) : (
      <span key={index}>{part}</span>
    ),
  );
}
