//! Aider chat history importer (`*.aider.chat.history.md`).
//!
//! Aider appends one Markdown transcript per repository:
//!
//! ```text
//! # aider chat started at 2025-01-02 10:00:00
//!
//! > Add a date parser
//!
//! #### Sure, here is a parser...
//! ```
//!
//! User prompts are `> ` prefixed blocks, assistant answers start at a `#### `
//! heading. Aider stores local wall-clock time without a zone, so the header
//! timestamp is interpreted as UTC (accurate to the user's offset).
//!
//! Histories live next to the code they describe, so there is no bounded
//! directory to watch: this is a bulk importer that accepts a single file or a
//! folder tree and finds `*.aider.chat.history.md` files inside it.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use walkdir::WalkDir;

use crate::error::{ChatistoryError, Result};
use crate::ingest::{IngestConversationPayload, IngestMessage, MessageRole, Platform, SourceType};
use crate::util::{now_millis, parse_rfc3339_millis, sha256_hex, truncate_title};
use crate::vault::Vault;

use super::{ingest_payload, ImportReport};

const HISTORY_SUFFIX: &str = ".aider.chat.history.md";
const MAX_FILE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_SCAN_DEPTH: usize = 6;

pub fn import(path: &Path, vault: &Vault) -> Result<ImportReport> {
    let files = collect_files(path)?;
    let mut report = ImportReport::new(Platform::Aider, path);

    for file in files {
        report.conversations_seen += 1;
        match build_payload(&file) {
            Ok(Some(payload)) => {
                if let Err(error) = ingest_payload(vault, &payload, &[], &mut report) {
                    report.skipped += 1;
                    report.record_error(format!("{}: {error}", file.display()));
                }
            }
            Ok(None) => report.skipped += 1,
            Err(error) => {
                report.skipped += 1;
                report.record_error(format!("{}: {error}", file.display()));
            }
        }
    }

    if report.conversations_seen == 0 {
        return Err(ChatistoryError::NotFound(format!(
            "no {HISTORY_SUFFIX} files inside {}",
            path.display()
        )));
    }

    Ok(report)
}

fn collect_files(path: &Path) -> Result<Vec<PathBuf>> {
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    if !path.is_dir() {
        return Err(ChatistoryError::NotFound(path.display().to_string()));
    }

    let mut files: Vec<PathBuf> = WalkDir::new(path)
        .min_depth(1)
        .max_depth(MAX_SCAN_DEPTH)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .filter(|entry| is_history(entry.path()))
        .map(|entry| entry.path().to_path_buf())
        .collect();
    files.sort();
    Ok(files)
}

fn is_history(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(HISTORY_SUFFIX))
}

/// Normalize one Aider history file into the canonical payload.
pub fn build_payload(path: &Path) -> Result<Option<IngestConversationPayload>> {
    let metadata = fs::metadata(path).map_err(|error| ChatistoryError::io(path, error))?;
    if metadata.len() > MAX_FILE_BYTES {
        return Err(ChatistoryError::InvalidPayload(format!(
            "{} is {} bytes, above the {} byte limit",
            path.display(),
            metadata.len(),
            MAX_FILE_BYTES
        )));
    }
    let contents = fs::read_to_string(path).map_err(|error| ChatistoryError::io(path, error))?;

    let parsed = parse_history(&contents);
    if parsed.messages.is_empty() {
        return Ok(None);
    }

    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or_else(now_millis);
    let created_at = parsed.created_at.unwrap_or(modified);
    let updated_at = modified.max(created_at);

    let project = project_name(path);
    // Hash the repository path, not just the folder name: two unrelated checkouts
    // named `app` must not merge into one conversation.
    let identity = path
        .parent()
        .map(|parent| parent.display().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| path.display().to_string());
    let external_id = format!("aider-{}", &sha256_hex(identity.as_bytes())[..12]);

    let mut messages = Vec::with_capacity(parsed.messages.len());
    let mut previous: Option<String> = None;
    for (index, (role, text)) in parsed.messages.into_iter().enumerate() {
        let id = format!("{external_id}:msg-{index}");
        messages.push(IngestMessage {
            external_message_id: id.clone(),
            external_parent_id: previous.clone(),
            role,
            content_markdown: text,
            thinking_markdown: None,
            model_slug: None,
            created_at,
            assets: Vec::new(),
            raw_payload_json: None,
        });
        previous = Some(id);
    }

    let title = messages
        .iter()
        .find(|message| {
            message.role == MessageRole::User && !message.content_markdown.trim().is_empty()
        })
        .map(|message| truncate_title(&message.content_markdown, 80))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| format!("Aider chat · {project}"));

    let mut payload_metadata = Map::new();
    payload_metadata.insert("origin".to_string(), Value::String("aider".to_string()));
    payload_metadata.insert("project".to_string(), Value::String(project.clone()));
    if let Some(file_name) = path.file_name().and_then(|name| name.to_str()) {
        payload_metadata.insert(
            "history_file".to_string(),
            Value::String(file_name.to_string()),
        );
    }

    Ok(Some(IngestConversationPayload {
        schema_version: 1,
        platform: Platform::Aider,
        source_type: SourceType::BulkImport,
        external_id,
        title,
        model_slug: None,
        workspace_path: path
            .parent()
            .map(|parent| parent.display().to_string())
            .filter(|value| !value.is_empty()),
        created_at,
        updated_at,
        metadata: payload_metadata,
        messages,
        replace_messages: false,
    }))
}

