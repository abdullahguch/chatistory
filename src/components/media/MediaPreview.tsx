import { useEffect, useState } from "react";
import {
  AlertTriangle,
  Download,
  FileText,
  Image as ImageIcon,
  Loader2,
  Music4,
  Video,
  X,
} from "lucide-react";
import type { AssetView } from "../../lib/tauri";
import { useAssetBlob } from "../../hooks/useAsset";
import { formatBytes } from "../../lib/format";

interface MediaPreviewProps {
  asset: AssetView;
}

const KIND_ICONS = {
  image: ImageIcon,
  audio: Music4,
  video: Video,
  document: FileText,
  code_artifact: FileText,
} as const;

function isTextLike(asset: AssetView): boolean {
  const mime = asset.mimeType.toLowerCase();
  return (
    asset.assetType === "code_artifact" ||
    mime.startsWith("text/") ||
    mime === "application/json" ||
    mime === "application/xml" ||
    mime === "application/javascript"
  );
}

function formatLabel(asset: AssetView): string {
  if (asset.originalFilename) return asset.originalFilename;
  const base = asset.relativePath.split("/").pop() ?? asset.id;
  return `${asset.assetType.replace("_", " ")} · ${base.slice(0, 12)}`;
}

function useTextPreview(blob: Blob | null, enabled: boolean): string | null {
  const [text, setText] = useState<string | null>(null);

  useEffect(() => {
    if (!blob || !enabled) {
      setText(null);
      return;
    }
    let cancelled = false;
    blob
      .text()
      .then((value) => {
        if (cancelled) return;
        const capped = value.length > 50_000 ? `${value.slice(0, 50_000)}\n\n… preview truncated` : value;
        setText(capped);
      })
      .catch(() => {
        if (!cancelled) setText(null);
      });
    return () => {
      cancelled = true;
    };
  }, [blob, enabled]);

  return text;
}

