//! Read-side queries behind `memoryd search` and the MCP tools (stage 2B).
//! These run on read-only snapshots. A withheld session (C17) is invisible
//! here, and callers report the withheld list alongside every result.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use anyhow::Result;
use rusqlite::{OptionalExtension, params};

use super::{SessionInfo, Store};

/// One search result: the message, where it lives, and a short excerpt.
pub struct SearchHit {
    pub tool: String,
    pub external_id: String,
    pub project: Option<String>,
    pub seq: i64,
    pub role: String,
    pub kind: String,
    pub created_at: Option<i64>,
    pub excerpt: String,
}

/// A `read` page is never materialized whole: rows stop accumulating past
/// this many content bytes (a single oversized row may exceed it alone;
/// the caller's byte cap then shrinks it for output) (M5).
const MAX_PAGE_BYTES: usize = 256 * 1024;

/// One stored message, in session order.
pub struct MessageRow {
    pub seq: i64,
    pub role: String,
    pub kind: String,
    pub tool_name: Option<String>,
    pub content: String,
    pub created_at: Option<i64>,
    pub source_line: Option<i64>,
    pub source_block: Option<i64>,
}

/// What a search may see beyond plain visible text (plan 2B): messages the
/// user rewound past (`undone`), tool calls/results, and system rows (task
/// notifications, compact summaries) are hidden unless the caller
/// explicitly asks for them (M6), so default search sees user and
/// assistant text only.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SearchOptions {
    pub include_undone: bool,
    pub include_tools: bool,
    pub include_system: bool,
}

impl Store {
    /// Bounds the next queries on this connection to `budget` (5 s for
    /// search/read, plan limits): a progress handler aborts a query that
    /// runs past it, so a huge store cannot hang a reader. (In rusqlite
    /// the callback's `true` means "stop".)
    pub(crate) fn arm_deadline(&mut self, budget: Duration) -> Result<()> {
        let started = Instant::now();
        self.conn
            .progress_handler(1024, Some(move || started.elapsed() >= budget))?;
        Ok(())
    }

