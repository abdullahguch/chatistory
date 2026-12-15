#![allow(dead_code)]

use chatistory_lib::ingest::{
    IngestConversationPayload, IngestMessage, MessageRole, Platform, SourceType,
};
use serde_json::{json, Value};

pub const T0: i64 = 1_700_000_000_000;
pub const T1: i64 = 1_700_000_100_000;
pub const T2: i64 = 1_700_000_200_000;

pub fn payload_from_json(value: Value) -> IngestConversationPayload {
    serde_json::from_value(value).expect("fixture must match the shared ingest contract")
}

/// A branching tree:
///
/// ```text
/// u1 ─┬─ a1 ── u2
///     └─ a2 ── u3   (regeneration sibling of a1)
/// ```
pub fn branching_payload() -> IngestConversationPayload {
    payload_from_json(json!({
        "schema_version": 1,
        "platform": "chatgpt",
        "source_type": "web_extension",
        "external_id": "conv-branch-1",
        "title": "Branching tree",
        "model_slug": "gpt-4o",
        "workspace_path": null,
        "created_at": T0,
        "updated_at": T2,
        "metadata": { "origin": "fixture" },
        "messages": [
            {
                "external_message_id": "u1",
                "role": "user",
                "content_markdown": "Explain quantum entanglement.",
                "created_at": T0
            },
            {
                "external_message_id": "a1",
                "external_parent_id": "u1",
                "role": "assistant",
                "content_markdown": "Entanglement links two particles.",
                "thinking_markdown": "step by step",
                "model_slug": "gpt-4o",
                "created_at": T0 + 1000,
                "assets": [{
                    "asset_type": "image",
                    "mime_type": "image/png",
                    "source_url": "https://example.test/ephemeral.png"
                }]
            },
            {
                "external_message_id": "a2",
                "external_parent_id": "u1",
                "role": "assistant",
                "content_markdown": "A different regeneration of the answer.",
                "model_slug": "gpt-4o",
                "created_at": T1
            },
            {
                "external_message_id": "u2",
                "external_parent_id": "a1",
                "role": "user",
                "content_markdown": "Give me an example.",
                "created_at": T1 + 1000
            },
            {
                "external_message_id": "u3",
                "external_parent_id": "a2",
                "role": "user",
                "content_markdown": "Explain it more simply.",
                "created_at": T2
            }
        ]
    }))
}

pub fn simple_payload(
    external_id: &str,
    platform: Platform,
    title: &str,
    user_content: &str,
    assistant_content: &str,
) -> IngestConversationPayload {
    payload_from_json(json!({
        "schema_version": 1,
        "platform": platform,
        "source_type": "web_extension",
        "external_id": external_id,
        "title": title,
        "created_at": T0,
        "updated_at": T2,
        "metadata": {},
        "messages": [
            {
                "external_message_id": "u1",
                "role": "user",
                "content_markdown": user_content,
                "created_at": T0
            },
            {
                "external_message_id": "a1",
                "external_parent_id": "u1",
                "role": "assistant",
                "content_markdown": assistant_content,
                "created_at": T1
            }
        ]
    }))
}

pub fn message(id: &str, parent: Option<&str>, role: MessageRole, content: &str) -> IngestMessage {
    IngestMessage {
        external_message_id: id.to_string(),
        external_parent_id: parent.map(str::to_string),
        role,
        content_markdown: content.to_string(),
        thinking_markdown: None,
        model_slug: None,
        created_at: T0,
        assets: Vec::new(),
        raw_payload_json: None,
    }
}

pub fn assert_source_type(payload: &IngestConversationPayload, expected: SourceType) {
    assert_eq!(payload.source_type, expected);
}
