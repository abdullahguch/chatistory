use std::collections::{HashMap, HashSet};

use rusqlite::{params, OptionalExtension, Transaction};
use uuid::Uuid;

use crate::db::Database;
use crate::error::Result;

use super::types::{IngestConversationPayload, IngestOutcome};

struct ExistingConversation {
    id: String,
    source_type: String,
    title: String,
    model_slug: Option<String>,
    workspace_path: Option<String>,
    metadata_json: String,
    created_at: i64,
    updated_at: i64,
}

struct ExistingMessage {
    id: String,
    parent_message_id: Option<String>,
    role: String,
    content_markdown: String,
    thinking_markdown: Option<String>,
    model_slug: Option<String>,
    created_at: i64,
    raw_payload_json: Option<String>,
}

/// Idempotently upsert a canonical conversation payload.
///
/// Identity rules:
/// - conversations: `UNIQUE(platform, external_id)`
/// - messages: `UNIQUE(conversation_id, external_message_id)`
///
/// Re-ingesting the exact same payload produces zero inserts and zero updates.
/// Parent links are resolved in a two-pass mapping so messages may arrive in any
/// order and branches (`external_parent_id`) are preserved.
pub fn process_payload(
    database: &Database,
    payload: &IngestConversationPayload,
) -> Result<IngestOutcome> {
    payload.validate()?;
    database.with_transaction(|transaction| process_payload_in_transaction(transaction, payload))
}

