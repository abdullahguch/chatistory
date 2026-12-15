# AGENTS.md — Chatistory AI (Local-First Unified AI Chat & Media Archive)

## 1. Mission & Core Product Principles
Build a **100% local-first, privacy-preserving cross-platform desktop application** (macOS `.dmg`, Windows `.msi/.exe`, Linux `.AppImage/.deb`) that continuously captures, indexes, and unifies a user's entire AI conversation history—including text, branching regenerations, code artifacts, images, audio, and attached files—across web interfaces and standalone desktop/CLI tools into a single portable local vault.

### Non-Negotiable Architectural Rules
1. **Zero Cloud Telemetry / Zero External Sync:** No user conversation, token, or metadata shall ever be transmitted to any external server. All network listeners must bind strictly to `127.0.0.1` (loopback only).
2. **Self-Contained Portable Vault:** All persistent data must reside inside a single user-selectable directory (the **Vault**), allowing effortless backup, cloud-drive placement, or migration to another computer via simple folder copy or built-in `.aivault` archive export/merge.
3. **Ephemeral Media Preservation:** Signed/temporary URLs from AI providers (e.g., DALL-E, Imagen, Grok media, uploaded user attachments) expire quickly. Every ingested media asset must be downloaded immediately upon capture and stored locally inside the vault's `assets/` directory with relative path references in SQLite.
4. **Adapter Isolation:** Every AI platform (ChatGPT, Claude, Gemini, Grok, OpenCode, Claude Code, Cursor, etc.) must be implemented as an isolated ingestion adapter normalizing platform-specific payloads into a single canonical schema. A breaking change in one provider's format must never crash the core ingestion pipeline or affect other adapters.
5. **Tree-Aware Conversation Model:** AI chats are Directed Acyclic Graphs (DAGs) due to message edits and response regenerations. Never flatten conversations into simple linear arrays; preserve `parent_message_id` relationships.

---

## 2. Technology Stack & Repository Layout

### Tech Stack
- **Desktop Shell & Backend Core:** Tauri v2 (Rust)
- **Local Database:** Embedded SQLite (`rusqlite` with `bundled` + `fts5` features) in WAL mode with clean checkpointing on vault export/close
- **Local HTTP Ingest Bridge:** `axum` (Rust) bound strictly to `127.0.0.1` with a locally generated bearer token for browser extension & local tool ingestion
- **File System Watchers:** `notify` crate (Rust) for local CLI/desktop tools (OpenCode, Claude Code, Cursor, etc.)
- **Frontend UI:** React 19 + TypeScript + Vite + Tailwind CSS + shadcn/ui + Lucide Icons
- **Browser Bridge Extension:** Chrome/Brave/Edge/Arc Extension (Manifest V3, TypeScript) in `/extension`
- **Shared Contracts:** JSON Schema / TypeScript interfaces in `/packages/shared` mirrored by Rust `serde` structs

### Monorepo Directory Structure
```text
/
├── AGENTS.md
├── package.json                  # Workspace scripts
├── packages/
│   └── shared/                   # Canonical payload types, schema version constants
│       └── src/
│           └── ingest-contract.ts
├── src/                          # Tauri Frontend (React + TypeScript + Tailwind)
│   ├── components/
│   │   ├── layout/               # Sidebar, Platform filters, Vault switcher
│   │   ├── chat/                 # Tree-aware message thread, branch switcher, markdown/code renderer
│   │   ├── media/                # Image lightbox, audio player, PDF/file previewer
│   │   └── vault/                # Export/Import/Merge modals, Adapter status dashboard
│   ├── hooks/
│   ├── lib/                      # Tauri IPC invoke wrappers
│   └── pages/
├── src-tauri/                    # Tauri v2 Rust Backend
│   ├── Cargo.toml
│   ├── tauri.conf.json
│   └── src/
│       ├── main.rs
│       ├── lib.rs
│       ├── vault/                # Vault initialization, migration, .aivault zip export, deterministic merge
│       ├── db/                   # SQLite connection pool, migrations, FTS5 search queries
│       ├── ingest/               # Canonical ingestion pipeline, deduplication, asset downloader
│       ├── server/               # Localhost 127.0.0.1 HTTP API for extension & external hooks
│       └── watchers/             # Native OS file watchers for OpenCode, Claude Code, Cursor, etc.
└── extension/                    # Manifest V3 Browser Extension (TypeScript)
    ├── manifest.json
    ├── src/
    │   ├── background.ts         # Service worker forwarding captured payloads to 127.0.0.1
    │   ├── content/              # Platform-specific network/DOM interceptors
    │   │   ├── chatgpt.ts
    │   │   ├── claude.ts
    │   │   ├── gemini.ts
    │   │   └── grok.ts
    │   └── popup/                # Connection status, local port & auth token config
    └── package.json