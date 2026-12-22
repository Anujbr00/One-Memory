//! The SQLite store. WAL mode, so agents can read while memoryd writes.
//!
//! Text goes in only as [`Redacted`] and ids only as [`SafeId`], so nothing
//! unredacted can be written by mistake.

mod forget;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::adapters::{Action, Kind, Role};
use crate::paths;
use crate::redact::{Redacted, Redactor, SafeId};
use crate::time;

pub use forget::{Forgotten, SessionInfo, with_subagents};

/// Applied in order; `PRAGMA user_version` records how many have run.
const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_init.sql"),
    include_str!("../migrations/0002_sync.sql"),
];

pub struct Store {
    conn: Connection,
    wal: PathBuf,
}

#[derive(Debug, Default, PartialEq)]
pub struct Counts {
    pub sources: i64,
    pub sessions: i64,
    /// Sessions with a parent; they are counted in `sessions` too.
    pub subagents: i64,
    pub projects: i64,
    pub messages: i64,
    pub summaries: i64,
    pub notes: i64,
}

/// A message ready to be written.
pub struct NewMessage {
    pub external_id: SafeId,
    pub role: Role,
    pub kind: Kind,
    pub tool_name: Option<Redacted>,
    pub content: Redacted,
    pub created_at: Option<i64>,
    pub undone: bool,
}

/// What is known about a session once all of it has been written.
pub struct SessionMeta {
    pub parent: Option<SafeId>,
    pub title: Option<Redacted>,
    pub cwd: Option<Redacted>,
    /// The root of the repository it started in.
    pub project: Option<Redacted>,
    pub fingerprint: String,
    pub redaction_version: String,
    /// False when records were skipped: a message's absence then proves nothing.
    pub complete: bool,
}