pub fn process_payload_in_transaction(
    transaction: &Transaction<'_>,
    payload: &IngestConversationPayload,
) -> Result<IngestOutcome> {
    payload.validate()?;

    let platform = payload.platform.as_str();
    let metadata_json = payload.metadata_json()?;

    let existing_conversation = transaction
        .query_row(
            "SELECT id, source_type, title, model_slug, workspace_path, metadata_json, created_at, updated_at
             FROM conversations
             WHERE platform = ?1 AND external_id = ?2",
            params![platform, payload.external_id],
            |row| {
                Ok(ExistingConversation {
                    id: row.get(0)?,
                    source_type: row.get(1)?,
                    title: row.get(2)?,
                    model_slug: row.get(3)?,
                    workspace_path: row.get(4)?,
                    metadata_json: row.get(5)?,
                    created_at: row.get(6)?,
                    updated_at: row.get(7)?,
                })
            },
        )
        .optional()?;

    let (conversation_id, created_conversation) = match existing_conversation {
        Some(existing) => {
            let incoming_is_newer = payload.updated_at >= existing.updated_at;
            let updated_at = existing.updated_at.max(payload.updated_at);
            let created_at = if payload.created_at > 0
                && (existing.created_at == 0 || payload.created_at < existing.created_at)
            {
                payload.created_at
            } else {
                existing.created_at
            };

            let incoming_title = payload.title.trim();
            let next_title = if incoming_title.is_empty()
                || (incoming_title == "Untitled" && existing.title != "Untitled")
                || (!incoming_is_newer && existing.title != "Untitled")
            {
                existing.title.as_str()
            } else {
                payload.title.as_str()
            };

            let next_model_slug = payload
                .model_slug
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .or(existing.model_slug.as_deref());
            let next_workspace_path = payload
                .workspace_path
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .or(existing.workspace_path.as_deref());
            let next_metadata_json =
                merge_metadata_json(&existing.metadata_json, &metadata_json, incoming_is_newer);
            let next_source_type = if incoming_is_newer {
                payload.source_type.as_str()
            } else {
                existing.source_type.as_str()
            };

            let changed = existing.source_type != next_source_type
                || existing.title != next_title
                || existing.model_slug.as_deref() != next_model_slug
                || existing.workspace_path.as_deref() != next_workspace_path
                || existing.metadata_json != next_metadata_json
                || existing.created_at != created_at
                || existing.updated_at != updated_at;

            if changed {
                transaction.execute(
                    "UPDATE conversations
                     SET title = ?1,
                         model_slug = ?2,
                         workspace_path = ?3,
                         source_type = ?4,
                         created_at = ?5,
                         updated_at = ?6,
                         metadata_json = ?7
                     WHERE id = ?8",
                    params![
                        next_title,
                        next_model_slug,
                        next_workspace_path,
                        next_source_type,
                        created_at,
                        updated_at,
                        next_metadata_json,
                        existing.id,
                    ],
                )?;
            }

            (existing.id, false)
        }
        None => {
            let id = Uuid::now_v7().to_string();
            transaction.execute(
                "INSERT INTO conversations (
                    id, platform, source_type, external_id, title, model_slug,
                    workspace_path, created_at, updated_at, archived_at, metadata_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, ?10)",
                params![
                    id,
                    platform,
                    payload.source_type.as_str(),
                    payload.external_id,
                    payload.title,
                    payload.model_slug.as_deref(),
                    payload.workspace_path.as_deref(),
                    payload.created_at,
                    payload.updated_at,
                    metadata_json,
                ],
            )?;

            (id, true)
        }
    };

    let existing_messages = load_existing_messages(transaction, &conversation_id)?;

    // Pre-assign internal IDs so forward parent references resolve regardless of
    // message ordering in the payload.
    let mut internal_ids: HashMap<String, String> = existing_messages
        .iter()
        .map(|(external_id, message)| (external_id.clone(), message.id.clone()))
        .collect();

    for message in &payload.messages {
        internal_ids
            .entry(message.external_message_id.clone())
            .or_insert_with(|| Uuid::now_v7().to_string());
    }

    // Track current internal parent pointers so cross-payload updates cannot
    // introduce cycles (e.g., payload 1 sets B -> A, payload 2 sets A -> B).
    let mut parent_map: HashMap<String, Option<String>> = existing_messages
        .values()
        .map(|message| (message.id.clone(), message.parent_message_id.clone()))
        .collect();

    let mut inserted_messages = 0usize;
    let mut updated_messages = 0usize;
    let mut unchanged_messages = 0usize;
    let mut unresolved_parents = 0usize;
    let mut pending_assets = 0usize;

    for message in &payload.messages {
        pending_assets += message.assets.len();

        let internal_id = internal_ids
            .get(&message.external_message_id)
            .expect("internal id was pre-assigned")
            .clone();

        let resolved_parent = message
            .external_parent_id
            .as_deref()
            .and_then(|parent| internal_ids.get(parent).cloned());

        if message.external_parent_id.is_some() && resolved_parent.is_none() {
            unresolved_parents += 1;
        }

        match existing_messages.get(&message.external_message_id) {
            Some(existing) => {
                // Never erase a known parent because an adapter omitted it or the
                // parent has not been ingested yet, and reject any parent update
                // that would create a cross-payload cycle.
                let proposed_parent = if message.external_parent_id.is_some() {
                    resolved_parent
                        .clone()
                        .or_else(|| existing.parent_message_id.clone())
                } else {
                    existing.parent_message_id.clone()
                };
                let next_parent = match proposed_parent {
                    Some(ref candidate)
                        if candidate == &existing.id
                            || would_create_cycle(&parent_map, &existing.id, candidate) =>
                    {
                        existing.parent_message_id.clone()
                    }
                    other => other,
                };

                // Preserve richer existing fields when a partial or DOM fallback
                // capture sends empty text or omits thinking/model/raw JSON.
                let next_content = if message.content_markdown.trim().is_empty()
                    && !existing.content_markdown.trim().is_empty()
                {
                    existing.content_markdown.as_str()
                } else {
                    message.content_markdown.as_str()
                };
                let next_thinking = message
                    .thinking_markdown
                    .as_deref()
                    .filter(|value| !value.trim().is_empty())
                    .or(existing.thinking_markdown.as_deref());
                let next_model = message
                    .model_slug
                    .as_deref()
                    .filter(|value| !value.trim().is_empty())
                    .or(existing.model_slug.as_deref());
                let next_raw = message
                    .raw_payload_json
                    .as_deref()
                    .filter(|value| !value.trim().is_empty())
                    .or(existing.raw_payload_json.as_deref());
                let next_created_at = if message.created_at == 0 && existing.created_at > 0 {
                    existing.created_at
                } else {
                    message.created_at
                };

                let changed = existing.role != message.role.as_str()
                    || existing.content_markdown != next_content
                    || existing.thinking_markdown.as_deref() != next_thinking
                    || existing.model_slug.as_deref() != next_model
                    || existing.created_at != next_created_at
                    || existing.raw_payload_json.as_deref() != next_raw
                    || existing.parent_message_id != next_parent;

                if changed {
                    transaction.execute(
                        "UPDATE messages
                         SET parent_message_id = ?1,
                             role = ?2,
                             content_markdown = ?3,
                             thinking_markdown = ?4,
                             model_slug = ?5,
                             created_at = ?6,
                             raw_payload_json = ?7
                         WHERE id = ?8",
                        params![
                            next_parent,
                            message.role.as_str(),
                            next_content,
                            next_thinking,
                            next_model,
                            next_created_at,
                            next_raw,
                            existing.id,
                        ],
                    )?;
                    updated_messages += 1;
                } else {
                    unchanged_messages += 1;
                }
                parent_map.insert(existing.id.clone(), next_parent);
            }
            None => {
                let safe_parent = match resolved_parent {
                    Some(ref candidate)
                        if candidate == &internal_id
                            || would_create_cycle(&parent_map, &internal_id, candidate) =>
                    {
                        None
                    }
                    other => other,
                };
                transaction.execute(
                    "INSERT INTO messages (
                        id, conversation_id, external_message_id, parent_message_id,
                        role, content_markdown, thinking_markdown, model_slug,
                        created_at, raw_payload_json
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![
                        internal_id,
                        conversation_id,
                        message.external_message_id,
                        safe_parent,
                        message.role.as_str(),
                        message.content_markdown,
                        message.thinking_markdown.as_deref(),
                        message.model_slug.as_deref(),
                        message.created_at,
                        message.raw_payload_json.as_deref(),
                    ],
                )?;
                parent_map.insert(internal_id, safe_parent);
                inserted_messages += 1;
            }
        }
    }

    if payload.replace_messages {
        // Authoritative re-capture (e.g. a complete browser history API
        // snapshot): remove stale messages that are no longer part of the
        // conversation, such as fragmented messages from older captures.
        let payload_ids: HashSet<&str> = payload
            .messages
            .iter()
            .map(|message| message.external_message_id.as_str())
            .collect();
        let stale_ids: Vec<String> = existing_messages
            .iter()
            .filter(|(external_id, _)| !payload_ids.contains(external_id.as_str()))
            .map(|(_, message)| message.id.clone())
            .collect();
        for stale_id in &stale_ids {
            transaction.execute(
                "UPDATE messages SET parent_message_id = NULL
                 WHERE conversation_id = ?1 AND parent_message_id = ?2",
                params![conversation_id, stale_id],
            )?;
            transaction.execute(
                "UPDATE assets SET message_id = NULL WHERE message_id = ?1",
                params![stale_id],
            )?;
            transaction.execute(
                "DELETE FROM messages WHERE id = ?1 AND conversation_id = ?2",
                params![stale_id, conversation_id],
            )?;
        }
    }

    Ok(IngestOutcome {
        conversation_id,
        created_conversation,
        inserted_messages,
        updated_messages,
        unchanged_messages,
        pending_assets,
        unresolved_parents,
    })
}

