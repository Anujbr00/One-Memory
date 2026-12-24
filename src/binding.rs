//! Directory-descriptor root binding for source reads (C16).
//!
//! A source directory is bound once: every component from `/` down is opened
//! with `openat` relative to the previous directory's descriptor, with
//! `O_NOFOLLOW`, so no symlinked component can redirect the walk. Files are
//! then opened relative to the bound descriptor — never by a pathname the
//! kernel re-resolves — and the directory entry is rechecked against the
//! descriptor after a read. `/` itself and the home directory are refused as
//! roots. Discovery may still use pathnames (glob); nothing is ingested
//! unless its directory binds cleanly here.

use std::ffi::{CString, OsStr};
use std::fs::{self, File};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};

/// `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC`.
const DIR_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
/// `O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC`: never follow a link to
/// the source, never block on a FIFO, never leak the descriptor to a child.
const FILE_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;

/// Identity and timestamps of a file, from one stat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime: i64,
    pub mtime_nsec: i64,
    pub ctime: i64,
    pub ctime_nsec: i64,
    pub nlink: u64,
}

pub fn stamp_of(meta: &fs::Metadata) -> Stamp {
    Stamp {
        dev: meta.dev(),
        ino: meta.ino(),
        size: meta.size(),
        mtime: meta.mtime(),
        mtime_nsec: meta.mtime_nsec(),
        ctime: meta.ctime(),
        ctime_nsec: meta.ctime_nsec(),
        nlink: meta.nlink(),
    }
}

/// A directory bound to its descriptor: `dev`/`ino` cannot be swapped under
/// a read by renaming path components afterwards.
pub struct BoundDir {
    file: File,
    path: PathBuf,
    stamp: Stamp,
}

impl BoundDir {
    /// Binds `path` (absolute, not `/`, not the home directory) component by
    /// component, refusing symlinks and non-directories along the way.
    pub fn bind(path: &Path) -> Result<BoundDir> {
        ensure!(
            path.is_absolute(),
            "source root must be absolute: {}",
            path.display()
        );
        let mut names: Vec<&OsStr> = Vec::new();
        for component in path.components() {
            match component {
                Component::RootDir => {}
                Component::Normal(name) => names.push(name),
                _ => {
                    anyhow::bail!(
                        "source root has a non-directory component: {}",
                        path.display()
                    );
                }
            }
        }
        ensure!(
            !names.is_empty(),
            "source root is the filesystem root itself"
        );
        let context = || format!("binding {}", path.display());
        let mut current =
            open_at(None, CString::new("/").expect("literal"), DIR_FLAGS).with_context(context)?;
        for name in &names {
            let cname = CString::new(name.as_bytes())
                .with_context(|| format!("bad component in {}", path.display()))?;
            let next =
                open_at(Some(current.as_raw_fd()), cname, DIR_FLAGS).with_context(context)?;
            let meta = next.metadata().with_context(context)?;
            ensure!(
                meta.is_dir(),
                "source root component is not a directory: {}",
                path.display()
            );
            current = next;
        }
        let stamp = stamp_of(&current.metadata().with_context(context)?);
        if let Some(home) = home_stamp() {
            ensure!(
                stamp.dev != home.dev || stamp.ino != home.ino,
                "source root is the home directory itself"
            );
        }
        Ok(BoundDir {
            file: current,
            path: path.to_path_buf(),
            stamp,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn stamp(&self) -> Stamp {
        self.stamp
    }

    /// Opens the single-component child `name` relative to the bound
    /// descriptor. Only regular, single-link files are accepted.
    pub fn open_child(&self, name: &OsStr) -> Result<(File, Stamp)> {
        let cname = child_cstring(name, &self.path)?;
        let file = open_at(Some(self.file.as_raw_fd()), cname, FILE_FLAGS).with_context(|| {
            format!("reading {}/{}", self.path.display(), name.to_string_lossy())
        })?;
        let meta = file.metadata().with_context(|| {
            format!("reading {}/{}", self.path.display(), name.to_string_lossy())
        })?;
        let stamp = stamp_of(&meta);
        ensure!(
            meta.is_file() && stamp.nlink == 1,
            "source file changed type: not a regular single-link file"
        );
        Ok((file, stamp))
    }

    /// The stamp of the entry `name` names right now, descriptor-relative.
    pub fn entry_stamp(&self, name: &OsStr) -> Result<Stamp> {
        Ok(self.open_child(name)?.1)
    }

    /// After a read: the bound directory and the entry must still be the
    /// same file the read started from. Directory identity is device and
    /// inode only: a sibling created or removed mid-read moves the
    /// directory's timestamps without swapping the directory, and must not
    /// invalidate a read that is otherwise stable (M1).
    pub fn check_entry(&self, name: &OsStr, before: &Stamp) -> Result<()> {
        let now = stamp_of(
            &self
                .file
                .metadata()
                .with_context(|| format!("reading {}", self.path.display()))?,
        );
        ensure!(
            now.dev == self.stamp.dev && now.ino == self.stamp.ino,
            "source directory changed while reading"
        );
        let entry = self.entry_stamp(name)?;
        ensure!(
            entry.dev == before.dev && entry.ino == before.ino && entry.nlink == 1,
            "source file changed while reading"
        );
        Ok(())
    }
}

/// The home directory's stamp, for the refusal in [`BoundDir::bind`].
fn home_stamp() -> Option<Stamp> {
    let home = std::env::var_os("HOME")?;
    if home.is_empty() {
        return None;
    }
    let meta = fs::metadata(Path::new(&home)).ok()?;
    meta.is_dir().then(|| stamp_of(&meta))
}

/// `name` as a C string, after checking it is one plain component.
fn child_cstring(name: &OsStr, dir: &Path) -> Result<CString> {
    let bytes = name.as_bytes();
    ensure!(
        !bytes.is_empty()
            && bytes != b"."
            && bytes != b".."
            && !bytes.contains(&b'/')
            && !bytes.contains(&0),
        "source file name is not one component in {}",
        dir.display()
    );
    Ok(CString::new(bytes).expect("checked above"))
}

/// `openat` relative to `dirfd` (`None` for an absolute `name`), descriptor
/// wrapped as a `File`.
fn open_at(dirfd: Option<libc::c_int>, name: CString, flags: libc::c_int) -> Result<File> {
    let fd = unsafe {
        match dirfd {
            Some(dir) => libc::openat(dir, name.as_ptr(), flags),
            None => libc::open(name.as_ptr(), flags),
        }
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("opening {}", name.to_string_lossy()));
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binds_a_directory_and_opens_children() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("a").join("b");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("f.jsonl"), "{}\n").unwrap();
        let bound = BoundDir::bind(&sub).unwrap();
        assert_eq!(bound.path(), sub.as_path());
        let (mut file, stamp) = bound.open_child(OsStr::new("f.jsonl")).unwrap();
        assert_eq!(stamp.size, 3);
        let mut text = String::new();
        std::io::Read::read_to_string(&mut file, &mut text).unwrap();
        assert_eq!(text, "{}\n");
        bound.check_entry(OsStr::new("f.jsonl"), &stamp).unwrap();
    }

    #[test]
    fn refuses_the_filesystem_root() {
        assert!(BoundDir::bind(Path::new("/")).is_err());
    }

    #[test]
    fn refuses_symlinked_components_and_files() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("f.jsonl"), "{}\n").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(BoundDir::bind(&link).is_err(), "symlinked component");

