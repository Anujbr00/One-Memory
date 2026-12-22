//! The SQLite store. WAL mode, so the watcher can write while agents read.

use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

use crate::paths;

/// Applied in order; `PRAGMA user_version` records how many have run.
const MIGRATIONS: &[&str] = &[include_str!("../migrations/0001_init.sql")];

pub struct Store {
    conn: Connection,
}

#[derive(Debug, Default, PartialEq)]
pub struct Counts {
    pub sources: i64,
    pub sessions: i64,
    pub projects: i64,
    pub messages: i64,
    pub summaries: i64,
    pub notes: i64,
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
        conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")?;
        migrate(&mut conn)?;
        Ok(Store { conn })
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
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
                    (SELECT count(*) FROM projects),
                    (SELECT count(*) FROM messages),
                    (SELECT count(*) FROM session_summaries),
                    (SELECT count(*) FROM notes)",
            [],
            |row| {
                Ok(Counts {
                    sources: row.get(0)?,
                    sessions: row.get(1)?,
                    projects: row.get(2)?,
                    messages: row.get(3)?,
                    summaries: row.get(4)?,
                    notes: row.get(5)?,
                })
            },
        )?;
        Ok(counts)
    }

    /// A value from the `state` table, such as the last backup time.
    pub fn state(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM state WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?)
    }
}

fn migrate(conn: &mut Connection) -> Result<()> {
    loop {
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