impl Store {
    /// Opens or creates the database. It holds private code and conversations,
    /// so new files are owner-only.
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(dir) = path.parent() {
            paths::create_private_dir(dir)
                .with_context(|| format!("creating {}", dir.display()))?;
        }
        // Create the file ourselves; SQLite gives -wal and -shm the same mode.
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("creating {}", path.display()))?;
        let mut conn =
            Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        ensure!(mode == "wal", "could not enable WAL mode (got {mode})");
        // Temporary data stays in memory rather than in files elsewhere.
        conn.execute_batch(
            "PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA temp_store = MEMORY;",
        )?;
        // Overwrite deleted text with zeros.
        conn.pragma_update(None, "secure_delete", true)?;
        migrate(&mut conn)?;
        let mut wal = OsString::from(path);
        wal.push("-wal");
        Ok(Store {
            conn,
            wal: wal.into(),
        })
    }

    pub fn schema_version(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?)
    }

    pub fn counts(&self) -> Result<Counts> {
        let counts = self.conn.query_row(
            "SELECT (SELECT count(*) FROM sources),
                    (SELECT count(*) FROM sessions),
                    (SELECT count(*) FROM sessions WHERE parent_external_id IS NOT NULL),
                    (SELECT count(*) FROM projects),
                    (SELECT count(*) FROM messages),
                    (SELECT count(*) FROM session_summaries),
                    (SELECT count(*) FROM notes)",
            [],
            |row| {
                Ok(Counts {
                    sources: row.get(0)?,
                    sessions: row.get(1)?,
                    subagents: row.get(2)?,
                    projects: row.get(3)?,
                    messages: row.get(4)?,
                    summaries: row.get(5)?,
                    notes: row.get(6)?,
                })
            },
        )?;
        Ok(counts)
    }

    /// A value from the `state` table, such as the last sync time.
    pub fn state(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM state WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?)
    }

    pub fn set_state(&self, key: &str, value: &Redacted) -> Result<()> {
        set_state(&self.conn, key, value.as_str())
    }

    /// Whether `forget` removed this session.
    pub fn is_forgotten(&self, tool: &str, session: &SafeId) -> Result<bool> {
        tombstoned(&self.conn, "session", tool, session)
    }

    /// The fingerprint the session was last loaded with.
    pub fn fingerprint(&self, tool: &str, session: &SafeId) -> Result<Option<String>> {
        let found: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT fingerprint FROM sessions WHERE tool = ?1 AND external_id = ?2",
                params![tool, session.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.flatten())
    }

    /// Starts writing a session. Nothing changes until the writer finishes.
    pub fn session_writer<'a>(
        &'a mut self,
        tool: &'a str,
        session: &SafeId,
    ) -> Result<SessionWriter<'a>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = tx.query_row(
            "INSERT INTO sessions (tool, external_id, content_hash, ingested_at)
             VALUES (?1, ?2, '', 0)
             ON CONFLICT (tool, external_id) DO UPDATE SET tool = excluded.tool
             RETURNING id",
            params![tool, session.as_str()],
            |row| row.get(0),
        )?;
        let next_seq = tx.query_row(
            "SELECT coalesce(max(seq) + 1, 0) FROM messages WHERE session_id = ?1",
            [id],
            |row| row.get(0),
        )?;
        Ok(SessionWriter {
            tx,
            tool,
            id,
            next_seq,
            seen: HashSet::new(),
            content: Sha256::new(),
        })
    }

    /// Records that a file could not be read. `error` names positions only.
    pub fn record_failure(
        &self,
        tool: &str,
        path: &Redacted,
        adapter_version: u32,
        error: &Redacted,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sources
                 (tool, path, stat_signature, adapter_version, status, error, first_seen_at)
             VALUES (?1, ?2, '', ?3, 'error', ?4, ?5)
             ON CONFLICT (tool, path) DO UPDATE SET status = 'error', error = excluded.error",
            params![
                tool,
                path.as_str(),
                adapter_version,
                error.as_str(),
                time::now()
            ],
        )?;
        Ok(())
    }

    /// Forgets earlier failures of `tool`; whatever still fails is recorded again.
    pub fn clear_failures(&self, tool: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM sources WHERE tool = ?1 AND status = 'error'
                 AND id NOT IN (SELECT source_id FROM session_sources)",
            [tool],
        )?;
        self.conn.execute(
            "UPDATE sources SET status = 'ok', error = NULL WHERE tool = ?1 AND status = 'error'",
            [tool],
        )?;
        Ok(())
    }

    /// Files that could not be read, or only partly, with why.
    pub fn problems(&self) -> Result<Vec<(String, String)>> {
        let mut statement = self
            .conn
            .prepare("SELECT path, error FROM sources WHERE error IS NOT NULL ORDER BY path")?;
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Puts everything already stored through the current rules, which works
    /// when the source files are long gone. Returns the number of values
    /// changed; if any, a purge is left pending.
    pub fn redact_again(&mut self, redactor: &Redactor) -> Result<usize> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let text = |old: &str| redactor.text(old);
        // Tool arguments are JSON, redacted by field name as well.
        let json = |old: &str| match serde_json::from_str::<Value>(old) {
            Ok(value) => redactor.json(&value),
            Err(_) => redactor.text(old),
        };
        let mut changed = rewrite(&tx, "messages", "content", "kind = 'tool_call'", json)?;
        changed += rewrite(&tx, "messages", "content", "kind <> 'tool_call'", text)?;
        changed += rewrite(&tx, "messages", "tool_name", "true", text)?;
        changed += rewrite(&tx, "sessions", "title", "true", text)?;
        changed += rewrite(&tx, "sessions", "cwd", "true", text)?;
        changed += rewrite(&tx, "sources", "path", "true", text)?;
        changed += rewrite(&tx, "sources", "error", "true", text)?;
        changed += rewrite_projects(&tx, redactor)?;
        changed += rewrite_session_files(&tx, redactor)?;
        tx.execute(
            "UPDATE sessions SET redaction_version = ?1",
            [redactor.version()],
        )?;
        set_state(&tx, "redaction_version", redactor.version())?;
        if changed > 0 {
            set_state(&tx, "purge_pending", "1")?;
        }
        tx.commit()?;
        Ok(changed)
    }
}

/// Writes one session in one transaction: dropped unfinished, it leaves no
/// change behind.
pub struct SessionWriter<'a> {
    tx: Transaction<'a>,
    tool: &'a str,
    id: i64,
    next_seq: i64,
    seen: HashSet<i64>,
    content: Sha256,
}

