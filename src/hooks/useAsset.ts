import { useEffect, useState } from "react";
import { api } from "../lib/tauri";

interface AssetBlobState {
  url: string | null;
  blob: Blob | null;
  loading: boolean;
  error: string | null;
}

/** Load a vault-relative asset via the validated `read_asset` IPC command and
 * expose it as an object URL that is revoked when the path changes or unmounts. */
export function useAssetBlob(
  relativePath: string | null,
  mimeType: string,
  enabled = true,
): AssetBlobState {
  const [state, setState] = useState<AssetBlobState>({
    url: null,
    blob: null,
    loading: false,
    error: null,
  });

  useEffect(() => {
    if (!relativePath || !enabled) {
      setState({ url: null, blob: null, loading: false, error: null });
      return;
    }

    let cancelled = false;
    let objectUrl: string | null = null;
    setState({ url: null, blob: null, loading: true, error: null });

    api
      .readAsset(relativePath)
      .then((raw) => {
        if (cancelled) return;
        const bytes = raw instanceof ArrayBuffer ? raw : new Uint8Array(raw as unknown as ArrayLike<number>);
        const blob = new Blob([bytes], { type: mimeType || "application/octet-stream" });
        objectUrl = URL.createObjectURL(blob);
        setState({ url: objectUrl, blob, loading: false, error: null });
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        setState({
          url: null,
          blob: null,
          loading: false,
          error: cause instanceof Error ? cause.message : String(cause),
        });
      });

    return () => {
      cancelled = true;
      if (objectUrl) URL.revokeObjectURL(objectUrl);
    };
  }, [relativePath, mimeType, enabled]);

  return state;
}