    /// Messages matching every word of `query`, best first. A word matches
    /// the exact token in the body or a part of an identifier (amended C10);
    /// body matches rank above parts-only ones. Withheld sessions — the
    /// complement of [`Store::withheld`]'s set — never appear.
    pub fn search(
        &mut self,
        epoch: &str,
        query: &str,
        limit: usize,
        options: SearchOptions,
    ) -> Result<(Vec<SearchHit>, usize)> {
        self.arm_deadline(crate::budget::SEARCH_DEADLINE)?;
        let terms: Vec<&str> = query.split_whitespace().collect();
        if terms.is_empty() {
            return Ok((Vec::new(), 0));
        }
        let expression = terms
            .iter()
            .map(|term| fts_term(term))
            .collect::<Vec<_>>()
            .join(" ");
        // The visibility predicate is the complement of `withheld()`'s set.
        let visible = "s.quality = 'complete' AND s.policy_epoch = ?2
               AND NOT EXISTS (SELECT 1 FROM quarantine q
                               WHERE q.tool = s.tool
                                 AND q.session_external_id = s.external_id)";
        // Message-level visibility (M6): undone, tool and system rows are
        // opt-in, so the default is user and assistant text only.
        let mut message_visible = String::new();
        if !options.include_undone {
            message_visible.push_str(" AND m.undone = 0");
        }
        if !options.include_tools {
            message_visible
                .push_str(" AND m.kind NOT IN ('tool_result', 'tool_call') AND m.role <> 'tool'");
        }
        if !options.include_system {
            message_visible.push_str(" AND m.role <> 'system'");
        }
        let total: i64 = self.conn.query_row(
            &format!(
                "SELECT count(*) FROM messages_fts
                 JOIN messages m ON m.id = messages_fts.rowid
                 JOIN sessions s ON s.id = m.session_id
                 WHERE messages_fts MATCH ?1 AND {visible}{message_visible}"
            ),
            params![expression, epoch],
            |row| row.get(0),
        )?;
        let mut statement = self.conn.prepare(&format!(
            "SELECT s.tool, s.external_id, p.identity_key, m.seq, m.role, m.kind,
                    m.created_at, m.content
             FROM messages_fts
             JOIN messages m ON m.id = messages_fts.rowid
             JOIN sessions s ON s.id = m.session_id
             LEFT JOIN projects p ON p.id = s.project_id
             WHERE messages_fts MATCH ?1 AND {visible}{message_visible}
             ORDER BY bm25(messages_fts, 10.0, 1.0)
             LIMIT ?3"
        ))?;
        let rows = statement
            .query_map(params![expression, epoch, limit as i64], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                    row.get::<_, String>(7)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let hits = rows
            .into_iter()
            .map(
                |(tool, external_id, project, seq, role, kind, created_at, content)| SearchHit {
                    tool,
                    external_id,
                    project: project.and_then(|key| key.strip_prefix("path:").map(str::to_string)),
                    seq,
                    role,
                    kind,
                    created_at,
                    excerpt: excerpt(&content, &terms),
                },
            )
            .collect();
        Ok((hits, total.max(0) as usize))
    }

    /// Visible sessions, newest first: `sessions()` minus the withheld set.
    pub fn recent(&mut self, epoch: &str, limit: usize) -> Result<Vec<SessionInfo>> {
        self.arm_deadline(crate::budget::SEARCH_DEADLINE)?;
        let hidden: HashSet<(String, String)> = self
            .withheld(epoch)?
            .into_iter()
            .map(|session| (session.tool, session.external_id))
            .collect();
        Ok(self
            .sessions()?
            .into_iter()
            .filter(|session| {
                !hidden.contains(&(session.tool.clone(), session.external_id.clone()))
            })
            .take(limit)
            .collect())
    }

    /// A visible session's messages in order. `None` when the session does
    /// not exist or is withheld; callers tell which from the withheld list
    /// they report alongside.
    pub fn session_messages(
        &mut self,
        epoch: &str,
        tool: &str,
        external_id: &str,
        offset: u64,
        limit: usize,
    ) -> Result<Option<(Vec<MessageRow>, usize)>> {
        self.arm_deadline(crate::budget::SEARCH_DEADLINE)?;
        let session_id: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM sessions WHERE tool = ?1 AND external_id = ?2",
                params![tool, external_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(session_id) = session_id else {
            return Ok(None);
        };
        let visible: i64 = self.conn.query_row(
            "SELECT quality = 'complete' AND policy_epoch = ?1
                    AND NOT EXISTS (SELECT 1 FROM quarantine
                                    WHERE tool = ?2 AND session_external_id = ?3)
             FROM sessions WHERE id = ?4",
            params![epoch, tool, external_id, session_id],
            |row| row.get(0),
        )?;
        if visible != 1 {
            return Ok(None);
        }
        let total: i64 = self.conn.query_row(
            "SELECT count(*) FROM messages WHERE session_id = ?1",
            [session_id],
            |row| row.get(0),
        )?;
        let mut statement = self.conn.prepare(
            "SELECT seq, role, kind, tool_name, content, created_at, source_line, source_block
             FROM messages WHERE session_id = ?1 ORDER BY seq LIMIT ?2 OFFSET ?3",
        )?;
        // `offset` is caller-controlled u64: clamp into i64 for SQLite
        // instead of wrapping negative (which SQLite reads as offset 0) (L1).
        let offset = i64::try_from(offset).unwrap_or(i64::MAX);
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut rows = statement.query_map(params![session_id, limit, offset], |row| {
            Ok(MessageRow {
                seq: row.get(0)?,
                role: row.get(1)?,
                kind: row.get(2)?,
                tool_name: row.get(3)?,
                content: row.get(4)?,
                created_at: row.get(5)?,
                source_line: row.get(6)?,
                source_block: row.get(7)?,
            })
        })?;
        let mut page: Vec<MessageRow> = Vec::new();
        let mut bytes = 0usize;
        for row in rows.by_ref() {
            let row = row?;
            bytes += row.content.len();
            page.push(row);
            if bytes >= MAX_PAGE_BYTES {
                break;
            }
        }
        drop(rows);
        Ok(Some((page, total.max(0) as usize)))
    }
}

/// One query word as a quoted FTS phrase, so operators in user text stay text.
fn fts_term(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

/// A window of `content` around the first query word found in it, or its
/// head when the match came from identifier parts alone.
fn excerpt(content: &str, terms: &[&str]) -> String {
    let flat: String = content
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let lower = flat.to_ascii_lowercase();
    let at = terms
        .iter()
        .filter_map(|term| lower.find(&term.to_ascii_lowercase()))
        .min();
    const RADIUS: usize = 80;
    match at {
        Some(at) => {
            let mut start = at.saturating_sub(RADIUS);
            while start > 0 && !flat.is_char_boundary(start) {
                start -= 1;
            }
            let mut end = (at + RADIUS).min(flat.len());
            while end < flat.len() && !flat.is_char_boundary(end) {
                end += 1;
            }
            let mut text = format!(
                "{}{}",
                if start > 0 { "…" } else { "" },
                flat[start..end].trim()
            );
            if end < flat.len() {
                text.push('…');
            }
            text
        }
        None => {
            let mut end = 160.min(flat.len());
            while end < flat.len() && !flat.is_char_boundary(end) {
                end += 1;
            }
            let mut text = flat[..end].trim_end().to_string();
            if end < flat.len() {
                text.push('…');
            }
            text
        }
    }
}
