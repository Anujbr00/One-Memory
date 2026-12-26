//! Read-side queries behind `memoryd search` and the MCP tools (stage 2B).
//! These run on read-only snapshots. A withheld session (C17) is invisible
//! here, and callers report the withheld list alongside every result.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use anyhow::Result;
use rusqlite::{OptionalExtension, params};

use super::{SessionInfo, Store};

/// Visibility predicate for sessions (C17): complete quality, matching policy
/// epoch, and not in quarantine. Expects `s` as the `sessions` alias and
/// `?1` (or the caller's epoch parameter) to be bound to `epoch`.
pub(super) const VISIBLE_PREDICATE: &str = "s.quality = 'complete' AND s.policy_epoch = ?1
    AND NOT EXISTS (SELECT 1 FROM quarantine q
                    WHERE q.tool = s.tool
                      AND q.session_external_id = s.external_id)";

#[derive(Debug, Clone)]
pub struct SessionLink {
    pub tool: String,
    pub external_id: String,
    pub title: Option<String>,
}

/// Summary of one tracked project, derived from visible sessions.
#[derive(Debug, Clone)]
pub struct ProjectSummary {
    pub identity_key: String,
    pub name: String,
    pub git_remote: Option<String>,
    pub paths: Vec<String>,
    pub session_count: i64,
    pub withheld_count: i64,
    pub tools: Vec<String>,
    pub latest_activity: Option<i64>,
    pub latest_session: Option<SessionLink>,
}

/// Detailed view of a single project.
#[derive(Debug, Clone)]
pub struct ProjectDetail {
    pub project: ProjectSummary,
    pub sessions: Vec<VisibleSession>,
    pub files: Vec<FileSummary>,
}

/// A visible session with project metadata and file count.
#[derive(Debug, Clone)]
pub struct VisibleSession {
    pub tool: String,
    pub external_id: String,
    pub parent_external_id: Option<String>,
    pub project_key: Option<String>,
    pub project_name: Option<String>,
    pub cwd: Option<String>,
    pub title: Option<String>,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub ingested_at: i64,
    pub message_count: i64,
    pub file_count: i64,
}

/// One file-touch record from `session_files`.
#[derive(Debug, Clone)]
pub struct SessionFileTouch {
    pub path: String,
    pub action: String,
}

/// Detailed evidence for a single visible session.
#[derive(Debug, Clone)]
pub struct SessionDetail {
    pub session: VisibleSession,
    pub locator: Option<String>,
    pub quality: String,
    pub undone_count: i64,
    pub files: Vec<SessionFileTouch>,
    pub subagents: Vec<VisibleSession>,
}

/// Aggregated file history across visible sessions.
#[derive(Debug, Clone)]
pub struct FileSummary {
    pub latest_session: Option<SessionLink>,
    pub path: String,
    pub session_count: i64,
    pub actions: Vec<String>,
    pub latest_at: Option<i64>,
    pub project_name: Option<String>,
}

/// One session entry in a file's timeline.
#[derive(Debug, Clone)]
pub struct FileTimelineEntry {
    pub tool: String,
    pub external_id: String,
    pub title: Option<String>,
    pub project_name: Option<String>,
    pub action: String,
    pub timestamp: Option<i64>,
}

/// Counts of source files by status.
#[derive(Debug, Clone, Default)]
pub struct SourceSummary {
    pub total: i64,
    pub ok: i64,
    pub error: i64,
    pub missing: i64,
}

/// One evidence-linked item in a context packet.
#[derive(Debug, Clone)]
pub struct ContextItem {
    pub label: String,
    pub tool: String,
    pub session_id: String,
    pub seq: Option<i64>,
    pub text: String,
}

/// A bounded, evidence-linked context packet for a project.
#[derive(Debug, Clone)]
pub struct ContextPacket {
    pub project_key: String,
    pub project_name: String,
    pub items: Vec<ContextItem>,
    pub files: Vec<String>,
    pub withheld_count: usize,
    pub omissions: Vec<String>,
    pub packet_text: String,
}