        let bound = BoundDir::bind(&real).unwrap();
        let file_link = real.join("g.jsonl");
        std::os::unix::fs::symlink(real.join("f.jsonl"), &file_link).unwrap();
        assert!(
            bound.open_child(OsStr::new("g.jsonl")).is_err(),
            "symlinked file"
        );
    }

    #[test]
    fn detects_an_entry_swapped_after_open() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("f.jsonl"), "one\n").unwrap();
        let bound = BoundDir::bind(dir.path()).unwrap();
        let (_file, stamp) = bound.open_child(OsStr::new("f.jsonl")).unwrap();
        bound.check_entry(OsStr::new("f.jsonl"), &stamp).unwrap();

        // Replace the entry with a different file (new inode).
        let spare = dir.path().join("spare");
        fs::write(&spare, "two\n").unwrap();
        fs::rename(&spare, dir.path().join("f.jsonl")).unwrap();
        assert!(bound.check_entry(OsStr::new("f.jsonl"), &stamp).is_err());
    }

    #[test]
    fn a_new_sibling_does_not_invalidate_the_directory() {
        // Creating a sibling moves the directory's mtime/ctime; the bound
        // directory is still the same directory, so the read stands.
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("f.jsonl"), "{}\n").unwrap();
        let bound = BoundDir::bind(dir.path()).unwrap();
        let (_file, stamp) = bound.open_child(OsStr::new("f.jsonl")).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        fs::write(dir.path().join("sibling.jsonl"), "{}\n").unwrap();
        bound.check_entry(OsStr::new("f.jsonl"), &stamp).unwrap();
    }

    #[test]
    fn refuses_the_home_directory_itself() {
        let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) else {
            return;
        };
        assert!(BoundDir::bind(Path::new(&home)).is_err());
    }
}
