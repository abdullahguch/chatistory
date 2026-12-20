import { useCallback, useEffect, useRef, useState } from "react";
import { api, isTauriRuntime, type VaultSummary, type VaultValidation } from "../lib/tauri";

const LAST_VAULT_KEY = "chatistory.lastVaultPath";

export function useVault() {
  const [vault, setVault] = useState<VaultSummary | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [lastPath, setLastPath] = useState<string>(
    () => globalThis.localStorage?.getItem(LAST_VAULT_KEY) ?? "",
  );
  const autoOpenedRef = useRef(false);

  const rememberPath = useCallback((path: string) => {
    setLastPath(path);
    try {
      globalThis.localStorage?.setItem(LAST_VAULT_KEY, path);
    } catch {
      // Storage may be unavailable in hardened webviews; the vault still works.
    }
  }, []);

  const refresh = useCallback(async () => {
    if (!isTauriRuntime()) return;
    try {
      const status = await api.vaultStatus();
      setVault(status);
      setError(null);
      if (status === null && !autoOpenedRef.current) {
        autoOpenedRef.current = true;
        const saved = globalThis.localStorage?.getItem(LAST_VAULT_KEY)?.trim() ?? "";
        if (saved) {
          try {
            const reopened = await api.vaultOpen(saved);
            setVault(reopened);
          } catch {
            // Silently ignore if the remembered vault folder was moved or deleted.
          }
        }
      }
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const run = useCallback(
    async (operation: () => Promise<VaultSummary>) => {
      setBusy(true);
      setError(null);
      try {
        const summary = await operation();
        setVault(summary);
        rememberPath(summary.root);
        return summary;
      } catch (cause) {
        setError(cause instanceof Error ? cause.message : String(cause));
        return null;
      } finally {
        setBusy(false);
      }
    },
    [rememberPath],
  );

  const createVault = useCallback(
    (path: string) => run(() => api.vaultCreate(path)),
    [run],
  );

  const openVault = useCallback(
    (path: string) => run(() => api.vaultOpen(path)),
    [run],
  );

  const validateVault = useCallback(async (path: string): Promise<VaultValidation | null> => {
    setBusy(true);
    setError(null);
    try {
      return await api.vaultValidate(path);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
      return null;
    } finally {
      setBusy(false);
    }
  }, []);

  const closeVault = useCallback(async () => {
    setBusy(true);
    setError(null);
    try {
      await api.vaultClose();
      setVault(null);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setBusy(false);
    }
  }, []);

  return {
    vault,
    busy,
    error,
    lastPath,
    setLastPath: rememberPath,
    refresh,
    createVault,
    openVault,
    validateVault,
    closeVault,
  };
}
