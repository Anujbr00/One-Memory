//! The SQLite store. WAL mode, so agents can read while memoryd writes.
//!
//! Text goes in only as [`Redacted`] and ids only as [`SafeId`], so nothing
//! unredacted can be written by mistake.

mod forget;
mod read;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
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
pub use read::{MessageRow, SearchHit};

/// Applied in order; `PRAGMA user_version` records how many have run.
const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_init.sql"),
    include_str!("../migrations/0002_sync.sql"),
    include_str!("../migrations/0003_foundations.sql"),
];

/// The policy a stored session was written under: redaction rules, the
/// tool-output setting, and the foundation limits/tokenizer versions. A
/// mismatch hides the session until an approved reload (C25/C7).
pub fn policy_epoch(redaction_version: &str, store_tool_output: bool) -> String {
    format!(
        "{:x}",
        Sha256::digest(format!(
            "v1\0{redaction_version}\0tool_output={store_tool_output}\0limits=v1\0fts=parts1"
        ))
    )
}

pub struct Store {
    conn: Connection,
    wal: PathBuf,
    /// Temp snapshot directory behind a read-only open; removed on drop.
    snapshot: Option<PathBuf>,
}

impl Drop for Store {
    fn drop(&mut self) {
        if let Some(dir) = &self.snapshot {
            let _ = fs::remove_dir_all(dir);
        }
    }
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
    /// Line in the source file, if the adapter reported one.
    pub source_line: Option<i64>,
    /// Content block within that record, if reported.
    pub source_block: Option<i64>,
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
    /// Primary source file (redacted), for locator tracking and diagnostics.
    pub locator: Option<Redacted>,
    /// The policy this load was written under; see [`policy_epoch`].
    pub policy_epoch: String,
}

/// What is known about a stored session before deciding to reload it.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionLoadState {
    pub fingerprint: Option<String>,
    pub policy_epoch: String,
    pub quality: String,
    /// A quarantine entry withholds this session until a clean reload.
    pub quarantined: bool,
}

