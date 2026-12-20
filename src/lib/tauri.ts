import { invoke } from "@tauri-apps/api/core";
import type { IngestConversationPayload } from "@chatistory/shared";

export interface VaultSummary {
  root: string;
  vaultId: string;
  formatVersion: number;
  schemaVersion: number;
  createdAt: number;
  updatedAt: number;
  conversations: number;
  messages: number;
  assets: number;
}

export interface VaultValidation {
  valid: boolean;
  root: string;
  errors: string[];
  warnings: string[];
  meta: VaultMeta | null;
  schemaVersion: number | null;
}

export interface VaultMeta {
  vaultId: string;
  formatVersion: number;
  schemaVersion: number;
  createdAt: number;
  updatedAt: number;
  appVersion: string;
}

export interface SearchHit {
  messageId: string;
  conversationId: string;
  conversationTitle: string;
  platform: string;
  role: string;
  snippet: string;
  rank: number;
  createdAt: number;
}

export interface ConversationSummary {
  id: string;
  platform: string;
  sourceType: string;
  externalId: string;
  title: string;
  modelSlug: string | null;
  updatedAt: number;
  messageCount: number;
}

export interface IngestOutcome {
  conversationId: string;
  createdConversation: boolean;
  insertedMessages: number;
  updatedMessages: number;
  unchangedMessages: number;
  pendingAssets: number;
  unresolvedParents: number;
}

export interface AssetReport {
  stored: number;
  deduplicated: number;
  failed: number;
  errors: string[];
}

export interface IngestResponse {
  ingest: IngestOutcome;
  assets: AssetReport;
}

export interface IngestServerStatus {
  running: boolean;
  address: string | null;
  baseUrl: string | null;
  token: string | null;
  error: string | null;
}

export interface WatcherStatus {
  adapter: string;
  root: string | null;
  running: boolean;
  filesProcessed: number;
  conversationsIngested: number;
  messagesIngested: number;
  lastEventAt: number | null;
  lastError: string | null;
}

export interface WatcherStatusReport {
  watchers: WatcherStatus[];
  error: string | null;
}

export interface ImportReport {
  platform: string;
  sourcePath: string;
  conversationsSeen: number;
  conversationsImported: number;
  createdConversations: number;
  messagesInserted: number;
  messagesUpdated: number;
  messagesUnchanged: number;
  assetsStored: number;
  assetsDeduplicated: number;
  pendingAssets: number;
  skipped: number;
  errors: string[];
}

export interface AssetView {
  id: string;
  assetType: string;
  mimeType: string;
  originalFilename: string | null;
  relativePath: string;
  sourceUrl: string | null;
  sha256: string;
  byteSize: number;
  downloadStatus: string;
  createdAt: number;
}

export interface MessageView {
  id: string;
  externalMessageId: string;
  parentMessageId: string | null;
  role: string;
  contentMarkdown: string;
  thinkingMarkdown: string | null;
  modelSlug: string | null;
  createdAt: number;
  rawPayloadJson: string | null;
  assets: AssetView[];
}

export interface ConversationDetail {
  id: string;
  platform: string;
  sourceType: string;
  externalId: string;
  title: string;
  modelSlug: string | null;
  workspacePath: string | null;
  createdAt: number;
  updatedAt: number;
  archivedAt: number | null;
  metadata: Record<string, unknown>;
  messages: MessageView[];
}

export interface ArchiveReport {
  path: string;
  conversations: number;
  messages: number;
  assets: number;
  bytes: number;
}

export interface MergeReport {
  sourcePath: string;
  sourceKind: string;
  sourceVaultId: string | null;
  conversationsSeen: number;
  conversationsAdded: number;
  conversationsUpdated: number;
  messagesAdded: number;
  messagesUpdated: number;
  assetsAdded: number;
  assetsDeduplicated: number;
  skipped: number;
  warnings: string[];
}

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && window.__TAURI_INTERNALS__ !== undefined;
}

async function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  if (!isTauriRuntime()) {
    throw new Error(
      "The Chatistory backend is only available inside the desktop app. Run `npm run tauri:dev`.",
    );
  }
  return invoke<T>(command, args);
}

export const api = {
  vaultStatus: () => call<VaultSummary | null>("vault_status"),
  vaultCreate: (path: string) => call<VaultSummary>("vault_create", { path }),
  vaultOpen: (path: string) => call<VaultSummary>("vault_open", { path }),
  vaultClose: () => call<void>("vault_close"),
  vaultValidate: (path: string) => call<VaultValidation>("vault_validate", { path }),
  searchMessages: (
    query: string,
    options: {
      limit?: number;
      offset?: number;
      platform?: string | null;
      conversationId?: string | null;
    } = {},
  ) =>
    call<SearchHit[]>("search_messages", {
      query,
      limit: options.limit ?? 50,
      offset: options.offset ?? 0,
      platform: options.platform ?? null,
      conversationId: options.conversationId ?? null,
    }),
  listConversations: (limit = 50, offset = 0, platform: string | null = null) =>
    call<ConversationSummary[]>("list_conversations", { limit, offset, platform }),
  getConversation: (conversationId: string) =>
    call<ConversationDetail>("get_conversation", { conversationId }),
  readAsset: (relativePath: string) => {
    if (!isTauriRuntime()) {
      return Promise.reject(new Error("Asset preview requires the desktop app."));
    }
    return invoke<ArrayBuffer>("read_asset", { relativePath });
  },
  ingestConversation: (payload: IngestConversationPayload) =>
    call<IngestOutcome>("ingest_conversation", { payload }),
  ingestServerStatus: () => call<IngestServerStatus>("ingest_server_status"),
  watcherStatus: () => call<WatcherStatusReport>("watcher_status"),
  bulkImport: (platform: string, path: string) =>
    call<ImportReport>("bulk_import", { platform, path }),
  exportAivault: (destination: string) =>
    call<ArchiveReport>("export_aivault", { destination }),
  mergeAivault: (source: string) =>
    call<MergeReport>("merge_aivault", { source }),
};
