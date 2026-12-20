import { useState, type ReactNode } from "react";
import { Check, Copy } from "lucide-react";
import { cn } from "../../lib/utils";

interface MarkdownProps {
  content: string;
  className?: string;
}

type Block =
  | { type: "code"; language: string; code: string }
  | { type: "heading"; level: number; text: string }
  | { type: "paragraph"; text: string }
  | { type: "quote"; text: string }
  | { type: "ul"; items: string[] }
  | { type: "ol"; items: string[] }
  | { type: "table"; headers: string[]; rows: string[][] }
  | { type: "hr" };

function splitTableCells(line: string): string[] {
  return line
    .trim()
    .replace(/^\|/, "")
    .replace(/\|$/, "")
    .split("|")
    .map((cell) => cell.trim());
}

const TABLE_SEPARATOR = /^\s*\|?(?:\s*:?-+:?\s*\|)+\s*:?-+:?\s*\|?\s*$/;

function parseBlocks(source: string): Block[] {
  const lines = source.replace(/\r\n?/g, "\n").split("\n");
  const blocks: Block[] = [];
  let index = 0;
  let paragraph: string[] = [];

  const flushParagraph = () => {
    if (paragraph.length > 0) {
      const text = paragraph.join("\n").trim();
      if (text) blocks.push({ type: "paragraph", text });
      paragraph = [];
    }
  };

  while (index < lines.length) {
    const line = lines[index];

    if (line.trimStart().startsWith("```")) {
      flushParagraph();
      const language =
        line
          .trim()
          .replace(/^`+/, "")
          .trim()
          .split(/\s+/)[0] ?? "";
      index += 1;
      const code: string[] = [];
      while (index < lines.length && !lines[index].trimStart().startsWith("```")) {
        code.push(lines[index]);
        index += 1;
      }
      if (index < lines.length) index += 1;
      blocks.push({ type: "code", language, code: code.join("\n") });
      continue;
    }

    if (!line.trim()) {
      flushParagraph();
      index += 1;
      continue;
    }

    const heading = line.match(/^(#{1,6})\s+(.*)$/);
    if (heading) {
      flushParagraph();
      blocks.push({
        type: "heading",
        level: heading[1].length,
        text: heading[2].trim(),
      });
      index += 1;
      continue;
    }

    if (/^\s*([-*_])(?:\s*\1){2,}\s*$/.test(line)) {
      flushParagraph();
      blocks.push({ type: "hr" });
      index += 1;
      continue;
    }

    if (/^\s*>/.test(line)) {
      flushParagraph();
      const quote: string[] = [];
      while (index < lines.length && /^\s*>/.test(lines[index])) {
        quote.push(lines[index].replace(/^\s*>\s?/, ""));
        index += 1;
      }
      blocks.push({ type: "quote", text: quote.join("\n") });
      continue;
    }

    const unordered = line.match(/^\s*[-*+]\s+(.*)$/);
    const ordered = line.match(/^\s*\d+[.)]\s+(.*)$/);
    if (unordered || ordered) {
      flushParagraph();
      const isOrdered = Boolean(ordered);
      const items: string[] = [];
      while (index < lines.length) {
        const current = lines[index];
        const match = isOrdered
          ? current.match(/^\s*\d+[.)]\s+(.*)$/)
          : current.match(/^\s*[-*+]\s+(.*)$/);
        if (match) {
          items.push(match[1]);
          index += 1;
        } else if (current.trim() && /^\s{2,}/.test(current) && items.length > 0) {
          items[items.length - 1] += `\n${current.trim()}`;
          index += 1;
        } else {
          break;
        }
      }
      blocks.push({ type: isOrdered ? "ol" : "ul", items });
      continue;
    }

    if (
      line.includes("|") &&
      index + 1 < lines.length &&
      TABLE_SEPARATOR.test(lines[index + 1])
    ) {
      flushParagraph();
      const headers = splitTableCells(line);
      index += 2;
      const rows: string[][] = [];
      while (index < lines.length && lines[index].trim() && lines[index].includes("|")) {
        rows.push(splitTableCells(lines[index]));
        index += 1;
      }
      blocks.push({ type: "table", headers, rows });
      continue;
    }

    paragraph.push(line);
    index += 1;
  }

  flushParagraph();
  return blocks;
}

function isSafeHref(url: string): boolean {
  return /^(https?:\/\/|mailto:)/i.test(url.trim());
}