fn load_existing_messages(
    transaction: &Transaction<'_>,
    conversation_id: &str,
) -> Result<HashMap<String, ExistingMessage>> {
    let mut statement = transaction.prepare(
        "SELECT external_message_id, id, parent_message_id, role, content_markdown,
                thinking_markdown, model_slug, created_at, raw_payload_json
         FROM messages
         WHERE conversation_id = ?1",
    )?;

    let rows = statement.query_map(params![conversation_id], |row| {
        let external_id: String = row.get(0)?;
        let message = ExistingMessage {
            id: row.get(1)?,
            parent_message_id: row.get(2)?,
            role: row.get(3)?,
            content_markdown: row.get(4)?,
            thinking_markdown: row.get(5)?,
            model_slug: row.get(6)?,
            created_at: row.get(7)?,
            raw_payload_json: row.get(8)?,
        };
        Ok((external_id, message))
    })?;

    let mut messages = HashMap::new();
    for row in rows {
        let (external_id, message) = row?;
        messages.insert(external_id, message);
    }

    Ok(messages)
}

fn merge_metadata_json(existing_raw: &str, incoming_raw: &str, incoming_is_newer: bool) -> String {
    let existing = serde_json::from_str::<serde_json::Value>(existing_raw).ok();
    let incoming = serde_json::from_str::<serde_json::Value>(incoming_raw).ok();

    match (existing, incoming) {
        (Some(serde_json::Value::Object(mut base)), Some(serde_json::Value::Object(next))) => {
            for (key, value) in next {
                if incoming_is_newer || !base.contains_key(&key) {
                    base.insert(key, value);
                }
            }
            serde_json::to_string(&serde_json::Value::Object(base))
                .unwrap_or_else(|_| incoming_raw.to_string())
        }
        (Some(_), None) => existing_raw.to_string(),
        _ => {
            if incoming_is_newer {
                incoming_raw.to_string()
            } else {
                existing_raw.to_string()
            }
        }
    }
}

fn would_create_cycle(
    parent_map: &HashMap<String, Option<String>>,
    node_id: &str,
    proposed_parent_id: &str,
) -> bool {
    let mut visited = HashSet::new();
    let mut cursor = Some(proposed_parent_id);
    while let Some(current) = cursor {
        if current == node_id {
            return true;
        }
        if !visited.insert(current) {
            // Existing cycle elsewhere in the map; stop walking.
            return false;
        }
        cursor = parent_map.get(current).and_then(|parent| parent.as_deref());
    }
    false
}