export function MediaPreview({ asset }: MediaPreviewProps) {
  const [lightboxOpen, setLightboxOpen] = useState(false);
  const kind = (
    asset.assetType === "image" ||
    asset.assetType === "audio" ||
    asset.assetType === "video" ||
    asset.assetType === "document" ||
    asset.assetType === "code_artifact"
      ? asset.assetType
      : asset.mimeType.startsWith("image/")
        ? "image"
        : asset.mimeType.startsWith("audio/")
          ? "audio"
          : asset.mimeType.startsWith("video/")
            ? "video"
            : "document"
  ) as keyof typeof KIND_ICONS;
  const Icon = KIND_ICONS[kind];
  const { url, blob, loading, error } = useAssetBlob(asset.relativePath, asset.mimeType);
  const label = formatLabel(asset);
  const showText = isTextLike(asset);
  const textPreview = useTextPreview(blob, showText);

  useEffect(() => {
    if (!lightboxOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setLightboxOpen(false);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [lightboxOpen]);

  if (error) {
    return (
      <div className="flex items-start gap-2 rounded-xl border border-rose-500/20 bg-rose-500/5 px-3 py-2 text-xs text-rose-200">
        <AlertTriangle className="mt-0.5 size-3.5 shrink-0" aria-hidden />
        <div className="min-w-0">
          <p className="truncate font-medium">{label}</p>
          <p className="mt-0.5 text-[11px] text-rose-200/80">{error}</p>
        </div>
      </div>
    );
  }

  if (loading) {
    return (
      <div className="flex items-center gap-2 rounded-xl border border-white/8 bg-black/20 px-3 py-2.5 text-xs text-slate-400">
        <Loader2 className="size-3.5 animate-spin" aria-hidden />
        <Icon className="size-3.5 text-accent" aria-hidden />
        Loading {label}…
      </div>
    );
  }

  if (!url) return null;

  if (kind === "image") {
    return (
      <>
        <button
          type="button"
          onClick={() => setLightboxOpen(true)}
          className="group block max-w-full overflow-hidden rounded-xl border border-white/10 bg-black/25 text-left transition hover:border-accent/40"
          title="Open image preview"
        >
          <img
            src={url}
            alt={label}
            className="max-h-80 max-w-full object-contain"
            loading="lazy"
          />
          <span className="flex items-center justify-between gap-2 px-2.5 py-1.5 text-[10px] text-slate-400">
            <span className="truncate">{label}</span>
            <span className="shrink-0">{formatBytes(asset.byteSize)}</span>
          </span>
        </button>

        {lightboxOpen ? (
          <div
            className="fixed inset-0 z-50 flex items-center justify-center bg-black/85 p-6 backdrop-blur-sm"
            role="dialog"
            aria-modal="true"
            aria-label={`Image preview: ${label}`}
            onClick={() => setLightboxOpen(false)}
          >
            <div
              className="relative flex max-h-full max-w-full flex-col items-center gap-3"
              onClick={(event) => event.stopPropagation()}
            >
              <img
                src={url}
                alt={label}
                className="max-h-[82vh] max-w-[88vw] rounded-xl border border-white/10 object-contain shadow-2xl"
              />
              <div className="flex items-center gap-3 text-xs text-slate-300">
                <span className="max-w-[50vw] truncate">{label}</span>
                <span className="text-slate-500">{formatBytes(asset.byteSize)}</span>
              </div>
              <button
                type="button"
                onClick={() => setLightboxOpen(false)}
                className="absolute -right-3 -top-3 grid size-8 place-items-center rounded-full border border-white/15 bg-vault-900 text-slate-200 shadow-lg transition hover:bg-vault-700"
                aria-label="Close image preview"
              >
                <X className="size-4" aria-hidden />
              </button>
            </div>
          </div>
        ) : null}
      </>
    );
  }

  if (kind === "audio") {
    return (
      <div className="rounded-xl border border-white/8 bg-black/20 px-3 py-2.5">
        <div className="flex items-center gap-2 text-xs text-slate-300">
          <Icon className="size-4 text-accent" aria-hidden />
          <span className="truncate">{label}</span>
          <span className="ml-auto shrink-0 text-[10px] text-slate-500">
            {formatBytes(asset.byteSize)}
          </span>
        </div>
        <audio controls src={url} className="mt-2 w-full" preload="metadata" />
      </div>
    );
  }

  if (kind === "video") {
    return (
      <div className="max-w-xl overflow-hidden rounded-xl border border-white/8 bg-black/25">
        <video controls src={url} className="max-h-96 w-full bg-black" preload="metadata" />
        <div className="flex items-center gap-2 px-3 py-2 text-[11px] text-slate-400">
          <Icon className="size-3.5 text-accent" aria-hidden />
          <span className="truncate">{label}</span>
          <span className="ml-auto shrink-0">{formatBytes(asset.byteSize)}</span>
        </div>
      </div>
    );
  }

  if (asset.mimeType.toLowerCase() === "application/pdf") {
    return (
      <div className="overflow-hidden rounded-xl border border-white/8 bg-black/20">
        <div className="flex items-center gap-2 border-b border-white/8 px-3 py-2 text-xs text-slate-300">
          <Icon className="size-3.5 text-accent" aria-hidden />
          <span className="truncate">{label}</span>
          <span className="ml-auto shrink-0 text-[10px] text-slate-500">
            {formatBytes(asset.byteSize)}
          </span>
        </div>
        <iframe src={url} title={label} className="h-96 w-full bg-white" />
      </div>
    );
  }

  if (showText && textPreview !== null) {
    return (
      <div className="overflow-hidden rounded-xl border border-white/8 bg-black/25">
        <div className="flex items-center gap-2 border-b border-white/8 px-3 py-2 text-xs text-slate-300">
          <Icon className="size-3.5 text-accent" aria-hidden />
          <span className="truncate">{label}</span>
          <span className="ml-auto shrink-0 text-[10px] text-slate-500">
            {formatBytes(asset.byteSize)}
          </span>
        </div>
        <pre className="max-h-80 overflow-auto whitespace-pre-wrap break-words p-3 font-mono text-[11px] leading-relaxed text-slate-200">
          {textPreview}
        </pre>
      </div>
    );
  }

  return (
    <a
      href={url}
      download={asset.originalFilename ?? undefined}
      className="flex items-center gap-2.5 rounded-xl border border-white/8 bg-black/20 px-3 py-2.5 text-xs text-slate-200 transition hover:border-accent/40"
    >
      <Icon className="size-4 shrink-0 text-accent" aria-hidden />
      <div className="min-w-0 flex-1">
        <p className="truncate">{label}</p>
        <p className="mt-0.5 text-[10px] text-slate-500">
          {asset.mimeType} · {formatBytes(asset.byteSize)}
        </p>
      </div>
      <Download className="size-3.5 shrink-0 text-slate-400" aria-hidden />
    </a>
  );
}