function renderInline(text: string, keyPrefix: string): ReactNode[] {
  const nodes: ReactNode[] = [];
  let buffer = "";
  let index = 0;
  let key = 0;

  const pushText = (value: string) => {
    buffer += value;
  };
  const flush = () => {
    if (buffer) {
      nodes.push(<span key={`${keyPrefix}-t${key++}`}>{buffer}</span>);
      buffer = "";
    }
  };

  while (index < text.length) {
    const character = text[index];

    if (character === "\n") {
      flush();
      nodes.push(<br key={`${keyPrefix}-br${key++}`} />);
      index += 1;
      continue;
    }

    if (character === "`") {
      const end = text.indexOf("`", index + 1);
      if (end > index + 1) {
        flush();
        nodes.push(
          <code
            key={`${keyPrefix}-c${key++}`}
            className="rounded bg-white/10 px-1.5 py-0.5 font-mono text-[0.85em] text-accent-soft"
          >
            {text.slice(index + 1, end)}
          </code>,
        );
        index = end + 1;
        continue;
      }
    }

    if (text.startsWith("![", index)) {
      const close = text.indexOf("](", index + 2);
      const end = close >= 0 ? text.indexOf(")", close + 2) : -1;
      if (close >= 0 && end > close) {
        flush();
        const alt = text.slice(index + 2, close);
        const url = text.slice(close + 2, end).trim();
        nodes.push(
          <span
            key={`${keyPrefix}-img${key++}`}
            className="mx-0.5 inline-flex items-center gap-1 rounded bg-white/8 px-1.5 py-0.5 text-[0.85em] text-slate-300"
            title={url}
          >
            Image: {alt || "attachment"}
          </span>,
        );
        index = end + 1;
        continue;
      }
    }

    if (character === "[") {
      const close = text.indexOf("](", index + 1);
      const end = close >= 0 ? text.indexOf(")", close + 2) : -1;
      if (close >= 0 && end > close) {
        flush();
        const label = text.slice(index + 1, close);
        const url = text.slice(close + 2, end).trim();
        if (isSafeHref(url)) {
          nodes.push(
            <a
              key={`${keyPrefix}-a${key++}`}
              href={url}
              target="_blank"
              rel="noreferrer noopener"
              className="text-accent underline decoration-accent/40 underline-offset-2 hover:decoration-accent"
            >
              {renderInline(label, `${keyPrefix}-a${key}-`)}
            </a>,
          );
        } else {
          nodes.push(<span key={`${keyPrefix}-a${key++}`}>{label}</span>);
        }
        index = end + 1;
        continue;
      }
    }

    const strongMarker = text.startsWith("**", index)
      ? "**"
      : text.startsWith("__", index)
        ? "__"
        : null;
    if (strongMarker) {
      const end = text.indexOf(strongMarker, index + 2);
      if (end > index + 2) {
        flush();
        nodes.push(
          <strong key={`${keyPrefix}-b${key++}`} className="font-semibold text-slate-100">
            {renderInline(text.slice(index + 2, end), `${keyPrefix}-b${key}-`)}
          </strong>,
        );
        index = end + 2;
        continue;
      }
    }

    if (character === "*" || character === "_") {
      const isUnderscore = character === "_";
      const prevChar = index > 0 ? text[index - 1] : "";
      if (!isUnderscore || !/[A-Za-z0-9_]/.test(prevChar)) {
        const end = text.indexOf(character, index + 1);
        const nextChar = end >= 0 && end + 1 < text.length ? text[end + 1] : "";
        if (
          end > index + 1 &&
          !/\s/.test(text[index + 1]) &&
          (!isUnderscore || !/[A-Za-z0-9_]/.test(nextChar))
        ) {
          flush();
          nodes.push(
            <em key={`${keyPrefix}-i${key++}`} className="italic text-slate-200">
              {renderInline(text.slice(index + 1, end), `${keyPrefix}-i${key}-`)}
            </em>,
          );
          index = end + 1;
          continue;
        }
      }
    }

    if (text.startsWith("~~", index)) {
      const end = text.indexOf("~~", index + 2);
      if (end > index + 2) {
        flush();
        nodes.push(
          <span key={`${keyPrefix}-s${key++}`} className="line-through text-slate-500">
            {text.slice(index + 2, end)}
          </span>,
        );
        index = end + 2;
        continue;
      }
    }

    pushText(character);
    index += 1;
  }

  flush();
  return nodes;
}