impl SessionWriter<'_> {
    /// Adds the message, or updates it if the session has one with its id.
    /// Returns false for a message that `forget` removed, which stays out.
    pub fn message(&mut self, message: NewMessage) -> Result<bool> {
        let NewMessage {
            external_id,
            role,
            kind,
            tool_name,
            content,
            created_at,
            undone,
        } = message;
        for part in [role.as_str(), kind.as_str(), content.as_str()] {
            self.content.update(part);
            self.content.update([0]);
        }
        let tool_name = tool_name.as_ref().map(Redacted::as_str);
        let existing: Option<i64> = self
            .tx
            .prepare_cached("SELECT id FROM messages WHERE session_id = ?1 AND external_id = ?2")?
            .query_row(params![self.id, external_id.as_str()], |row| row.get(0))
            .optional()?;
        let row = match existing {
            Some(row) => {
                self.tx
                    .prepare_cached(
                        "UPDATE messages SET role = ?2, kind = ?3, tool_name = ?4,
                             created_at = ?5, undone = ?6
                         WHERE id = ?1",
                    )?
                    .execute(params![
                        row,
                        role.as_str(),
                        kind.as_str(),
                        tool_name,
                        created_at,
                        undone
                    ])?;
                self.tx
                    .prepare_cached(
                        "UPDATE messages SET content = ?2 WHERE id = ?1 AND content <> ?2",
                    )?
                    .execute(params![row, content.as_str()])?;
                row
            }
            None => {
                // A fork or resume can carry a forgotten message back.
                if external_id.is_global()
                    && tombstoned(&self.tx, "message", self.tool, &external_id)?
                {
                    return Ok(false);
                }
                self.tx
                    .prepare_cached(
                        "INSERT INTO messages (session_id, seq, external_id, role, kind,
                             tool_name, content, created_at, undone)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    )?
                    .execute(params![
                        self.id,
                        self.next_seq,
                        external_id.as_str(),
                        role.as_str(),
                        kind.as_str(),
                        tool_name,
                        content.as_str(),
                        created_at,
                        undone
                    ])?;
                self.next_seq += 1;
                self.tx.last_insert_rowid()
            }
        };
        self.seen.insert(row);
        Ok(true)
    }

    /// Records a file a tool call touched.
    pub fn file(&mut self, path: &Redacted, action: Action) -> Result<()> {
        self.tx
            .prepare_cached(
                "INSERT OR IGNORE INTO session_files (session_id, path, action) VALUES (?1, ?2, ?3)",
            )?
            .execute(params![self.id, path.as_str(), action.as_str()])?;
        Ok(())
    }

    /// Records a file the session was read from.
    pub fn source(
        &mut self,
        path: &Redacted,
        signature: &str,
        adapter_version: u32,
        note: Option<&Redacted>,
    ) -> Result<()> {
        let source: i64 = self.tx.query_row(
            "INSERT INTO sources (tool, path, stat_signature, adapter_version, status, error,
                 first_seen_at, ingested_at)
             VALUES (?1, ?2, ?3, ?4, 'ok', ?5, ?6, ?6)
             ON CONFLICT (tool, path) DO UPDATE SET
                 stat_signature = excluded.stat_signature,
                 adapter_version = excluded.adapter_version,
                 status = 'ok', error = excluded.error, ingested_at = excluded.ingested_at
             RETURNING id",
            params![
                self.tool,
                path.as_str(),
                signature,
                adapter_version,
                note.map(Redacted::as_str),
                time::now()
            ],
            |row| row.get(0),
        )?;
        self.tx.execute(
            "INSERT OR IGNORE INTO session_sources (session_id, source_id) VALUES (?1, ?2)",
            [self.id, source],
        )?;
        Ok(())
    }

    /// Completes the session and commits.
    pub fn finish(self, meta: &SessionMeta) -> Result<()> {
        if meta.complete {
            // What the tool no longer has is kept, and marked.
            let shown: Vec<i64> = self
                .tx
                .prepare("SELECT id FROM messages WHERE session_id = ?1 AND undone = 0")?
                .query_map([self.id], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for row in shown.iter().filter(|row| !self.seen.contains(*row)) {
                self.tx
                    .prepare_cached("UPDATE messages SET undone = 1 WHERE id = ?1")?
                    .execute([row])?;
            }
        }
        let project = match &meta.project {
            Some(root) => Some(project_id(&self.tx, root)?),
            None => None,
        };
        let content_hash = format!("{:x}", self.content.finalize());
        self.tx.execute(
            "UPDATE sessions SET parent_external_id = ?2,
                 project_id = coalesce(project_id, ?3),
                 cwd = coalesce(cwd, ?4),
                 title = coalesce(?5, title),
                 (started_at, ended_at, message_count) =
                     (SELECT min(created_at), max(created_at), count(*)
                      FROM messages WHERE session_id = ?1),
                 content_hash = ?6, fingerprint = ?7, redaction_version = ?8, ingested_at = ?9
             WHERE id = ?1",
            params![
                self.id,
                meta.parent.as_ref().map(SafeId::as_str),
                project,
                meta.cwd.as_ref().map(Redacted::as_str),
                meta.title.as_ref().map(Redacted::as_str),
                content_hash,
                meta.fingerprint,
                meta.redaction_version,
                time::now()
            ],
        )?;
        self.tx.commit()?;
        Ok(())
    }
}

