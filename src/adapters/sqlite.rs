//! Reading another tool's SQLite database without changing it. The database
//! adapters (stage 2C) read through [`read`].
//!
//! A plain read-only open of a cleanly closed WAL database creates an empty
//! `-wal` beside it. So with no `-wal`, the database is opened `immutable`,
//! which writes nothing but also ignores writers: the files are checked before
//! and after, and a read during which anything changed is thrown away and redone
//! with `mode=ro`. A database in use is read with `mode=ro`, which may create or
//! update its `-shm` file, SQLite's scratch index.

use std::ffi::OsString;
use std::fmt::Write;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use rusqlite::{Connection, ErrorCode, OpenFlags};

/// File times advance in ticks, so a second write within one tick leaves the
/// modification time as it was. A database written this recently is given this
/// long before it is trusted.
const SETTLE: Duration = Duration::from_millis(50);
const RETRIES: u32 = 50;

/// How a read was done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Immutable,
    ReadOnly,
}

/// Runs `query` on a consistent view of the database at `path`.
///
/// `query` can run twice, and what it saw the first time is then discarded, so
/// it must not do anything but return its result.
pub fn read<T>(path: &Path, mut query: impl FnMut(&Connection) -> Result<T>) -> Result<(T, Mode)> {
    if let Some(before) = quiet(path)? {
        let result = attempt(path, "immutable=1", &mut query);
        // A failure with nothing changed is a real one. A failure after a
        // change may be a torn read, so it is retried like any other.
        if Files::look(path)? == before {
            return result.map(|value| (value, Mode::Immutable));
        }
    }
    for _ in 0..RETRIES {
        match attempt(path, "mode=ro", &mut query) {
            // A writer opening or closing can get in the way for a moment.
            Err(e) if is_transient(&e) => thread::sleep(Duration::from_millis(20)),
            result => return result.map(|value| (value, Mode::ReadOnly)),
        }
    }
    attempt(path, "mode=ro", &mut query).map(|value| (value, Mode::ReadOnly))
}

/// The state of the files, if no one appears to be writing.
fn quiet(path: &Path) -> Result<Option<Files>> {
    let mut files = Files::look(path)?;
    if files.has_log() {
        return Ok(None);
    }
    if let Some(age) = files.age()
        && age < SETTLE
    {
        thread::sleep(SETTLE - age);
        files = Files::look(path)?;
        if files.has_log() || files.age().is_some_and(|age| age < SETTLE) {
            return Ok(None);
        }
    }
    Ok(Some(files))
}

#[derive(Debug, PartialEq)]
struct Files {
    db: State,
    wal: Option<State>,
    journal: Option<State>,
}

#[derive(Debug, PartialEq)]
struct State {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Files {
    fn look(path: &Path) -> Result<Files> {
        let state = |path: &Path| -> io::Result<Option<State>> {
            match fs::metadata(path) {
                Ok(m) => Ok(Some(State {
                    device: m.dev(),
                    inode: m.ino(),
                    size: m.size(),
                    modified: (m.mtime(), m.mtime_nsec()),
                    changed: (m.ctime(), m.ctime_nsec()),
                })),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            }
        };
        let context = || format!("reading {}", path.display());
        Ok(Files {
            db: state(path)
                .with_context(context)?
                .with_context(|| format!("{} does not exist", path.display()))?,
            wal: state(&beside(path, "-wal")).with_context(context)?,
            journal: state(&beside(path, "-journal")).with_context(context)?,
        })
    }

    /// A non-empty `-wal` (or rollback journal) means the database file alone
    /// isn't the whole truth.
    fn has_log(&self) -> bool {
        [&self.wal, &self.journal]
            .into_iter()
            .flatten()
            .any(|log| log.size > 0)
    }

    /// Time since the database file was last written.
    fn age(&self) -> Option<Duration> {
        let (seconds, nanos) = self.db.modified;
        let modified = Duration::new(u64::try_from(seconds).ok()?, u32::try_from(nanos).ok()?);
        SystemTime::now().duration_since(UNIX_EPOCH + modified).ok()
    }
}

/// `path` with `suffix` appended to its file name.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(suffix);
    PathBuf::from(name)
}