function CodeBlock({ language, code }: { language: string; code: string }) {
  const [copied, setCopied] = useState(false);

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(code);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1600);
    } catch {
      setCopied(false);
    }
  };

  return (
    <div className="my-3 overflow-hidden rounded-xl border border-white/10 bg-[#070912]">
      <div className="flex items-center justify-between border-b border-white/8 px-3 py-1.5">
        <span className="font-mono text-[10px] uppercase tracking-wider text-slate-500">
          {language || "code"}
        </span>
        <button
          type="button"
          onClick={() => void copy()}
          className="inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[10px] text-slate-400 transition hover:bg-white/8 hover:text-slate-200"
        >
          {copied ? (
            <Check className="size-3 text-emerald-400" aria-hidden />
          ) : (
            <Copy className="size-3" aria-hidden />
          )}
          {copied ? "Copied" : "Copy"}
        </button>
      </div>
      <pre className="overflow-x-auto p-3 text-[12px] leading-relaxed text-slate-200">
        <code className={`language-${language || "text"}`}>{code}</code>
      </pre>
    </div>
  );
}

function Heading({ level, text, keyPrefix }: { level: number; text: string; keyPrefix: string }) {
  const children = renderInline(text, `${keyPrefix}-h`);
  const className =
    level === 1
      ? "mt-4 mb-2 text-lg font-semibold text-slate-100 first:mt-0"
      : level === 2
        ? "mt-4 mb-2 text-base font-semibold text-slate-100 first:mt-0"
        : level === 3
          ? "mt-3 mb-1.5 text-sm font-semibold text-slate-100 first:mt-0"
          : "mt-3 mb-1.5 text-xs font-semibold uppercase tracking-wide text-slate-200 first:mt-0";

  switch (level) {
    case 1:
      return <h1 className={className}>{children}</h1>;
    case 2:
      return <h2 className={className}>{children}</h2>;
    case 3:
      return <h3 className={className}>{children}</h3>;
    case 4:
      return <h4 className={className}>{children}</h4>;
    case 5:
      return <h5 className={className}>{children}</h5>;
    default:
      return <h6 className={className}>{children}</h6>;
  }
}

export function Markdown({ content, className }: MarkdownProps) {
  const blocks = parseBlocks(content);

  return (
    <div className={cn("text-sm leading-relaxed text-slate-200", className)}>
      {blocks.map((block, index) => {
        const key = `block-${index}`;
        switch (block.type) {
          case "code":
            return <CodeBlock key={key} language={block.language} code={block.code} />;
          case "heading":
            return <Heading key={key} level={block.level} text={block.text} keyPrefix={key} />;
          case "hr":
            return <hr key={key} className="my-4 border-white/10" />;
          case "quote":
            return (
              <blockquote
                key={key}
                className="my-2 border-l-2 border-accent/50 pl-3 text-slate-300 italic"
              >
                {renderInline(block.text, key)}
              </blockquote>
            );
          case "ul":
            return (
              <ul key={key} className="my-2 list-disc space-y-1 pl-5 marker:text-slate-500">
                {block.items.map((item, itemIndex) => (
                  <li key={`${key}-${itemIndex}`}>{renderInline(item, `${key}-${itemIndex}`)}</li>
                ))}
              </ul>
            );
          case "ol":
            return (
              <ol key={key} className="my-2 list-decimal space-y-1 pl-5 marker:text-slate-500">
                {block.items.map((item, itemIndex) => (
                  <li key={`${key}-${itemIndex}`}>{renderInline(item, `${key}-${itemIndex}`)}</li>
                ))}
              </ol>
            );
          case "table":
            return (
              <div key={key} className="my-3 overflow-x-auto rounded-xl border border-white/10">
                <table className="w-full border-collapse text-left text-xs">
                  <thead className="bg-white/[0.05] text-slate-200">
                    <tr>
                      {block.headers.map((header, cellIndex) => (
                        <th
                          key={`${key}-h-${cellIndex}`}
                          className="border-b border-white/10 px-3 py-2 font-semibold"
                        >
                          {renderInline(header, `${key}-h-${cellIndex}`)}
                        </th>
                      ))}
                    </tr>
                  </thead>
                  <tbody>
                    {block.rows.map((row, rowIndex) => (
                      <tr
                        key={`${key}-r-${rowIndex}`}
                        className="border-b border-white/6 last:border-b-0 odd:bg-white/[0.015]"
                      >
                        {block.headers.map((_, cellIndex) => (
                          <td
                            key={`${key}-r-${rowIndex}-c-${cellIndex}`}
                            className="px-3 py-1.5 text-slate-300"
                          >
                            {renderInline(row[cellIndex] ?? "", `${key}-r-${rowIndex}-c-${cellIndex}`)}
                          </td>
                        ))}
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            );
          default:
            return (
              <p key={key} className="my-2 whitespace-pre-wrap break-words first:mt-0 last:mb-0">
                {renderInline(block.text, key)}
              </p>
            );
        }
      })}
    </div>
  );
}