fn set_state(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO state (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

fn project_id(conn: &Connection, root: &Redacted) -> Result<i64> {
    let root = root.as_str();
    let name = Path::new(root)
        .file_name()
        .map_or_else(|| root.into(), |name| name.to_string_lossy());
    let id = conn.query_row(
        "INSERT INTO projects (identity_key, name, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?3)
         ON CONFLICT (identity_key) DO UPDATE SET updated_at = excluded.updated_at
         RETURNING id",
        params![format!("path:{root}"), name, time::now()],
        |row| row.get(0),
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO project_paths (path, project_id) VALUES (?1, ?2)",
        params![root, id],
    )?;
    Ok(id)
}

/// The tombstone of a session or message: a hash, so it holds no text.
fn tombstone(kind: &str, tool: &str, id: &str) -> String {
    format!("{:x}", Sha256::digest(format!("{kind}\0{tool}\0{id}")))
}

fn tombstoned(conn: &Connection, kind: &str, tool: &str, id: &SafeId) -> Result<bool> {
    let found = conn
        .prepare_cached("SELECT 1 FROM tombstones WHERE hash = ?1")?
        .exists([tombstone(kind, tool, id.as_str())])?;
    Ok(found)
}

/// Redacts one column of a table with an integer `id`, a batch at a time.
fn rewrite(
    conn: &Connection,
    table: &str,
    column: &str,
    filter: &str,
    redact: impl Fn(&str) -> Redacted,
) -> Result<usize> {
    let select = format!(
        "SELECT id, {column} FROM {table}
         WHERE id > ?1 AND {column} IS NOT NULL AND {filter} ORDER BY id LIMIT 500"
    );
    let update = format!("UPDATE OR REPLACE {table} SET {column} = ?2 WHERE id = ?1");
    let mut changed = 0;
    let mut last = 0;
    loop {
        let rows: Vec<(i64, String)> = conn
            .prepare(&select)?
            .query_map([last], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let Some(&(end, _)) = rows.last() else {
            return Ok(changed);
        };
        last = end;
        for (id, old) in rows {
            let new = redact(&old);
            if new.as_str() != old {
                changed += conn.execute(&update, params![id, new.as_str()])?;
            }
        }
    }
}

/// Projects whose paths change under new rules, merging any that become equal.
fn rewrite_projects(conn: &Connection, redactor: &Redactor) -> Result<usize> {
    let projects: Vec<(i64, String, String)> = conn
        .prepare("SELECT id, identity_key, name FROM projects")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut changed = 0;
    for (id, key, name) in projects {
        let Some(root) = key.strip_prefix("path:") else {
            continue;
        };
        let new_key = format!("path:{}", redactor.text(root).as_str());
        let new_name = redactor.text(&name);
        if new_key == key && new_name.as_str() == name {
            continue;
        }
        changed += 1;
        let same: Option<i64> = conn
            .query_row(
                "SELECT id FROM projects WHERE identity_key = ?1 AND id <> ?2",
                params![new_key, id],
                |row| row.get(0),
            )
            .optional()?;
        match same {
            Some(other) => {
                conn.execute(
                    "UPDATE sessions SET project_id = ?2 WHERE project_id = ?1",
                    [id, other],
                )?;
                conn.execute("DELETE FROM projects WHERE id = ?1", [id])?;
            }
            None => {
                conn.execute(
                    "UPDATE projects SET identity_key = ?2, name = ?3 WHERE id = ?1",
                    params![id, new_key, new_name.as_str()],
                )?;
            }
        }
    }
    let paths: Vec<(String, i64)> = conn
        .prepare("SELECT path, project_id FROM project_paths")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (path, project) in paths {
        let new = redactor.text(&path);
        if new.as_str() != path {
            changed += conn.execute("DELETE FROM project_paths WHERE path = ?1", [&path])?;
            conn.execute(
                "INSERT OR IGNORE INTO project_paths (path, project_id) VALUES (?1, ?2)",
                params![new.as_str(), project],
            )?;
        }
    }
    Ok(changed)
}

fn rewrite_session_files(conn: &Connection, redactor: &Redactor) -> Result<usize> {
    let files: Vec<(i64, String, String)> = conn
        .prepare("SELECT session_id, path, action FROM session_files")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut changed = 0;
    for (session, path, action) in files {
        let new = redactor.text(&path);
        if new.as_str() != path {
            changed += conn.execute(
                "DELETE FROM session_files WHERE session_id = ?1 AND path = ?2 AND action = ?3",
                params![session, path, action],
            )?;
            conn.execute(
                "INSERT OR IGNORE INTO session_files (session_id, path, action) VALUES (?1, ?2, ?3)",
                params![session, new.as_str(), action],
            )?;
        }
    }
    Ok(changed)
}

fn migrate(conn: &mut Connection) -> Result<()> {
    loop {
        // Checked first without the write lock, which a running sync may hold.
        let current: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if usize::try_from(current) == Ok(MIGRATIONS.len()) {
            return Ok(());
        }
        // IMMEDIATE, so two processes starting at once don't both migrate.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let applied = usize::try_from(version).context("negative schema version")?;
        ensure!(
            applied <= MIGRATIONS.len(),
            "database schema v{version} is newer than this memoryd (v{}); upgrade memoryd",
            MIGRATIONS.len()
        );
        let Some(sql) = MIGRATIONS.get(applied) else {
            return Ok(());
        };
        tx.execute_batch(sql)
            .with_context(|| format!("migration {}", applied + 1))?;
        tx.pragma_update(None, "user_version", version + 1)?;
        tx.commit()?;
    }
}