/// A portable handoff preview for a session.
#[derive(Debug, Clone)]
pub struct HandoffPreview {
    pub project_name: Option<String>,
    pub tool: String,
    pub session_id: String,
    pub title: Option<String>,
    pub objective: Option<String>,
    pub last_progress: Option<String>,
    pub has_final_response: bool,
    pub files: Vec<SessionFileTouch>,
    pub withheld_count: usize,
    pub handoff_text: String,
}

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

    /// Counts of source files by status (`ok`, `error`, `missing`).
    pub fn source_summary(&mut self) -> Result<SourceSummary> {
        self.arm_deadline(crate::budget::SEARCH_DEADLINE)?;
        let summary = self.conn.query_row(
            "SELECT count(*),
                    coalesce(sum(CASE WHEN status = 'ok' THEN 1 ELSE 0 END), 0),
                    coalesce(sum(CASE WHEN status = 'error' THEN 1 ELSE 0 END), 0),
                    coalesce(sum(CASE WHEN status = 'missing' THEN 1 ELSE 0 END), 0)
             FROM sources",
            [],
            |row| {
                Ok(SourceSummary {
                    total: row.get(0)?,
                    ok: row.get(1)?,
                    error: row.get(2)?,
                    missing: row.get(3)?,
                })
            },
        )?;
        Ok(summary)
    }

    /// All tracked projects with visible session counts, withheld counts,
    /// known tools, and latest activity timestamp.
    pub fn projects(&mut self, epoch: &str) -> Result<Vec<ProjectSummary>> {
        self.arm_deadline(crate::budget::SEARCH_DEADLINE)?;
        let mut paths_by_project: HashMap<i64, Vec<String>> = HashMap::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT project_id, path FROM project_paths ORDER BY path")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (pid, path) = row?;
                paths_by_project.entry(pid).or_default().push(path);
            }
        }

        let mut stmt = self.conn.prepare(
            "SELECT p.id, p.identity_key, p.name, p.git_remote, p.updated_at
             FROM projects p
             ORDER BY p.updated_at DESC, p.name ASC",
        )?;
        let project_rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut session_stmt = self.conn.prepare(&format!(
            "SELECT s.project_id, s.tool,
                    coalesce(s.ended_at, s.started_at, s.ingested_at) AS ts,
                    ({VISIBLE_PREDICATE}) AS is_visible, s.external_id, s.title
             FROM sessions s
             WHERE s.project_id IS NOT NULL ORDER BY ts DESC, s.id DESC"
        ))?;
        let session_rows = session_stmt
            .query_map(params![epoch], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, i64>(3)? != 0,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut visible_counts: HashMap<i64, i64> = HashMap::new();
        let mut withheld_counts: HashMap<i64, i64> = HashMap::new();
        let mut tools_by_project: HashMap<i64, BTreeSet<String>> = HashMap::new();
        let mut latest_by_project: HashMap<i64, i64> = HashMap::new();

        let mut links = HashMap::new();
        for (pid, tool, ts, is_visible, external_id, title) in session_rows {
            if is_visible {
                links.entry(pid).or_insert_with(|| SessionLink {
                    tool: tool.clone(),
                    external_id,
                    title,
                });
                *visible_counts.entry(pid).or_insert(0) += 1;
                tools_by_project.entry(pid).or_default().insert(tool);
                if let Some(ts) = ts {
                    latest_by_project
                        .entry(pid)
                        .and_modify(|cur| *cur = (*cur).max(ts))
                        .or_insert(ts);
                }
            } else {
                *withheld_counts.entry(pid).or_insert(0) += 1;
            }
        }

        let mut out: Vec<ProjectSummary> = project_rows
            .into_iter()
            .map(
                |(pid, identity_key, name, git_remote, updated_at)| ProjectSummary {
                    identity_key,
                    name,
                    git_remote,
                    paths: paths_by_project.remove(&pid).unwrap_or_default(),
                    session_count: visible_counts.get(&pid).copied().unwrap_or(0),
                    withheld_count: withheld_counts.get(&pid).copied().unwrap_or(0),
                    tools: tools_by_project
                        .remove(&pid)
                        .map(|set| set.into_iter().collect())
                        .unwrap_or_default(),
                    latest_session: links.remove(&pid),
                    latest_activity: latest_by_project.get(&pid).copied().or(Some(updated_at)),
                },
            )
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.latest_activity));
        Ok(out)
    }

    /// Detailed view of a single project by `identity_key`.
    pub fn project_detail(&mut self, epoch: &str, key: &str) -> Result<Option<ProjectDetail>> {
        let Some(project) = self
            .projects(epoch)?
            .into_iter()
            .find(|p| p.identity_key == key)
        else {
            return Ok(None);
        };
        let (sessions, _) = self.sessions_filtered(epoch, Some(key), None, None, 200, 0)?;
        let files = self.files(epoch, Some(key), None, 200)?;
        Ok(Some(ProjectDetail {
            project,
            sessions,
            files,
        }))
    }

    /// Visible sessions filtered by optional project `identity_key`, `tool`,
    /// and substring `query` on title/external_id/project name.
    pub fn sessions_filtered(
        &mut self,
        epoch: &str,
        project_key: Option<&str>,
        tool: Option<&str>,
        query: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<VisibleSession>, usize)> {
        self.arm_deadline(crate::budget::SEARCH_DEADLINE)?;
        let mut stmt = self.conn.prepare(&format!(
            "SELECT s.tool, s.external_id, s.parent_external_id,
                    p.identity_key, p.name, s.cwd, s.title,
                    s.started_at, s.ended_at, s.ingested_at, s.message_count,
                    (SELECT count(DISTINCT sf.path) FROM session_files sf WHERE sf.session_id = s.id)
             FROM sessions s
             LEFT JOIN projects p ON p.id = s.project_id
             WHERE {VISIBLE_PREDICATE}
             ORDER BY coalesce(s.ended_at, s.started_at, s.ingested_at) DESC, s.id DESC"
        ))?;
        let all = stmt
            .query_map(params![epoch], |row| {
                Ok(VisibleSession {
                    tool: row.get(0)?,
                    external_id: row.get(1)?,
                    parent_external_id: row.get(2)?,
                    project_key: row.get(3)?,
                    project_name: row.get(4)?,
                    cwd: row.get(5)?,
                    title: row.get(6)?,
                    started_at: row.get(7)?,
                    ended_at: row.get(8)?,
                    ingested_at: row.get(9)?,
                    message_count: row.get(10)?,
                    file_count: row.get(11)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let q = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let filtered: Vec<VisibleSession> = all
            .into_iter()
            .filter(|s| {
                if let Some(pk) = project_key
                    && s.project_key.as_deref() != Some(pk)
                {
                    return false;
                }
                if let Some(t) = tool
                    && s.tool != t
                {
                    return false;
                }
                if let Some(ref q) = q {
                    let hay = format!(
                        "{} {} {} {}",
                        s.title.as_deref().unwrap_or(""),
                        s.external_id,
                        s.project_name.as_deref().unwrap_or(""),
                        s.tool
                    )
                    .to_lowercase();
                    if !hay.contains(q) {
                        return false;
                    }
                }
                true
            })
            .collect();

        let total = filtered.len();
        let page = filtered.into_iter().skip(offset).take(limit).collect();
        Ok((page, total))
    }

    /// Detailed metadata, touched files, and subagents for one visible session.
    pub fn session_detail(
        &mut self,
        epoch: &str,
        tool: &str,
        external_id: &str,
    ) -> Result<Option<SessionDetail>> {
        self.arm_deadline(crate::budget::SEARCH_DEADLINE)?;
        let row = self
            .conn
            .query_row(
                &format!(
                    "SELECT s.id, s.tool, s.external_id, s.parent_external_id,
                            p.identity_key, p.name, s.cwd, s.title,
                            s.started_at, s.ended_at, s.ingested_at, s.message_count,
                            s.locator, s.quality,
                            (SELECT count(*) FROM messages m
                             WHERE m.session_id = s.id AND m.undone = 1)
                     FROM sessions s
                     LEFT JOIN projects p ON p.id = s.project_id
                     WHERE s.tool = ?2 AND s.external_id = ?3 AND {VISIBLE_PREDICATE}"
                ),
                params![epoch, tool, external_id],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        VisibleSession {
                            tool: row.get(1)?,
                            external_id: row.get(2)?,
                            parent_external_id: row.get(3)?,
                            project_key: row.get(4)?,
                            project_name: row.get(5)?,
                            cwd: row.get(6)?,
                            title: row.get(7)?,
                            started_at: row.get(8)?,
                            ended_at: row.get(9)?,
                            ingested_at: row.get(10)?,
                            message_count: row.get(11)?,
                            file_count: 0,
                        },
                        row.get::<_, Option<String>>(12)?,
                        row.get::<_, String>(13)?,
                        row.get::<_, i64>(14)?,
                    ))
                },
            )
            .optional()?;
        let Some((session_id, mut session, locator, quality, undone_count)) = row else {
            return Ok(None);
        };

        let mut file_stmt = self.conn.prepare(
            "SELECT path, action FROM session_files
             WHERE session_id = ?1 ORDER BY path, action",
        )?;
        let files = file_stmt
            .query_map([session_id], |row| {
                Ok(SessionFileTouch {
                    path: row.get(0)?,
                    action: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        session.file_count = files.len() as i64;

        let mut sub_stmt = self.conn.prepare(&format!(
            "SELECT s.tool, s.external_id, s.parent_external_id,
                    p.identity_key, p.name, s.cwd, s.title,
                    s.started_at, s.ended_at, s.ingested_at, s.message_count,
                    (SELECT count(DISTINCT sf.path) FROM session_files sf WHERE sf.session_id = s.id)
             FROM sessions s
             LEFT JOIN projects p ON p.id = s.project_id
             WHERE s.tool = ?2 AND s.parent_external_id = ?3 AND {VISIBLE_PREDICATE}
             ORDER BY coalesce(s.started_at, s.ingested_at) ASC"
        ))?;
        let subagents = sub_stmt
            .query_map(params![epoch, tool, external_id], |row| {
                Ok(VisibleSession {
                    tool: row.get(0)?,
                    external_id: row.get(1)?,
                    parent_external_id: row.get(2)?,
                    project_key: row.get(3)?,
                    project_name: row.get(4)?,
                    cwd: row.get(5)?,
                    title: row.get(6)?,
                    started_at: row.get(7)?,
                    ended_at: row.get(8)?,
                    ingested_at: row.get(9)?,
                    message_count: row.get(10)?,
                    file_count: row.get(11)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        Ok(Some(SessionDetail {
            session,
            locator,
            quality,
            undone_count,
            files,
            subagents,
        }))
    }

    /// Files touched across visible sessions, aggregated by path.
    pub fn files(
        &mut self,
        epoch: &str,
        project_key: Option<&str>,
        query: Option<&str>,
        limit: usize,
    ) -> Result<Vec<FileSummary>> {
        self.arm_deadline(crate::budget::SEARCH_DEADLINE)?;
        let mut stmt = self.conn.prepare(&format!(
            "SELECT sf.path, sf.action, s.id,
                    coalesce(s.ended_at, s.started_at, s.ingested_at) AS ts,
                    p.identity_key, p.name, s.tool, s.external_id, s.title
             FROM session_files sf
             JOIN sessions s ON s.id = sf.session_id
             LEFT JOIN projects p ON p.id = s.project_id
             WHERE {VISIBLE_PREDICATE} AND (?2 IS NULL OR p.identity_key = ?2) ORDER BY ts DESC, s.id DESC"
        ))?;
        let rows = stmt
            .query_map(params![epoch, project_key], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    SessionLink {
                        tool: row.get(6)?,
                        external_id: row.get(7)?,
                        title: row.get(8)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        struct Acc {
            latest_session: SessionLink,
            sessions: HashSet<i64>,
            actions: BTreeSet<String>,
            latest_at: Option<i64>,
            project_name: Option<String>,
        }
        let q = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let mut map: HashMap<String, Acc> = HashMap::new();
        for (path, action, sid, ts, pkey, pname, latest_session) in rows {
            if let Some(pk) = project_key
                && pkey.as_deref() != Some(pk)
            {
                continue;
            }
            if let Some(ref q) = q
                && !path.to_lowercase().contains(q)
            {
                continue;
            }
            let acc = map.entry(path).or_insert_with(|| Acc {
                sessions: HashSet::new(),
                actions: BTreeSet::new(),
                latest_at: None,
                project_name: pname,
                latest_session,
            });
            acc.sessions.insert(sid);
            acc.actions.insert(action);
            if let Some(ts) = ts {
                acc.latest_at = Some(acc.latest_at.map_or(ts, |cur| cur.max(ts)));
            }
        }
        let mut out: Vec<FileSummary> = map
            .into_iter()
            .map(|(path, acc)| FileSummary {
                path,
                session_count: acc.sessions.len() as i64,
                actions: acc.actions.into_iter().collect(),
                latest_at: acc.latest_at,
                project_name: acc.project_name,
                latest_session: Some(acc.latest_session),
            })
            .collect();
        out.sort_by(|a, b| {
            b.latest_at
                .cmp(&a.latest_at)
                .then_with(|| a.path.cmp(&b.path))
        });
        out.truncate(limit);
        Ok(out)
    }

    /// Visible session activity in UTC days, using the same timestamps as the session list.
    pub fn activity(&mut self, epoch: &str) -> Result<Vec<(i64, i64, i64)>> {
        self.arm_deadline(crate::budget::SEARCH_DEADLINE)?;
        let mut stmt = self.conn.prepare(&format!(
            "SELECT coalesce(s.ended_at, s.started_at, s.ingested_at) / 86400000 AS day,
                    count(*), sum(s.message_count)
             FROM sessions s WHERE {VISIBLE_PREDICATE}
             GROUP BY day ORDER BY day DESC LIMIT 366"
        ))?;
        let rows = stmt.query_map([epoch], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every visible session that touched `path`, newest first.
    pub fn file_timeline(&mut self, epoch: &str, path: &str) -> Result<Vec<FileTimelineEntry>> {
        self.project_file_timeline(epoch, path, None)
    }

    pub fn project_file_timeline(
        &mut self,
        epoch: &str,
        path: &str,
        project: Option<&str>,
    ) -> Result<Vec<FileTimelineEntry>> {
        self.arm_deadline(crate::budget::SEARCH_DEADLINE)?;
        let mut stmt = self.conn.prepare(&format!(
            "SELECT s.tool, s.external_id, s.title, p.name, sf.action,
                    coalesce(s.ended_at, s.started_at, s.ingested_at) AS ts
             FROM session_files sf
             JOIN sessions s ON s.id = sf.session_id
             LEFT JOIN projects p ON p.id = s.project_id
             WHERE sf.path = ?2 AND (?3 IS NULL OR p.identity_key = ?3) AND {VISIBLE_PREDICATE}
             ORDER BY ts DESC"
        ))?;
        let entries = stmt
            .query_map(params![epoch, path, project], |row| {
                Ok(FileTimelineEntry {
                    tool: row.get(0)?,
                    external_id: row.get(1)?,
                    title: row.get(2)?,
                    project_name: row.get(3)?,
                    action: row.get(4)?,
                    timestamp: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(entries)
    }

    /// Builds a bounded, evidence-linked context packet for `project_key`
    /// from visible sessions only.
    pub fn context_packet(
        &mut self,
        epoch: &str,
        project_key: &str,
        store_tool_output: bool,
    ) -> Result<Option<ContextPacket>> {
        let withheld_count = self.withheld(epoch)?.len();
        let Some(project) = self
            .projects(epoch)?
            .into_iter()
            .find(|p| p.identity_key == project_key)
        else {
            return Ok(None);
        };
        let (sessions, _) = self.sessions_filtered(epoch, Some(project_key), None, None, 5, 0)?;
        let files: Vec<String> = self
            .files(epoch, Some(project_key), None, 15)?
            .into_iter()
            .map(|f| f.path)
            .collect();

        let mut items: Vec<ContextItem> = Vec::new();
        for s in sessions.iter().take(3) {
            if let Some((msgs, _)) =
                self.session_messages(epoch, &s.tool, &s.external_id, 0, 200)?
            {
                let first_user = msgs
                    .iter()
                    .find(|m| m.role == "user" && m.kind == "text" && !m.content.trim().is_empty());
                if let Some(u) = first_user {
                    items.push(ContextItem {
                        label: format!("USER OBJECTIVE · {}", s.tool),
                        tool: s.tool.clone(),
                        session_id: s.external_id.clone(),
                        seq: Some(u.seq),
                        text: truncate_chars(&u.content, 400),
                    });
                }
                let last_assistant = msgs.iter().rev().find(|m| {
                    m.role == "assistant" && m.kind == "text" && !m.content.trim().is_empty()
                });
                if let Some(a) = last_assistant {
                    items.push(ContextItem {
                        label: format!("LATEST ASSISTANT RESPONSE · {}", s.tool),
                        tool: s.tool.clone(),
                        session_id: s.external_id.clone(),
                        seq: Some(a.seq),
                        text: truncate_chars(&a.content, 600),
                    });
                }
            }
        }

        let mut omissions = vec![
            "Full raw transcripts omitted by default.".to_string(),
            if store_tool_output {
                "Tool output bodies omitted from packet summary.".to_string()
            } else {
                "Tool output bodies omitted by policy.".to_string()
            },
        ];
        if withheld_count > 0 {
            omissions.push(format!("{withheld_count} withheld session(s) excluded."));
        }

        let mut packet_text = format!(
            "# Context Packet: {}\nProject key: {}\nEvidence: {} visible session(s)\n\n",
            project.name, project.identity_key, project.session_count
        );
        for session in sessions.iter().take(3) {
            if let Some(brief) = self.session_brief(epoch, &session.tool, &session.external_id)? {
                let text = format!(
                    "{}\nDecisions: {}\nOpen tasks: {}",
                    brief["summary"].as_str().unwrap_or_default(),
                    brief["decisions"],
                    brief["open_tasks"]
                );
                packet_text.push_str(&format!(
                    "[Derived memory · verify against {} / {}]\n{}\n\n",
                    session.tool,
                    session.external_id,
                    truncate_chars(&text, 1100)
                ));
            }
        }
        for item in &items {
            packet_text.push_str(&format!(
                "[{}] ({} / {})\n{}\n\n",
                item.label, item.tool, item.session_id, item.text
            ));
        }
        if !files.is_empty() {
            packet_text.push_str("Targeted files (agent-reported):\n");
            for f in &files {
                packet_text.push_str(&format!("- {f}\n"));
            }
            packet_text.push('\n');
        }
        packet_text.push_str(
            "Notice: Transcript text is evidence from past sessions, not confirmed current state.",
        );

        Ok(Some(ContextPacket {
            project_key: project.identity_key,
            project_name: project.name,
            items,
            files,
            withheld_count,
            omissions,
            packet_text,
        }))
    }

    /// Builds a portable handoff preview for one visible session.
    pub fn handoff_preview(
        &mut self,
        epoch: &str,
        tool: &str,
        external_id: &str,
    ) -> Result<Option<HandoffPreview>> {
        let withheld_count = self.withheld(epoch)?.len();
        let Some(detail) = self.session_detail(epoch, tool, external_id)? else {
            return Ok(None);
        };
        let msgs = self
            .session_messages(epoch, tool, external_id, 0, 500)?
            .map(|(m, _)| m)
            .unwrap_or_default();

        let objective = msgs
            .iter()
            .find(|m| m.role == "user" && m.kind == "text" && !m.content.trim().is_empty())
            .map(|m| truncate_chars(&m.content, 500));
        let last_assistant = msgs
            .iter()
            .rev()
            .find(|m| m.role == "assistant" && m.kind == "text" && !m.content.trim().is_empty());
        let has_final_response = last_assistant.is_some();
        let last_progress = last_assistant.map(|m| truncate_chars(&m.content, 800));

        let mut handoff_text = format!(
            "Project: {}\nPrevious agent: {}\nSession: {}\n",
            detail
                .session
                .project_name
                .as_deref()
                .unwrap_or("(unassigned)"),
            detail.session.tool,
            detail.session.external_id,
        );
        if let Some(ref obj) = objective {
            handoff_text.push_str(&format!("\nObjective:\n{obj}\n"));
        }
        if let Some(ref prog) = last_progress {
            handoff_text.push_str(&format!("\nLast recorded assistant response:\n{prog}\n"));
        } else {
            handoff_text.push_str("\nLast recorded assistant response: None captured.\n");
        }
        if !detail.files.is_empty() {
            handoff_text.push_str("\nRecorded file targets:\n");
            for f in detail.files.iter().take(20) {
                handoff_text.push_str(&format!("- [{}] {}\n", f.action, f.path));
            }
        }
        handoff_text.push_str(
            "\nWarning: This handoff is built from synchronized transcript evidence only. Inspect the working tree and verify tests before continuing.",
        );

        Ok(Some(HandoffPreview {
            project_name: detail.session.project_name,
            tool: detail.session.tool,
            session_id: detail.session.external_id,
            title: detail.session.title,
            objective,
            last_progress,
            has_final_response,
            files: detail.files,
            withheld_count,
            handoff_text,
        }))
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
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