/// A session withheld from visible output, and why (C17, as amended).
#[derive(Debug, Clone, PartialEq)]
pub struct WithheldSession {
    pub tool: String,
    pub external_id: String,
    pub category: String,
    pub reason: String,
    pub locator: Option<String>,
    /// Unix milliseconds when first withheld, if known.
    pub since: Option<i64>,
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
            "PRAGMA synchronous = FULL;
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
            snapshot: None,
        })
    }

    /// Opens the store read-only: no migration, and no writes anywhere near
    /// the live files (C11/C12).
    ///
    /// A plain read-only WAL open creates `-shm` (and an empty `-wal`) next
    /// to the database, and `immutable=1` is approved only for clean source
    /// SQLite files, never for this live store. So the database — and the
    /// WAL, when it holds bytes — is copied to a private temp snapshot and
    /// that copy is opened read-only; the copy is dropped with the store.
    /// Callers hold a shared lock when one is present, and the copy is
    /// stat-checked across the copy so a store that changed underneath
    /// errors instead of being read torn.
    pub fn open_readonly(path: &Path) -> Result<Store> {
        let (dir, copy, wal_copy) = snapshot_copy(path)?;
        let conn = Connection::open_with_flags(&copy, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("opening {} read-only", path.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch("PRAGMA query_only = ON; PRAGMA foreign_keys = ON;")?;
        Ok(Store {
            conn,
            wal: wal_copy,
            snapshot: Some(dir),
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

    /// Adds one sync's redaction counts (by category) to the stored totals.
    pub fn add_redactions(&self, counts: &[(&str, u64)]) -> Result<()> {
        if counts.is_empty() {
            return Ok(());
        }
        let mut totals: serde_json::Map<String, Value> = self
            .state("redactions")?
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        for (category, hits) in counts {
            let entry = totals
                .entry((*category).to_string())
                .or_insert_with(|| Value::from(0u64));
            let total = entry.as_u64().unwrap_or(0) + hits;
            *entry = Value::from(total);
        }
        set_state(&self.conn, "redactions", &Value::Object(totals).to_string())
    }

    /// The stored redaction totals, busiest first; empty categories omitted.
    pub fn redaction_totals(&self) -> Result<Vec<(String, u64)>> {
        let mut totals: Vec<(String, u64)> = self
            .state("redactions")?
            .and_then(|raw| serde_json::from_str::<serde_json::Map<String, Value>>(&raw).ok())
            .map(|map| {
                map.into_iter()
                    .map(|(name, value)| (name, value.as_u64().unwrap_or(0)))
                    .collect()
            })
            .unwrap_or_default();
        totals.retain(|(_, hits)| *hits > 0);
        totals.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Ok(totals)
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

    /// Load state for the reload decision: fingerprint, policy epoch, quality
    /// and whether quarantine withholds the session.
    pub fn load_state(&self, tool: &str, session: &SafeId) -> Result<Option<SessionLoadState>> {
        let found = self
            .conn
            .query_row(
                "SELECT fingerprint, policy_epoch, quality FROM sessions
                 WHERE tool = ?1 AND external_id = ?2",
                params![tool, session.as_str()],
                |row| {
                    Ok(SessionLoadState {
                        fingerprint: row.get(0)?,
                        policy_epoch: row.get(1)?,
                        quality: row.get(2)?,
                        quarantined: false,
                    })
                },
            )
            .optional()?;
        let Some(mut state) = found else {
            return Ok(None);
        };
        state.quarantined = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM quarantine
             WHERE tool = ?1 AND session_external_id = ?2)",
            params![tool, session.as_str()],
            |row| row.get::<_, i64>(0),
        )? != 0;
        Ok(Some(state))
    }

    /// The store generation: bumped by each committed logical change, never
    /// by a true no-op. `None` before migration 0003 (read-only previews).
    pub fn generation(&self) -> Result<Option<i64>> {
        self.control_value("generation")
    }

    /// The store's own random id, stable for its lifetime. `None` pre-0003.
    pub fn store_id(&self) -> Result<Option<String>> {
        self.control_value("store_id")
    }

    fn control_value<T>(&self, column: &str) -> Result<Option<T>>
    where
        T: rusqlite::types::FromSql,
    {
        if self.schema_version()? < 3 {
            return Ok(None);
        }
        // `column` is only ever a literal from this module.
        let sql = format!("SELECT {column} FROM store_control WHERE id = 1");
        Ok(self.conn.query_row(&sql, [], |row| row.get(0)).optional()?)
    }

    /// Records a withheld session: category, bounded redacted detail and
    /// locator, the policy epoch attempted, and where the first problem was.
    /// Repeated failures of the same category bump `attempts`, never rows.
    #[allow(clippy::too_many_arguments)]
    pub fn withhold(
        &self,
        tool: &str,
        session: &SafeId,
        locator: &Redacted,
        category: &str,
        detail: &Redacted,
        epoch: &str,
        source_line: Option<i64>,
    ) -> Result<()> {
        let now = time::now();
        self.conn.execute(
            "INSERT INTO quarantine
                 (tool, session_external_id, locator, category, detail, epoch,
                  source_line, attempts, first_seen_at, last_seen_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?8)
             ON CONFLICT (tool, session_external_id, category) DO UPDATE SET
                 locator = excluded.locator,
                 detail = excluded.detail,
                 epoch = excluded.epoch,
                 source_line = excluded.source_line,
                 attempts = attempts + 1,
                 last_seen_at = excluded.last_seen_at",
            params![
                tool,
                session.as_str(),
                locator.headline(500).as_str(),
                category,
                detail.headline(500).as_str(),
                epoch,
                source_line,
                now
            ],
        )?;
        Ok(())
    }

    /// Every session withheld under `epoch` (see [`policy_epoch`]): quarantined
    /// sessions, incomplete/blocked ones, and policy mismatches — including
    /// mismatches whose source is gone. This is the one list `status` reports
    /// and the later search/MCP must report (C17, as amended).
    pub fn withheld(&self, epoch: &str) -> Result<Vec<WithheldSession>> {
        if self.schema_version()? < 3 {
            return Ok(Vec::new());
        }
        let mut out: Vec<WithheldSession> = Vec::new();
        let mut known: HashSet<(String, String)> = HashSet::new();
        {
            let mut statement = self.conn.prepare(
                "SELECT tool, session_external_id, category, detail, locator, first_seen_at
                 FROM quarantine ORDER BY tool, session_external_id, category",
            )?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, i64>(5)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (tool, external_id, category, detail, locator, first_seen) in rows {
                let external_id =
                    external_id.unwrap_or_else(|| locator.clone().unwrap_or_default());
                known.insert((tool.clone(), external_id.clone()));
                out.push(WithheldSession {
                    tool,
                    external_id,
                    category,
                    reason: detail,
                    locator,
                    since: Some(first_seen),
                });
            }
        }
        let mut statement = self.conn.prepare(
            "SELECT tool, external_id, quality, locator, ingested_at FROM sessions
             WHERE quality <> 'complete' OR policy_epoch <> ?1
             ORDER BY tool, external_id",
        )?;
        let mismatched = statement
            .query_map([epoch], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (tool, external_id, quality, locator, ingested_at) in mismatched {
            if known.contains(&(tool.clone(), external_id.clone())) {
                continue;
            }
            let (category, reason) = if quality != "complete" {
                (
                    quality.clone(),
                    format!("session is {quality}; an approved reload is needed"),
                )
            } else {
                (
                    "policy".to_string(),
                    "stored under a different policy; run `memoryd sync` to reload it".to_string(),
                )
            };
            out.push(WithheldSession {
                tool,
                external_id,
                category,
                reason,
                locator,
                since: (ingested_at > 0).then_some(ingested_at),
            });
        }
        out.sort_by(|a, b| {
            (&a.tool, &a.external_id, &a.category).cmp(&(&b.tool, &b.external_id, &b.category))
        });
        Ok(out)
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
            session: session.as_str().to_string(),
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
    pub fn redact_again(&mut self, redactor: &Redactor, store_tool_output: bool) -> Result<usize> {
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
        if changed > 0 {
            recompute_search_parts(&tx)?;
        }
        tx.execute(
            "UPDATE sessions SET redaction_version = ?1, policy_epoch = ?2",
            params![
                redactor.version(),
                policy_epoch(redactor.version(), store_tool_output)
            ],
        )?;
        set_state(&tx, "redaction_version", redactor.version())?;
        set_state(
            &tx,
            "policy_epoch",
            &policy_epoch(redactor.version(), store_tool_output),
        )?;
        if changed > 0 {
            set_state(&tx, "purge_pending", "1")?;
            bump_generation(&tx)?;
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
    session: String,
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
            source_line,
            source_block,
        } = message;
        // Derived only from the redacted body, in the same write.
        let body_hash = format!("{:x}", Sha256::digest(content.as_str()));
        let search_parts = identifier_parts(content.as_str());
        let record_key = if external_id.is_global() {
            external_id.as_str().to_string()
        } else {
            format!(
                "r-{:x}",
                Sha256::digest(format!(
                    "{}\0{}\0{}\0{}\0{body_hash}",
                    self.tool,
                    self.session,
                    source_line.unwrap_or(0),
                    source_block.unwrap_or(0)
                ))
            )
        };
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
                             created_at = ?5, undone = ?6, content = ?7,
                             search_parts = ?8, source_line = ?9, source_block = ?10,
                             body_hash = ?11, record_key = ?12
                         WHERE id = ?1",
                    )?
                    .execute(params![
                        row,
                        role.as_str(),
                        kind.as_str(),
                        tool_name,
                        created_at,
                        undone,
                        content.as_str(),
                        search_parts,
                        source_line,
                        source_block,
                        body_hash,
                        record_key
                    ])?;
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
                             tool_name, content, created_at, undone, search_parts,
                             source_line, source_block, body_hash, record_key)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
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
                        undone,
                        search_parts,
                        source_line,
                        source_block,
                        body_hash,
                        record_key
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
        // A clean complete load clears any withholding for this session.
        self.tx.execute(
            "DELETE FROM quarantine WHERE tool = ?1 AND session_external_id = ?2",
            params![self.tool, self.session],
        )?;
        self.tx.execute(
            "UPDATE sessions SET parent_external_id = ?2,
                 project_id = coalesce(project_id, ?3),
                 cwd = coalesce(cwd, ?4),
                 title = coalesce(?5, title),
                 (started_at, ended_at, message_count) =
                     (SELECT min(created_at), max(created_at), count(*)
                      FROM messages WHERE session_id = ?1),
                 content_hash = ?6, fingerprint = ?7, redaction_version = ?8, ingested_at = ?9,
                 locator = coalesce(?10, locator), policy_epoch = ?11,
                 quality = ?12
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
                time::now(),
                meta.locator.as_ref().map(Redacted::as_str),
                meta.policy_epoch,
                if meta.complete { "complete" } else { "partial" }
            ],
        )?;
        bump_generation(&self.tx)?;
        self.tx.commit()?;
        Ok(())
    }
}

/// Identity and stamps of one file, for change detection across a copy.
type Stamp = (u64, i64, i64, i64, i64, u64);

fn stamp_of(meta: &fs::Metadata) -> Stamp {
    (
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
        meta.ino(),
    )
}

fn stamp(path: &Path) -> Result<Option<Stamp>> {
    match fs::metadata(path) {
        Ok(meta) => Ok(Some(stamp_of(&meta))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Copies the database (and its WAL, when non-empty) into a fresh private
/// temp directory and returns that directory and the copy paths. The
/// originals are stat-checked before and after; a change aborts the copy.
fn snapshot_copy(path: &Path) -> Result<(PathBuf, PathBuf, PathBuf)> {
    let mut wal = OsString::from(path);
    wal.push("-wal");
    let wal_path = PathBuf::from(wal);
    let before_db = stamp(path)?.context(format!("opening {} read-only", path.display()))?;
    let before_wal = stamp(&wal_path)?;
    let wal_bytes = before_wal.map_or(0, |stamp| stamp.0);

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = loop {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "memoryd-read-{}-{n}-{}",
            std::process::id(),
            time::now()
        ));
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => break dir,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(e).with_context(|| format!("creating {}", dir.display()));
            }
        }
    };
    let copied = |dir: &Path| -> Result<(PathBuf, PathBuf)> {
        let copy = dir.join("memory.db");
        fs::copy(path, &copy).with_context(|| format!("copying {} for reading", path.display()))?;
        fs::set_permissions(&copy, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("copying {} for reading", path.display()))?;
        let wal_copy = dir.join("memory.db-wal");
        if wal_bytes > 0 {
            fs::copy(&wal_path, &wal_copy)
                .with_context(|| format!("copying {} for reading", wal_path.display()))?;
            fs::set_permissions(&wal_copy, fs::Permissions::from_mode(0o600))
                .with_context(|| format!("copying {} for reading", wal_path.display()))?;
        }
        Ok((copy, wal_copy))
    };
    let (copy, wal_copy) = match copied(&dir) {
        Ok(pair) => pair,
        Err(e) => {
            let _ = fs::remove_dir_all(&dir);
            return Err(e);
        }
    };
    let changed = stamp(path)? != Some(before_db) || stamp(&wal_path)? != before_wal;
    if changed {
        let _ = fs::remove_dir_all(&dir);
        anyhow::bail!("the store changed while it was being read; try again");
    }
    Ok((dir, copy, wal_copy))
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

/// One committed logical change. No-op paths never call this.
fn bump_generation(conn: &Connection) -> Result<()> {
    conn.execute(
        "UPDATE store_control SET generation = generation + 1 WHERE id = 1",
        [],
    )?;
    Ok(())
}

/// Identifier parts of `text` for the FTS `parts` column (C10, as amended):
/// split identifier-like runs on `_` and camelCase/acronym boundaries,
/// lowercase, deduplicate, bound. Ordinary words contribute nothing, so the
/// parts column stays small; the content column still holds the whole text.
/// Derived by callers only from redacted text.
pub(crate) fn identifier_parts(text: &str) -> String {
    const MAX_PARTS: usize = 4096;
    const MAX_BYTES: usize = 64 * 1024;
    let mut parts: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut bytes = 0usize;
    let mut run_start: Option<usize> = None;
    let mut done = false;
    // A sentinel stops the final run.
    for (at, ch) in text
        .char_indices()
        .chain(std::iter::once((text.len(), '\0')))
    {
        let ident = ch.is_ascii_alphanumeric() || ch == '_';
        if ident && run_start.is_none() {
            run_start = Some(at);
        }
        if !ident && let Some(start) = run_start.take() {
            let token = &text[start..at];
            for part in token_parts(token) {
                let part = part.to_ascii_lowercase();
                if part.len() < 2 || !seen.insert(part.clone()) {
                    continue;
                }
                bytes += part.len() + 1;
                if bytes > MAX_BYTES {
                    done = true;
                    break;
                }
                parts.push(part);
                if parts.len() >= MAX_PARTS {
                    done = true;
                    break;
                }
            }
            if done {
                break;
            }
        }
    }
    parts.join(" ")
}

/// The parts of one identifier-like token: underscore segments, each split on
/// camelCase boundaries. Empty unless the token is a multi-part identifier.
fn token_parts(token: &str) -> Vec<&str> {
    let segments: Vec<&str> = token.split('_').filter(|s| !s.is_empty()).collect();
    let mut parts = Vec::new();
    if segments.len() > 1 {
        for segment in &segments {
            parts.extend(camel_split(segment));
        }
    } else if let [only] = segments.as_slice() {
        let split = camel_split(only);
        if split.len() > 1 {
            parts.extend(split);
        }
    }
    parts
}

/// `getHTTPResponse` → `get`, `HTTP`, `Response`. Input is ASCII.
fn camel_split(segment: &str) -> Vec<&str> {
    let bytes = segment.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    for i in 1..bytes.len() {
        let prev = bytes[i - 1];
        let cur = bytes[i];
        let next = bytes.get(i + 1).copied();
        let boundary = (cur.is_ascii_uppercase())
            && (prev.is_ascii_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_ascii_uppercase() && next.is_some_and(|n| n.is_ascii_lowercase())));
        if boundary {
            parts.push(&segment[start..i]);
            start = i;
        }
    }
    parts.push(&segment[start..]);
    parts.into_iter().filter(|part| !part.is_empty()).collect()
}

/// Recomputes `search_parts` from stored content after re-redaction, so no
/// stale part of a rewritten value survives in the index.
fn recompute_search_parts(conn: &Connection) -> Result<()> {
    let rows: Vec<(i64, String)> = conn
        .prepare("SELECT id, content FROM messages ORDER BY id")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut update = conn.prepare_cached(
        "UPDATE messages SET search_parts = ?2 WHERE id = ?1 AND search_parts <> ?2",
    )?;
    for (id, content) in rows {
        update.execute(params![id, identifier_parts(&content)])?;
    }
    Ok(())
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
