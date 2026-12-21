import { useEffect, useMemo, useRef, useState } from "react";
import {
  Bot,
  ChevronLeft,
  ChevronRight,
  GitBranch,
  Settings2,
  User,
  Wrench,
} from "lucide-react";
import type { ConversationDetail, MessageView } from "../../lib/tauri";
import { formatDate, roleLabel } from "../../lib/format";
import { cn } from "../../lib/utils";
import { Markdown } from "./Markdown";
import { MediaPreview } from "../media/MediaPreview";

interface ChatThreadProps {
  detail: ConversationDetail;
  highlightMessageId?: string | null;
}

interface BranchTree {
  roots: MessageView[];
  children: Map<string, MessageView[]>;
  idSet: Set<string>;
}

function buildTree(messages: MessageView[]): BranchTree {
  const idSet = new Set(messages.map((message) => message.id));
  const children = new Map<string, MessageView[]>();
  const roots: MessageView[] = [];

  for (const message of messages) {
    const parent =
      message.parentMessageId && message.parentMessageId !== message.id
        ? message.parentMessageId
        : null;
    if (!parent || !idSet.has(parent)) {
      roots.push(message);
    } else {
      const siblings = children.get(parent) ?? [];
      siblings.push(message);
      children.set(parent, siblings);
    }
  }

  return { roots, children, idSet };
}

const ROLE_STYLES: Record<
  string,
  { card: string; badge: string; icon: typeof User }
> = {
  user: {
    card: "border-accent/25 bg-accent/[0.06]",
    badge: "bg-accent/15 text-accent",
    icon: User,
  },
  assistant: {
    card: "border-line bg-panel",
    badge: "bg-info/15 text-info",
    icon: Bot,
  },
  system: {
    card: "border-warn/25 bg-warn/[0.06]",
    badge: "bg-warn/15 text-warn",
    icon: Settings2,
  },
  tool: {
    card: "border-tool/25 bg-tool/[0.06]",
    badge: "bg-tool/15 text-tool",
    icon: Wrench,
  },
};