/// Human-readable project identity: the closest meaningful folder name plus the
/// history file name. Stored in metadata only; the external id hashes the full
/// repository path.
fn project_name(path: &Path) -> String {
    let parent = path
        .parent()
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())
        .unwrap_or("project");
    let file = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(HISTORY_SUFFIX);
    format!("{parent}/{file}")
}

struct ParsedHistory {
    created_at: Option<i64>,
    messages: Vec<(MessageRole, String)>,
}

fn parse_history(contents: &str) -> ParsedHistory {
    let mut created_at: Option<i64> = None;
    let mut messages: Vec<(MessageRole, String)> = Vec::new();
    let mut role: Option<MessageRole> = None;
    let mut buffer: Vec<String> = Vec::new();
    let mut in_fence = false;
    let mut previous_line_blank = true;

    let lines: Vec<&str> = contents.lines().collect();
    let mut index = 0usize;

    while index < lines.len() {
        let line = lines[index];
        let trimmed = line.trim_end();
        let starts_message = trimmed.is_empty();

        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            buffer.push(line.to_string());
            previous_line_blank = false;
            index += 1;
            continue;
        }

        if !in_fence {
            if let Some(rest) = trimmed.strip_prefix("# aider chat started at") {
                if created_at.is_none() {
                    created_at = parse_aider_timestamp(rest.trim());
                }
                previous_line_blank = true;
                index += 1;
                continue;
            }

            // Real Aider `.aider.chat.history.md` marks User prompts with `#### `.
            if let Some(rest) = trimmed.strip_prefix("####") {
                let rest = rest.trim_start();
                flush(&mut messages, role, &mut buffer);
                role = Some(MessageRole::User);
                if !rest.is_empty() {
                    buffer.push(rest.to_string());
                }
                previous_line_blank = false;
                index += 1;
                continue;
            }

            // Aider prefixes CLI/tool status lines with `> ` at paragraph boundaries.
            // Inside an assistant message, a blockquote is kept as part of the answer.
            if let Some(rest) = trimmed.strip_prefix('>') {
                let rest = rest.strip_prefix(' ').unwrap_or(rest);
                if role == Some(MessageRole::Tool) {
                    buffer.push(rest.to_string());
                    previous_line_blank = false;
                    index += 1;
                    continue;
                }
                let is_cli_banner = rest.trim().starts_with("Tokens:")
                    || rest.trim().starts_with("Applied edit to ")
                    || rest.trim().starts_with("Added ")
                    || rest.trim().starts_with("Removed ")
                    || rest.trim().starts_with("Commit ")
                    || rest.trim().starts_with("Aider v")
                    || rest.trim().starts_with("Model:")
                    || rest.trim().starts_with("Git repo:")
                    || rest.trim().starts_with("Repo-map:")
                    || (role.is_none() && previous_line_blank);
                if is_cli_banner && !rest.trim().is_empty() {
                    flush(&mut messages, role, &mut buffer);
                    role = Some(MessageRole::Tool);
                    buffer.push(rest.to_string());
                } else if role == Some(MessageRole::Assistant) {
                    buffer.push(line.to_string());
                } else if role == Some(MessageRole::User) && previous_line_blank {
                    flush(&mut messages, role, &mut buffer);
                    role = Some(MessageRole::Assistant);
                    buffer.push(line.to_string());
                } else {
                    buffer.push(line.to_string());
                }
                previous_line_blank = false;
                index += 1;
                continue;
            }

            // Unprefixed text after a user prompt or tool status banner is the
            // assistant's response in real Aider logs.
            if !trimmed.is_empty()
                && previous_line_blank
                && matches!(role, Some(MessageRole::User) | Some(MessageRole::Tool))
            {
                flush(&mut messages, role, &mut buffer);
                role = Some(MessageRole::Assistant);
            }
        }

        buffer.push(line.to_string());
        previous_line_blank = starts_message;
        index += 1;
    }
    flush(&mut messages, role, &mut buffer);

    ParsedHistory {
        created_at,
        messages,
    }
}

