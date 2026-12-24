//! Deleting sessions for good: their rows, their search index entries and the
//! bytes they leave behind. Tombstones, which are hashes, keep a later sync
//! from bringing them back.

use std::collections::HashSet;
use std::fs;
use std::time::{Duration, Instant};

use anyhow::Result;
use rusqlite::{Connection, TransactionBehavior, params};

use super::{Store, bump_generation, set_state, tombstone};
use crate::time;

#[derive(Debug, Clone, PartialEq)]
pub struct SessionInfo {
    /// The row id in this database.
    pub row: i64,
    pub tool: String,
    pub external_id: String,
    pub parent_external_id: Option<String>,
    pub cwd: Option<String>,
    /// The repository root.
    pub project: Option<String>,
    pub title: Option<String>,
    pub started_at: Option<i64>,
    pub messages: i64,
}

#[derive(Debug, Default, PartialEq)]
pub struct Forgotten {
    pub sessions: usize,
    pub messages: i64,
    /// True when a reader's snapshot kept deleted text in the store files:
    /// the deletion is committed, but the bytes stay until a later purge
    /// (the next sync) can truncate the log. `status` shows it meanwhile.
    pub purge_pending: bool,
}

/// How long a purge waits for a busy reader to finish its read before
/// leaving the bytes for the next sync. A `serve` between calls holds no
/// read, so the first attempt already purges everything.
const PURGE_WAIT: Duration = Duration::from_secs(3);

/// `rows` and every subagent below them.
pub fn with_subagents(all: &[SessionInfo], rows: &[i64]) -> Vec<i64> {
    let mut chosen: HashSet<i64> = rows.iter().copied().collect();
    loop {
        let parents: HashSet<(&str, &str)> = all
            .iter()
            .filter(|s| chosen.contains(&s.row))
            .map(|s| (s.tool.as_str(), s.external_id.as_str()))
            .collect();
        let before = chosen.len();
        for session in all {
            if let Some(parent) = &session.parent_external_id
                && parents.contains(&(session.tool.as_str(), parent.as_str()))
            {
                chosen.insert(session.row);
            }
        }
        if chosen.len() == before {
            break;
        }
    }
    let mut chosen: Vec<i64> = chosen.into_iter().collect();
    chosen.sort_unstable();
    chosen
}