export function ChatThread({ detail, highlightMessageId }: ChatThreadProps) {
  const [choices, setChoices] = useState<Record<string, string>>({});
  const containerRef = useRef<HTMLDivElement>(null);

  const tree = useMemo(() => buildTree(detail.messages), [detail.messages]);

  useEffect(() => {
    setChoices({});
  }, [detail.id]);

  // When jumping to a search hit inside a non-default branch, walk up its
  // ancestors and seed `choices` so that branch is selected automatically.
  useEffect(() => {
    if (!highlightMessageId) return;
    const byId = new Map(detail.messages.map((message) => [message.id, message]));
    let cursor = byId.get(highlightMessageId);
    if (!cursor) return;
    const nextChoices: Record<string, string> = {};
    const visited = new Set<string>();
    while (cursor && !visited.has(cursor.id)) {
      visited.add(cursor.id);
      const parentId: string | null =
        cursor.parentMessageId &&
        cursor.parentMessageId !== cursor.id &&
        tree.idSet.has(cursor.parentMessageId)
          ? cursor.parentMessageId
          : null;
      nextChoices[parentId ?? "root"] = cursor.id;
      cursor = parentId ? byId.get(parentId) : undefined;
    }
    setChoices((current) => ({ ...current, ...nextChoices }));
  }, [highlightMessageId, detail.messages, tree.idSet]);

  // Follow the most recently chosen branch, falling back to the newest sibling
  // at every fork. Handle flat unlinked multi-root threads sequentially and keep
  // leading childless system roots visible above the main thread.
  const path = useMemo(() => {
    const result: MessageView[] = [];
    const visited = new Set<string>();

    if (tree.roots.length > 1) {
      const anyRootHasChildren = tree.roots.some(
        (root) => (tree.children.get(root.id)?.length ?? 0) > 0,
      );
      if (!anyRootHasChildren) {
        return tree.roots;
      }
    }

    let leadingEnd = 0;
    while (
      leadingEnd < tree.roots.length - 1 &&
      tree.roots[leadingEnd].role === "system" &&
      (tree.children.get(tree.roots[leadingEnd].id)?.length ?? 0) === 0
    ) {
      result.push(tree.roots[leadingEnd]);
      visited.add(tree.roots[leadingEnd].id);
      leadingEnd += 1;
    }

    let siblings = tree.roots.slice(leadingEnd);
    let isFirstBranch = true;
    while (siblings.length > 0) {
      const parentKey = isFirstBranch ? "root" : result[result.length - 1].id;
      const preferred = choices[parentKey];
      const node =
        (preferred ? siblings.find((candidate) => candidate.id === preferred) : undefined) ??
        siblings[siblings.length - 1];
      if (!node || visited.has(node.id)) break;
      visited.add(node.id);
      result.push(node);
      isFirstBranch = false;
      siblings = tree.children.get(node.id) ?? [];
    }

    return result;
  }, [tree, choices]);

  useEffect(() => {
    if (highlightMessageId) return;
    const container = containerRef.current;
    if (!container) return;
    const frame = window.requestAnimationFrame(() => {
      container.scrollTop = container.scrollHeight;
    });
    return () => window.cancelAnimationFrame(frame);
  }, [detail.id, highlightMessageId]);

  useEffect(() => {
    if (!highlightMessageId) return;
    const container = containerRef.current;
    if (!container) return;
    const timer = window.setTimeout(() => {
      const target = container.querySelector(
        `[data-message-id="${highlightMessageId.replace(/"/g, '\\"')}"]`,
      );
      target?.scrollIntoView({ block: "center", behavior: "smooth" });
    }, 60);
    return () => window.clearTimeout(timer);
  }, [highlightMessageId, detail.id, path.length]);

  if (detail.messages.length === 0) {
    return (
      <div className="flex h-full items-center justify-center p-8 text-xs text-ink-faint">
        This conversation has no messages.
      </div>
    );
  }

  return (
    <div ref={containerRef} className="h-full overflow-y-auto px-5 py-5">
      <div className="mx-auto flex max-w-3xl flex-col gap-4">
        {path.map((message) => {
          const parentKey =
            message.parentMessageId &&
            message.parentMessageId !== message.id &&
            tree.idSet.has(message.parentMessageId)
              ? message.parentMessageId
              : "root";
          const siblings =
            parentKey === "root" ? tree.roots : (tree.children.get(parentKey) ?? [message]);
          const siblingIndex = Math.max(
            0,
            siblings.findIndex((sibling) => sibling.id === message.id),
          );
          const style = ROLE_STYLES[message.role] ?? ROLE_STYLES.assistant;
          const RoleIcon = style.icon;
          const highlighted = highlightMessageId === message.id;

          return (
            <article
              key={message.id}
              data-message-id={message.id}
              className={cn(
                "rounded-2xl border px-4 py-3.5 shadow-sm transition",
                style.card,
                highlighted && "ring-2 ring-accent/60 ring-offset-2 ring-offset-canvas",
              )}
            >
              {siblings.length > 1 ? (
                <div className="mb-2.5 flex flex-wrap items-center gap-2 border-b border-line pb-2 text-[11px] text-ink-muted">
                  <span className="inline-flex items-center gap-1.5">
                    <GitBranch className="size-3.5 text-accent" aria-hidden />
                    Branch {siblingIndex + 1} of {siblings.length}
                  </span>
                  <div className="ml-auto flex items-center gap-1">
                    <button
                      type="button"
                      className="grid size-6 place-items-center rounded-md border border-line bg-tint text-ink-soft transition hover:bg-tint-hover disabled:opacity-30"
                      disabled={siblingIndex === 0}
                      onClick={() => {
                        const previous = siblings[siblingIndex - 1];
                        if (previous) {
                          setChoices((current) => ({ ...current, [parentKey]: previous.id }));
                        }
                      }}
                      aria-label="Previous branch"
                      title="Previous branch"
                    >
                      <ChevronLeft className="size-3.5" aria-hidden />
                    </button>
                    <button
                      type="button"
                      className="grid size-6 place-items-center rounded-md border border-line bg-tint text-ink-soft transition hover:bg-tint-hover disabled:opacity-30"
                      disabled={siblingIndex >= siblings.length - 1}
                      onClick={() => {
                        const next = siblings[siblingIndex + 1];
                        if (next) {
                          setChoices((current) => ({ ...current, [parentKey]: next.id }));
                        }
                      }}
                      aria-label="Next branch"
                      title="Next branch"
                    >
                      <ChevronRight className="size-3.5" aria-hidden />
                    </button>
                  </div>
                </div>
              ) : null}

              <header className="mb-2 flex flex-wrap items-center gap-2">
                <span
                  className={cn(
                    "inline-flex items-center gap-1.5 rounded-full px-2 py-0.5 text-[10px] font-semibold uppercase tracking-wider",
                    style.badge,
                  )}
                >
                  <RoleIcon className="size-3" aria-hidden />
                  {roleLabel(message.role)}
                </span>
                {message.modelSlug ? (
                  <span className="vault-chip py-0.5 text-[10px] normal-case tracking-normal">
                    {message.modelSlug}
                  </span>
                ) : null}
                <time className="ml-auto text-[10px] text-ink-faint">
                  {formatDate(message.createdAt)}
                </time>
              </header>

              {message.thinkingMarkdown ? (
                <details className="mb-2.5 rounded-xl border border-line bg-field">
                  <summary className="cursor-pointer select-none px-3 py-1.5 text-[11px] font-medium text-ink-muted hover:text-ink-strong">
                    Reasoning trace
                  </summary>
                  <div className="border-t border-line px-3 py-2.5">
                    <Markdown
                      content={message.thinkingMarkdown}
                      className="text-xs text-ink-muted"
                    />
                  </div>
                </details>
              ) : null}

              {message.contentMarkdown.trim() ? (
                <Markdown content={message.contentMarkdown} />
              ) : message.assets.length === 0 ? (
                <p className="text-xs italic text-ink-faint">(empty message)</p>
              ) : null}

              {message.assets.length > 0 ? (
                <div className="mt-3 grid gap-2 sm:grid-cols-2">
                  {message.assets.map((asset) => (
                    <MediaPreview key={asset.id} asset={asset} />
                  ))}
                </div>
              ) : null}
            </article>
          );
        })}
      </div>
    </div>
  );
}
