PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    applied_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS conversations (
    id TEXT PRIMARY KEY,                      -- Internal UUIDv7
    platform TEXT NOT NULL,                   -- 'chatgpt' | 'claude' | 'gemini' | 'grok' | 'deepseek' | 'mistral' | 'qwen' | 'kimi' | 'zai' | 'poe' | 'meta_ai' | 'copilot' | 'perplexity' | 'pi' | 'character_ai' | 'you_com' | 'opencode' | 'claude_code' | 'codex' | 'aider' | 'continue_dev' | 'cline' | 'roo_code' | 'kilo_code' | 'lm_studio' | 'open_webui' | 'anythingllm' | 'cherry_studio' | 'jan' | 'chatbox' | 'cursor' | 'local_llm'
    source_type TEXT NOT NULL,                -- 'web_extension' | 'desktop_watcher' | 'bulk_import' | 'local_api'
    external_id TEXT NOT NULL,                -- Provider's native conversation/session ID
    title TEXT NOT NULL DEFAULT 'Untitled',
    model_slug TEXT,                          -- e.g., 'gpt-4o', 'claude-3-7-sonnet', 'gemini-2.5-pro', 'grok-3'
    workspace_path TEXT,                      -- Project path for CLI/IDE coding agents
    created_at INTEGER NOT NULL,              -- Unix epoch milliseconds
    updated_at INTEGER NOT NULL,              -- Unix epoch milliseconds
    archived_at INTEGER,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    UNIQUE(platform, external_id)
);

CREATE TABLE IF NOT EXISTS messages (
    id TEXT PRIMARY KEY,                      -- Internal UUIDv7
    conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    external_message_id TEXT NOT NULL,        -- Provider's native message/node ID
    parent_message_id TEXT,                   -- Nullable; points to parent internal id for branching trees
    role TEXT NOT NULL,                       -- 'system' | 'user' | 'assistant' | 'tool'
    content_markdown TEXT NOT NULL DEFAULT '',
    thinking_markdown TEXT,                   -- CoT / Reasoning trace if available
    model_slug TEXT,
    created_at INTEGER NOT NULL,
    raw_payload_json TEXT,
    UNIQUE(conversation_id, external_message_id)
);

CREATE TABLE IF NOT EXISTS assets (
    id TEXT PRIMARY KEY,                      -- Internal UUIDv7
    conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    message_id TEXT REFERENCES messages(id) ON DELETE SET NULL,
    asset_type TEXT NOT NULL,                 -- 'image' | 'audio' | 'video' | 'document' | 'code_artifact'
    mime_type TEXT NOT NULL,
    original_filename TEXT,
    relative_path TEXT NOT NULL,              -- Portable relative path: 'assets/gemini/conv_1/hash_img.png'
    source_url TEXT,
    sha256 TEXT NOT NULL,
    byte_size INTEGER NOT NULL,
    download_status TEXT NOT NULL DEFAULT 'completed', -- 'pending' | 'completed' | 'failed'
    created_at INTEGER NOT NULL
);

-- Full-Text Search Index (FTS5)
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
    message_id UNINDEXED,
    conversation_id UNINDEXED,
    title,
    content_markdown,
    tokenize = 'unicode61 remove_diacritics 2'
);

-- Keep FTS5 automatically synced with messages & conversation titles (rowid-keyed)
CREATE TRIGGER IF NOT EXISTS trg_messages_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts(rowid, message_id, conversation_id, title, content_markdown)
    SELECT NEW.rowid, NEW.id, NEW.conversation_id, COALESCE(c.title, ''), NEW.content_markdown
    FROM conversations c WHERE c.id = NEW.conversation_id;
END;

CREATE TRIGGER IF NOT EXISTS trg_messages_au AFTER UPDATE OF content_markdown ON messages BEGIN
    UPDATE messages_fts
    SET content_markdown = NEW.content_markdown
    WHERE rowid = NEW.rowid;
END;

CREATE TRIGGER IF NOT EXISTS trg_messages_ad AFTER DELETE ON messages BEGIN
    DELETE FROM messages_fts WHERE rowid = OLD.rowid;
END;

CREATE TRIGGER IF NOT EXISTS trg_conversations_au_title AFTER UPDATE OF title ON conversations BEGIN
    UPDATE messages_fts
    SET title = NEW.title
    WHERE rowid IN (SELECT rowid FROM messages WHERE conversation_id = NEW.id);
END;

CREATE INDEX IF NOT EXISTS idx_conversations_updated ON conversations(updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_conversations_platform ON conversations(platform, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_messages_conv ON messages(conversation_id, created_at ASC);
CREATE INDEX IF NOT EXISTS idx_messages_parent ON messages(parent_message_id);
CREATE INDEX IF NOT EXISTS idx_assets_conv ON assets(conversation_id);
CREATE INDEX IF NOT EXISTS idx_assets_sha256 ON assets(sha256);
CREATE INDEX IF NOT EXISTS idx_assets_conv_sha256 ON assets(conversation_id, sha256);
CREATE INDEX IF NOT EXISTS idx_assets_message ON assets(message_id);