impl Store {
    /// Every stored session, newest first.
    pub fn sessions(&self) -> Result<Vec<SessionInfo>> {
        let mut statement = self.conn.prepare(
            "SELECT s.id, s.tool, s.external_id, s.parent_external_id, s.cwd,
                    p.identity_key, s.title, s.started_at, s.message_count
             FROM sessions s LEFT JOIN projects p ON p.id = s.project_id
             ORDER BY s.started_at DESC, s.id DESC",
        )?;
        let sessions = statement
            .query_map([], |row| {
                let project: Option<String> = row.get(5)?;
                Ok(SessionInfo {
                    row: row.get(0)?,
                    tool: row.get(1)?,
                    external_id: row.get(2)?,
                    parent_external_id: row.get(3)?,
                    cwd: row.get(4)?,
                    project: project.and_then(|key| key.strip_prefix("path:").map(str::to_string)),
                    title: row.get(6)?,
                    started_at: row.get(7)?,
                    messages: row.get(8)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(sessions)
    }

    /// Sessions other than `rows` that hold copies of their messages: forks and
    /// resumed sessions copy history.
    pub fn sharing(&self, rows: &[i64]) -> Result<Vec<i64>> {
        // Bound parameters, no temp table: this runs on the read-only preview
        // connection too, where an immutable open refuses temp writes.
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; rows.len()].join(",");
        let sql = format!(
            "SELECT DISTINCT other.session_id
             FROM messages AS mine
             JOIN messages AS other ON other.external_id = mine.external_id
             WHERE mine.session_id IN ({marks})
               AND mine.external_id NOT LIKE '~%'
               AND other.session_id NOT IN ({marks})
             ORDER BY other.session_id"
        );
        let mut statement = self.conn.prepare(&sql)?;
        let found = statement
            .query_map(
                rusqlite::params_from_iter(rows.iter().copied().chain(rows.iter().copied())),
                |row| row.get(0),
            )?
            .collect::<rusqlite::Result<_>>()?;
        Ok(found)
    }

    /// Deletes these sessions, leaving hashed tombstones, and purges the bytes.
    pub fn forget(&mut self, rows: &[i64]) -> Result<Forgotten> {
        let now = time::now();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        choose(&tx, rows)?;

        let mut hashes = Vec::new();
        {
            let mut sessions = tx.prepare(
                "SELECT tool, external_id FROM sessions WHERE id IN (SELECT id FROM temp.chosen)",
            )?;
            let mut found = sessions.query([])?;
            while let Some(row) = found.next()? {
                let (tool, id): (String, String) = (row.get(0)?, row.get(1)?);
                hashes.push(tombstone("session", &tool, &id));
            }
            // Messages that stay in a session being kept may be copied again;
            // only those gone for good are blocked.
            let mut messages = tx.prepare(
                "SELECT s.tool, m.external_id
                 FROM messages m JOIN sessions s ON s.id = m.session_id
                 WHERE m.session_id IN (SELECT id FROM temp.chosen)
                   AND m.external_id NOT LIKE '~%'
                   AND NOT EXISTS (SELECT 1 FROM messages k
                                   WHERE k.external_id = m.external_id
                                     AND k.session_id NOT IN (SELECT id FROM temp.chosen))",
            )?;
            let mut found = messages.query([])?;
            while let Some(row) = found.next()? {
                let (tool, id): (String, String) = (row.get(0)?, row.get(1)?);
                hashes.push(tombstone("message", &tool, &id));
            }
            let mut insert = tx
                .prepare("INSERT OR IGNORE INTO tombstones (hash, forgotten_at) VALUES (?1, ?2)")?;
            for hash in &hashes {
                insert.execute(params![hash, now])?;
            }
        }
        let messages = tx.query_row(
            "SELECT count(*) FROM messages WHERE session_id IN (SELECT id FROM temp.chosen)",
            [],
            |row| row.get(0),
        )?;
        tx.execute(
            "DELETE FROM quarantine WHERE EXISTS
                 (SELECT 1 FROM sessions s
                  WHERE s.tool = quarantine.tool
                    AND s.external_id = quarantine.session_external_id
                    AND s.id IN (SELECT id FROM temp.chosen))",
            [],
        )?;
        bump_generation(&tx)?;
        tx.execute(
            "DELETE FROM project_summaries WHERE project_id IN
                 (SELECT project_id FROM sessions WHERE id IN (SELECT id FROM temp.chosen))",
            [],
        )?;
        let sessions = tx.execute(
            "DELETE FROM sessions WHERE id IN (SELECT id FROM temp.chosen)",
            [],
        )?;
        // Paths and names that only the forgotten sessions used go too.
        tx.execute_batch(
            "DELETE FROM sources WHERE id NOT IN (SELECT source_id FROM session_sources);
             DELETE FROM projects WHERE id NOT IN
                 (SELECT project_id FROM sessions WHERE project_id IS NOT NULL
                  UNION SELECT project_id FROM notes);
             DELETE FROM entities WHERE id NOT IN (SELECT entity_id FROM entity_mentions);",
        )?;
        set_state(&tx, "purge_pending", "1")?;
        tx.commit()?;
        let purge_pending = !self.purge()?;
        Ok(Forgotten {
            sessions,
            messages,
            purge_pending,
        })
    }

    /// Whether deleted text may still be in the database files.
    pub fn purge_pending(&self) -> Result<bool> {
        Ok(self.state("purge_pending")?.is_some())
    }

    /// Removes deleted text from the files: `secure_delete` zeroes freed
    /// pages as rows go, FTS `optimize` merges the index segments, and the
    /// WAL is truncated and checked empty. No automatic `VACUUM` (C9): the
    /// byte-scan tests prove forgotten text is gone from the database, FTS
    /// and WAL files without rewriting the whole database.
    ///
    /// Returns whether the purge completed. While a reader holds a snapshot
    /// taken before the deletion, the log cannot be truncated past it, so
    /// the pre-deletion pages stay in the database file (and any frames
    /// still in the WAL) until the reader lets go; the purge then returns
    /// `false` with `purge_pending` still set, for the next sync to finish.
    /// A brief read is waited out here, so purge usually completes at once.
    pub fn purge(&mut self) -> Result<bool> {
        self.conn.execute_batch(
            "INSERT INTO messages_fts (messages_fts) VALUES ('optimize');
             INSERT INTO memory_fts (memory_fts) VALUES ('optimize');",
        )?;
        let deadline = Instant::now() + PURGE_WAIT;
        loop {
            let busy: i64 = self
                .conn
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
            let left = fs::metadata(&self.wal).map_or(0, |meta| meta.len());
            if busy == 0 && left == 0 {
                self.conn
                    .execute("DELETE FROM state WHERE key = 'purge_pending'", [])?;
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Puts `rows` in a temporary table, for `IN` clauses.
fn choose(conn: &Connection, rows: &[i64]) -> Result<()> {
    conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS chosen (id INTEGER PRIMARY KEY);
         DELETE FROM temp.chosen;",
    )?;
    let mut insert = conn.prepare("INSERT OR IGNORE INTO temp.chosen (id) VALUES (?1)")?;
    for row in rows {
        insert.execute([row])?;
    }
    Ok(())
}
