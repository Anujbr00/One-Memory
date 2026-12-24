//! One writer at a time, readers shared. The operating system frees the lock
//! if its process dies, so a crash can't leave it held.
//!
//! Writers (`sync`, `forget`) take the exclusive lock and wait for it.
//! Readers (`status`, listing, and later search/MCP) take a shared lock when
//! a writer is active, but never create the lock file or the data directory:
//! a read-only command on a machine where memoryd was never initialised must
//! leave no trace.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::paths;

/// Held until dropped.
pub struct Lock {
    _file: File,
}

/// Takes the exclusive lock in `data_dir`, waiting for whoever holds it.
pub fn acquire(data_dir: &Path) -> Result<Lock> {
    paths::create_private_dir(data_dir)
        .with_context(|| format!("creating {}", data_dir.display()))?;
    let (path, file) = lock_file(data_dir, true)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            eprintln!("memoryd: waiting for another memoryd to finish");
            file.lock()
                .with_context(|| format!("locking {}", path.display()))?;
        }
        Err(TryLockError::Error(e)) => {
            return Err(e).with_context(|| format!("locking {}", path.display()));
        }
    }
    Ok(Lock { _file: file })
}

/// Takes a shared lock if the lock file already exists, waiting up to
/// `timeout` for a writer to finish. Returns `None` when there is no lock
/// file yet (nothing has ever written, so no writer can be starting up
/// through the usual path), and an error when a writer outlasts the timeout:
/// busy, and worth retrying. Creates nothing.
pub fn acquire_shared_if_present(data_dir: &Path, timeout: Duration) -> Result<Option<Lock>> {
    let (path, file) = match lock_file(data_dir, false) {
        Ok(pair) => pair,
        Err(e) => {
            let missing = e
                .downcast_ref::<io::Error>()
                .is_some_and(|io| io.kind() == io::ErrorKind::NotFound);
            if missing {
                return Ok(None);
            }
            return Err(e);
        }
    };
    let deadline = Instant::now() + timeout;
    loop {
        match file.try_lock_shared() {
            Ok(()) => return Ok(Some(Lock { _file: file })),
            Err(TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    bail!(
                        "another memoryd is writing; try again in a few seconds ({})",
                        path.display()
                    );
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(TryLockError::Error(e)) => {
                return Err(e).with_context(|| format!("locking {}", path.display()));
            }
        }
    }
}

fn lock_file(data_dir: &Path, create: bool) -> Result<(PathBuf, File)> {
    let path = data_dir.join("sync.lock");
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(create)
        .create(create)
        .truncate(false);
    if create {
        options.mode(0o600);
    }
    let file = options
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    Ok((path, file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_lock_waits_for_the_writer_and_creates_nothing_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        let absent = acquire_shared_if_present(dir.path(), Duration::from_millis(10)).unwrap();
        assert!(absent.is_none());
        assert!(!dir.path().join("sync.lock").exists());

        let writer = acquire(dir.path()).unwrap();
        assert!(dir.path().join("sync.lock").exists());
        let busy = acquire_shared_if_present(dir.path(), Duration::from_millis(60));
        assert!(busy.is_err(), "a shared reader must not pass a writer");

        drop(writer);
        let reader = acquire_shared_if_present(dir.path(), Duration::from_secs(1))
            .unwrap()
            .expect("shared lock after the writer finished");
        drop(reader);
    }
}
