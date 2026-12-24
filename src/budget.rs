//! Resource budgets for a sync run and for reads (plan v1.7 limits, C15):
//! how long a sync or one source attempt may run, how much source it may
//! consume, how much temporary data one session may make, and the free-space
//! floor below which nothing new is loaded. Crossing a budget stops the run
//! safely — what is already committed stays, the rest waits for the next sync.
//!
//! Deadlines can be shortened with `MEMORYD_SYNC_DEADLINE_SECS` /
//! `MEMORYD_ATTEMPT_DEADLINE_SECS` (never past the hard maxima) and the
//! free-space floor replaced with `MEMORYD_MIN_FREE_BYTES`, mainly so tests
//! and operators can see the stops happen.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};

/// Candidate entries and total source bytes per sync run, retries included.
pub const MAX_ENTRIES_PER_RUN: u64 = 10_000;
pub const MAX_SOURCE_BYTES_PER_RUN: u64 = 8 * 1024 * 1024 * 1024;
/// Temporary data per session: stop before this many bytes are read for one
/// session (both passes and the writes they drive count against it).
pub const MAX_TEMP_BYTES_PER_SESSION: u64 = 2 * 1024 * 1024 * 1024;
/// Hard maxima: 30 minutes per sync, 120 seconds per source attempt.
pub const SYNC_DEADLINE: Duration = Duration::from_secs(30 * 60);
pub const ATTEMPT_DEADLINE: Duration = Duration::from_secs(120);
/// One search, recent or read query.
pub const SEARCH_DEADLINE: Duration = Duration::from_secs(5);
/// Free-space floor: at least 5 GiB free, plus 256 MiB of headroom.
pub const MIN_FREE_BYTES: u64 = 5 * 1024 * 1024 * 1024 + 256 * 1024 * 1024;

fn env_secs(name: &str, default: Duration, hard_max: Duration) -> Duration {
    match std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok()) {
        Some(secs) => Duration::from_secs(secs.clamp(1, hard_max.as_secs())),
        None => default,
    }
}

fn env_bytes(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(default)
}

/// The budgets of one sync run.
pub struct Budget {
    deadline: Instant,
    attempt: Duration,
    entries_cap: u64,
    bytes_cap: u64,
    min_free: u64,
    entries: u64,
    source_bytes: u64,
    stop: Option<String>,
}

impl Default for Budget {
    fn default() -> Budget {
        Budget::new()
    }
}

impl Budget {
    pub fn new() -> Budget {
        Budget::with_limits(
            env_secs("MEMORYD_SYNC_DEADLINE_SECS", SYNC_DEADLINE, SYNC_DEADLINE),
            env_secs(
                "MEMORYD_ATTEMPT_DEADLINE_SECS",
                ATTEMPT_DEADLINE,
                ATTEMPT_DEADLINE,
            ),
            MAX_ENTRIES_PER_RUN,
            MAX_SOURCE_BYTES_PER_RUN,
            env_bytes("MEMORYD_MIN_FREE_BYTES", MIN_FREE_BYTES),
        )
    }

    pub fn with_limits(
        overall: Duration,
        attempt: Duration,
        entries_cap: u64,
        bytes_cap: u64,
        min_free: u64,
    ) -> Budget {
        Budget {
            deadline: Instant::now() + overall,
            attempt,
            entries_cap,
            bytes_cap,
            min_free,
            entries: 0,
            source_bytes: 0,
            stop: None,
        }
    }

    /// Why the run stopped, if it has (a positional phrase, never content).
    pub fn stop_reason(&self) -> Option<&str> {
        self.stop.as_deref()
    }

    fn stop(&mut self, reason: &str) {
        if self.stop.is_none() {
            self.stop = Some(reason.to_string());
        }
    }

    /// Records one candidate source file of `bytes` bytes. False when a
    /// per-run cap is reached; the caller stops enumerating there.
    pub fn try_charge(&mut self, bytes: u64) -> bool {
        if self.entries >= self.entries_cap {
            self.stop("run limit: too many candidate entries");
            return false;
        }
        if self.source_bytes.saturating_add(bytes) > self.bytes_cap {
            self.stop("run limit: too much source data");
            return false;
        }
        self.entries += 1;
        self.source_bytes += bytes;
        true
    }