fn attempt<T>(
    path: &Path,
    parameter: &str,
    query: &mut impl FnMut(&Connection) -> Result<T>,
) -> Result<T> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(uri(path, parameter), flags)
        .with_context(|| format!("opening {}", path.display()))?;
    conn.busy_timeout(Duration::from_secs(5))?;
    // One transaction, so every statement in `query` sees the same data.
    let transaction = conn.unchecked_transaction()?;
    let value = query(&transaction)?;
    transaction.commit()?;
    Ok(value)
}

fn uri(path: &Path, parameter: &str) -> String {
    let mut uri = String::from("file:");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri.push('?');
    uri.push_str(parameter);
    uri
}

fn is_transient(error: &anyhow::Error) -> bool {
    matches!(
        error
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code),
        Some(
            ErrorCode::DatabaseBusy
                | ErrorCode::DatabaseLocked
                | ErrorCode::CannotOpen
                | ErrorCode::FileLockingProtocolFailed
        )
    )
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    use super::*;

    /// A WAL database holding one row, closed cleanly.
    fn database() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        // A space and a `?` check that the path survives being put in a URI.
        let path = dir.path().join("a tool?.db");
        let conn = writer(&path);
        conn.execute_batch("CREATE TABLE t (n INTEGER); INSERT INTO t VALUES (1)")
            .unwrap();
        drop(conn);
        assert!(!beside(&path, "-wal").exists());
        (dir, path)
    }

    fn writer(path: &Path) -> Connection {
        let conn = Connection::open(path).unwrap();
        conn.busy_timeout(Duration::from_secs(5)).unwrap();
        conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))
            .unwrap();
        conn
    }

    fn add_row(conn: &Connection) {
        conn.execute("INSERT INTO t VALUES (2)", []).unwrap();
    }

    fn rows(conn: &Connection) -> Result<i64> {
        Ok(conn.query_row("SELECT count(*) FROM t", [], |row| row.get(0))?)
    }

    #[test]
    fn a_closed_database_is_read_without_writing_anything() {
        let (_dir, path) = database();
        let before = fs::read(&path).unwrap();
        assert_eq!(read(&path, rows).unwrap(), (1, Mode::Immutable));
        assert!(!beside(&path, "-wal").exists());
        assert!(!beside(&path, "-shm").exists());
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn a_write_during_the_read_discards_it() {
        let (_dir, path) = database();
        let mut open = None;
        let mut seen = Vec::new();
        let result = read(&path, |conn| {
            if seen.is_empty() {
                let other = writer(&path);
                add_row(&other);
                open = Some(other);
            }
            let n = rows(conn)?;
            seen.push(n);
            Ok(n)
        })
        .unwrap();
        assert_eq!(result, (2, Mode::ReadOnly));
        // The immutable read missed the new row, so it had to be thrown away.
        assert_eq!(seen, [1, 2]);
    }

    #[test]
    fn a_writer_that_comes_and_goes_during_the_read_is_noticed() {
        let (_dir, path) = database();
        let mut calls = 0;
        let result = read(&path, |conn| {
            calls += 1;
            if calls == 1 {
                // Closing checkpoints into the database and removes the -wal.
                add_row(&writer(&path));
                assert!(!beside(&path, "-wal").exists());
            }
            rows(conn)
        })
        .unwrap();
        assert_eq!((result, calls), ((2, Mode::ReadOnly), 2));
    }

    #[test]
    fn rows_still_in_the_wal_are_read_and_the_wal_is_untouched() {
        let (_dir, path) = database();
        let open = writer(&path);
        add_row(&open);
        let wal = fs::read(beside(&path, "-wal")).unwrap();
        let db = fs::read(&path).unwrap();
        assert!(!wal.is_empty());
        assert_eq!(read(&path, rows).unwrap(), (2, Mode::ReadOnly));
        assert_eq!(fs::read(beside(&path, "-wal")).unwrap(), wal);
        assert_eq!(fs::read(&path).unwrap(), db);
    }

    #[test]
    fn a_crashed_writers_wal_is_read_without_being_changed() {
        let (dir, path) = database();
        let open = writer(&path);
        add_row(&open);
        // What a crash leaves behind: the database and its -wal, no -shm.
        let copy = dir.path().join("crashed.db");
        fs::copy(&path, &copy).unwrap();
        fs::copy(beside(&path, "-wal"), beside(&copy, "-wal")).unwrap();
        let wal = fs::read(beside(&copy, "-wal")).unwrap();
        let db = fs::read(&copy).unwrap();

        assert_eq!(read(&copy, rows).unwrap(), (2, Mode::ReadOnly));
        assert_eq!(fs::read(beside(&copy, "-wal")).unwrap(), wal);
        assert_eq!(fs::read(&copy).unwrap(), db);
    }

    #[test]
    fn a_missing_database_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("none.db");
        assert!(read(&path, rows).is_err());
        assert!(!path.exists());
    }

    /// Another thread moves money between two accounts, opening and closing the
    /// database as a tool would. Every read must see a whole transaction.
    #[test]
    fn reads_stay_consistent_while_another_thread_writes() {
        let (_dir, path) = database();
        let setup = writer(&path);
        setup
            .execute_batch(
                "CREATE TABLE account (id INTEGER PRIMARY KEY, balance INTEGER);
                 INSERT INTO account VALUES (1, 0), (2, 0);
                 CREATE TABLE log (id INTEGER PRIMARY KEY, padding BLOB);",
            )
            .unwrap();
        drop(setup);

        let done = AtomicBool::new(false);
        let (written, modes) = thread::scope(|scope| {
            let write = scope.spawn(|| {
                let start = Instant::now();
                let mut written = 0i64;
                let mut batch = 0;
                while start.elapsed() < Duration::from_secs(3) {
                    let mut conn = writer(&path);
                    for _ in 0..1 + written % 5 {
                        let tx = conn.transaction().unwrap();
                        tx.execute_batch(
                            "UPDATE account SET balance = balance - 1 WHERE id = 1;
                             UPDATE account SET balance = balance + 1 WHERE id = 2;
                             INSERT INTO log (padding) VALUES (zeroblob(3000));",
                        )
                        .unwrap();
                        tx.commit().unwrap();
                        written += 1;
                    }
                    // Some gaps long enough for the database to look idle. A
                    // reader can stop the log being removed, so empty it first.
                    batch += 1;
                    let rest = batch % 5 == 0;
                    if rest {
                        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
                            .unwrap();
                    }
                    drop(conn);
                    thread::sleep(Duration::from_millis(if rest { 120 } else { 3 }));
                }
                done.store(true, Ordering::SeqCst);
                written
            });

            let mut last = 0;
            let mut modes = [0; 2];
            while !done.load(Ordering::SeqCst) {
                let ((sum, logged, moved), mode) = read(&path, |conn| {
                    Ok(conn.query_row(
                        "SELECT (SELECT sum(balance) FROM account),
                                (SELECT count(*) FROM log),
                                (SELECT balance FROM account WHERE id = 2)",
                        [],
                        |row| {
                            Ok((
                                row.get::<_, i64>(0)?,
                                row.get::<_, i64>(1)?,
                                row.get::<_, i64>(2)?,
                            ))
                        },
                    )?)
                })
                .unwrap();
                assert_eq!(sum, 0, "half a transaction was read");
                assert_eq!(logged, moved, "half a transaction was read");
                assert!(logged >= last, "an older state was read");
                last = logged;
                modes[usize::from(mode == Mode::ReadOnly)] += 1;
                thread::sleep(Duration::from_millis(1));
            }
            (write.join().unwrap(), modes)
        });

        let (logged, _) = read(&path, |conn| {
            Ok(conn.query_row("SELECT count(*) FROM log", [], |row| row.get::<_, i64>(0))?)
        })
        .unwrap();
        assert_eq!(logged, written);
        println!(
            "{written} writes; reads: {} immutable, {} read-only",
            modes[0], modes[1]
        );
        assert!(modes[0] > 0 && modes[1] > 0, "{modes:?}");
    }
}
