use rusqlite::params;
use serde::Serialize;

use crate::error::Result;

use super::Database;

const MAX_QUERY_TOKENS: usize = 32;

/// Private-use delimiters wrapped around FTS5 matched tokens so Markdown
/// `[links]` in message snippets are never mis-highlighted as search hits.
pub const SNIPPET_MARK_START: &str = "\u{E000}";
pub const SNIPPET_MARK_END: &str = "\u{E001}";

#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub limit: usize,
    pub offset: usize,
    pub platform: Option<String>,
    pub conversation_id: Option<String>,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            limit: 50,
            offset: 0,
            platform: None,
            conversation_id: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub message_id: String,
    pub conversation_id: String,
    pub conversation_title: String,
    pub platform: String,
    pub role: String,
    pub snippet: String,
    /// Raw FTS5 bm25 score. Lower (more negative) is more relevant.
    pub rank: f64,
    pub created_at: i64,
}

/// Convert arbitrary user input into a safe FTS5 MATCH expression.
///
/// Every token is quoted (so FTS operators such as `-`, `*`, `:`, `NEAR` cannot
/// inject syntax) and turned into a prefix query. Returns `None` when the input
/// contains no searchable characters.
pub fn build_match_query(raw: &str) -> Option<String> {
    let tokens: Vec<String> = raw
        .split(|character: char| !(character.is_alphanumeric() || character == '_'))
        .filter(|token| !token.is_empty())
        .take(MAX_QUERY_TOKENS)
        .map(|token| format!("\"{}\"*", token.replace('"', "\"\"")))
        .collect();

    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" AND "))
    }
}

pub(super) fn search(
    database: &Database,
    query: &str,
    options: &SearchOptions,
) -> Result<Vec<SearchHit>> {
    let Some(match_expression) = build_match_query(query) else {
        return Ok(Vec::new());
    };

    let limit = options.limit.clamp(1, 500) as i64;
    let offset = i64::try_from(options.offset).unwrap_or(i64::MAX);

    database.with_connection(|conn| {
        let mut statement = conn.prepare(
            "SELECT
                m.id,
                m.conversation_id,
                c.title,
                c.platform,
                m.role,
                snippet(messages_fts, 3, ?6, ?7, '…', 18) AS snippet,
                bm25(messages_fts) AS rank,
                m.created_at
             FROM messages_fts
             JOIN messages m ON m.id = messages_fts.message_id
             JOIN conversations c ON c.id = m.conversation_id
             WHERE messages_fts MATCH ?1
               AND (?2 IS NULL OR c.platform = ?2)
               AND (?3 IS NULL OR m.conversation_id = ?3)
             ORDER BY rank ASC, m.created_at DESC
             LIMIT ?4 OFFSET ?5",
        )?;

        let rows = statement.query_map(
            params![
                match_expression,
                options.platform.as_deref(),
                options.conversation_id.as_deref(),
                limit,
                offset,
                SNIPPET_MARK_START,
                SNIPPET_MARK_END
            ],
            |row| {
                Ok(SearchHit {
                    message_id: row.get(0)?,
                    conversation_id: row.get(1)?,
                    conversation_title: row.get(2)?,
                    platform: row.get(3)?,
                    role: row.get(4)?,
                    snippet: row.get(5)?,
                    rank: row.get(6)?,
                    created_at: row.get(7)?,
                })
            },
        )?;

        let mut hits = Vec::new();
        for row in rows {
            hits.push(row?);
        }

        Ok(hits)
    })
}

#[cfg(test)]
mod tests {
    use super::build_match_query;

    #[test]
    fn quotes_and_prefixes_tokens() {
        assert_eq!(
            build_match_query("Hello world").as_deref(),
            Some("\"Hello\"* AND \"world\"*")
        );
    }

    #[test]
    fn neutralizes_fts_operators() {
        assert_eq!(
            build_match_query("NEAR(foo -bar) OR \"baz\"").as_deref(),
            Some("\"NEAR\"* AND \"foo\"* AND \"bar\"* AND \"OR\"* AND \"baz\"*")
        );
    }

    #[test]
    fn rejects_punctuation_only_input() {
        assert_eq!(build_match_query("   *** --- "), None);
        assert_eq!(build_match_query(""), None);
    }
}