    /// Whether the whole-run deadline has passed. Marks the stop reason.
    pub fn expired(&mut self) -> bool {
        if Instant::now() >= self.deadline {
            self.stop("sync deadline exceeded");
            true
        } else {
            false
        }
    }

    /// The deadline for the next source attempt: its own budget, but never
    /// past the end of the run.
    pub fn attempt_deadline(&self) -> Instant {
        (Instant::now() + self.attempt).min(self.deadline)
    }

    /// Whether `dir`'s filesystem has at least the floor free. False marks
    /// the stop reason (including when free space cannot be determined).
    pub fn free_ok(&mut self, dir: &Path) -> bool {
        match free_bytes(dir) {
            Some(avail) if avail >= self.min_free => true,
            Some(_) => {
                self.stop("free space below the floor");
                false
            }
            None => {
                self.stop("could not check free space");
                false
            }
        }
    }
}

/// Bytes available to unprivileged writers on `dir`'s filesystem.
pub fn free_bytes(dir: &Path) -> Option<u64> {
    let path = CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return None;
    }
    let stat = unsafe { stat.assume_init() };
    let block = if stat.f_frsize > 0 {
        stat.f_frsize
    } else {
        stat.f_bsize
    };
    Some(stat.f_bavail.saturating_mul(block))
}

/// Temporary bytes one session may make, charged as its sources are read.
pub struct TempBytes {
    limit: u64,
    used: u64,
}

impl TempBytes {
    pub fn new(limit: u64) -> TempBytes {
        TempBytes { limit, used: 0 }
    }

    pub fn charge(&mut self, bytes: u64) -> Result<()> {
        self.used = self.used.saturating_add(bytes);
        ensure!(
            self.used <= self.limit,
            "session limit: temporary data too large ({} bytes)",
            self.used
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_and_byte_caps_stop_the_run() {
        let mut budget =
            Budget::with_limits(Duration::from_secs(60), Duration::from_secs(5), 2, 100, 0);
        assert!(budget.try_charge(40));
        assert!(budget.try_charge(60));
        assert!(!budget.try_charge(1), "entries cap");
        assert!(
            budget.stop_reason().unwrap().contains("entries"),
            "{:?}",
            budget.stop_reason()
        );

        let mut budget =
            Budget::with_limits(Duration::from_secs(60), Duration::from_secs(5), 10, 100, 0);
        assert!(!budget.try_charge(101), "byte cap");
        assert!(
            budget.stop_reason().unwrap().contains("source"),
            "{:?}",
            budget.stop_reason()
        );
    }

    #[test]
    fn deadlines_expire_and_attempts_never_pass_the_run_deadline() {
        let mut budget = Budget::with_limits(Duration::ZERO, Duration::from_secs(5), 10, 100, 0);
        assert!(budget.expired());
        assert!(budget.stop_reason().unwrap().contains("deadline"));

        let budget = Budget::with_limits(
            Duration::from_secs(60),
            Duration::from_secs(3600),
            10,
            100,
            0,
        );
        assert!(budget.attempt_deadline() <= Instant::now() + Duration::from_secs(60));
    }

    #[test]
    fn temp_bytes_stop_before_the_limit() {
        let mut temp = TempBytes::new(100);
        temp.charge(60).unwrap();
        assert!(temp.charge(41).is_err());
        assert!(temp.charge(40).is_err(), "already over stays over");
    }

    #[test]
    fn free_bytes_reads_this_filesystem() {
        let dir = tempfile::tempdir().unwrap();
        let free = free_bytes(dir.path()).expect("statvfs works");
        assert!(free > 0);
        assert!(free_bytes(Path::new("/nonexistent/memoryd-dir")).is_none());
    }

    #[test]
    fn free_floor_marks_the_stop() {
        let dir = tempfile::tempdir().unwrap();
        let mut budget = Budget::with_limits(
            Duration::from_secs(60),
            Duration::from_secs(5),
            10,
            100,
            u64::MAX,
        );
        assert!(!budget.free_ok(dir.path()));
        assert!(budget.stop_reason().unwrap().contains("free space"));
    }
}