fn flush(
    messages: &mut Vec<(MessageRole, String)>,
    role: Option<MessageRole>,
    buffer: &mut Vec<String>,
) {
    let text = buffer.join("\n").trim().to_string();
    buffer.clear();
    if text.is_empty() {
        return;
    }
    messages.push((role.unwrap_or(MessageRole::Assistant), text));
}

/// Parse aider's `YYYY-MM-DD HH:MM:SS` header (local time, no zone).
fn parse_aider_timestamp(value: &str) -> Option<i64> {
    let (date, time) = value.split_once(' ')?;
    parse_rfc3339_millis(&format!("{date}T{time}Z"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_prompts_answers_and_timestamps() {
        let history = "\
# aider chat started at 2025-01-02 10:00:00

> Aider v0.80.0
> Model: claude-3-7-sonnet

#### Add a date parser
with tests please

Here is a parser:
```python
def parse(value):
    return value
```

> Tokens: 100 sent, 50 received.

# aider chat started at 2025-01-03 11:00:00

#### Now rename it

Renamed.
";
        let parsed = parse_history(history);
        assert_eq!(parsed.created_at, Some(1_735_812_000_000));
        let user_msgs: Vec<_> = parsed
            .messages
            .iter()
            .filter(|(role, _)| *role == MessageRole::User)
            .collect();
        let assistant_msgs: Vec<_> = parsed
            .messages
            .iter()
            .filter(|(role, _)| *role == MessageRole::Assistant)
            .collect();
        let tool_msgs: Vec<_> = parsed
            .messages
            .iter()
            .filter(|(role, _)| *role == MessageRole::Tool)
            .collect();
        assert_eq!(user_msgs.len(), 2);
        assert_eq!(user_msgs[0].1, "Add a date parser\nwith tests please");
        assert_eq!(user_msgs[1].1, "Now rename it");
        assert_eq!(assistant_msgs.len(), 2);
        assert!(assistant_msgs[0].1.contains("def parse"));
        assert_eq!(assistant_msgs[1].1, "Renamed.");
        assert_eq!(tool_msgs.len(), 2);
    }

    #[test]
    fn keeps_blockquotes_inside_assistant_answers() {
        let history = "\
#### Quote please

A quote:

> this is quoted in the answer

Done.
";
        let parsed = parse_history(history);
        assert_eq!(parsed.messages.len(), 2);
        assert_eq!(parsed.messages[0].0, MessageRole::User);
        assert_eq!(parsed.messages[1].0, MessageRole::Assistant);
        assert!(parsed.messages[1].1.contains("> this is quoted"));
    }

    #[test]
    fn ignores_heading_markers_inside_code_fences() {
        let history = "\
#### Write markdown

Sure:

```md
#### not a new turn
> not a prompt
```
";
        let parsed = parse_history(history);
        assert_eq!(parsed.messages.len(), 2);
        assert!(parsed.messages[1].1.contains("#### not a new turn"));
    }

    #[test]
    fn detects_history_file_names() {
        assert!(is_history(Path::new("/repo/.aider.chat.history.md")));
        assert!(!is_history(Path::new("/repo/README.md")));
    }

    #[test]
    fn parses_header_timestamp_as_utc() {
        let millis = parse_aider_timestamp("2025-01-02 10:00:00").unwrap();
        assert_eq!(millis, 1_735_812_000_000);
    }
}
