//! Runs the built binary against a throwaway HOME.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

fn memoryd(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_memoryd"))
        .args(args)
        .env_clear()
        .env("HOME", home)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn init_creates_private_files_and_is_repeatable() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    assert!(stdout(&memoryd(h, &["status"])).contains("not created"));
    assert!(
        !h.join(".local").exists(),
        "status must not create anything"
    );

    let first = stdout(&memoryd(h, &["init"]));
    assert!(first.contains("created"), "{first}");
    let config = h.join(".config/memoryd");
    let data = h.join(".local/share/memoryd");
    assert_eq!(mode(&config), 0o700);
    assert_eq!(mode(&data), 0o700);
    assert_eq!(mode(&config.join("config.toml")), 0o600);
    assert_eq!(mode(&config.join("registry.toml")), 0o600);
    assert_eq!(mode(&data.join("memory.db")), 0o600);

    let second = stdout(&memoryd(h, &["init"]));
    assert!(second.contains("kept"), "{second}");
    let status = stdout(&memoryd(h, &["status"]));
    assert!(status.contains("schema v4"), "{status}");
    assert!(status.contains("sessions  0"), "{status}");
    assert!(status.contains("synced    never"), "{status}");
}

#[test]
fn status_is_read_only() {
    use std::collections::BTreeMap;

    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    stdout(&memoryd(h, &["init"]));
    let data = h.join(".local/share/memoryd");
    let snapshot = |dir: &Path| {
        let mut found = BTreeMap::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            found.insert(
                path.clone(),
                (
                    std::fs::read(&path).unwrap(),
                    std::fs::metadata(&path).unwrap().modified().unwrap(),
                ),
            );
        }
        found
    };
    let before = snapshot(&data);
    let status = stdout(&memoryd(h, &["status"]));
    assert!(status.contains("schema v4"), "{status}");
    // The database file is untouched, and the only files status may leave
    // are SQLite's own -wal/-shm, owner-only (C12 as amended).
    let after = snapshot(&data);
    for (path, (bytes, mtime)) in &after {
        let name = path.file_name().unwrap().to_string_lossy();
        let sidecar = name.ends_with("-wal") || name.ends_with("-shm");
        match before.get(path) {
            None => {
                assert!(sidecar, "status created {}", path.display());
                let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "{} is not owner-only", path.display());
            }
            Some((before_bytes, before_mtime)) => {
                if !sidecar {
                    assert_eq!(before_bytes, bytes, "status changed {}", path.display());
                    assert_eq!(before_mtime, mtime, "status changed {}", path.display());
                }
            }
        }
    }
    assert!(
        !data.join("sync.lock").exists(),
        "status created the lock file"
    );
}

#[test]
fn tools_lists_expanded_paths_and_user_changes() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    stdout(&memoryd(h, &["init"]));
    std::fs::write(
        h.join(".config/memoryd/registry.toml"),
        "[[tool]]\nid = \"codex\"\nenabled = false\n",
    )
    .unwrap();
    let out = stdout(&memoryd(h, &["tools"]));
    let claude = format!("{}/.claude/projects/*/*.jsonl", h.display());
    assert!(out.contains(&claude), "{out}");
    assert!(out.contains("${OPENCODE_DB}  (skipped"), "{out}");
    assert!(
        out.lines()
            .any(|l| l.starts_with("codex") && l.ends_with("(disabled)")),
        "{out}"
    );
}

#[test]
fn init_accepts_a_bare_config_file_name() {
    let home = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_memoryd"))
        .args(["init", "--config", "custom.toml"])
        .env_clear()
        .env("HOME", home.path())
        .current_dir(home.path())
        .output()
        .unwrap();
    stdout(&out);
    assert!(home.path().join("custom.toml").exists());
    assert!(home.path().join("registry.toml").exists());
}

#[test]
fn errors_are_reported() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    // `serve` is built (2B): with stdin at EOF it exits cleanly at once.
    let serve = memoryd(h, &["serve"]);
    assert!(
        serve.status.success(),
        "{}",
        String::from_utf8_lossy(&serve.stderr)
    );

    let bad = h.join("bad.toml");
    std::fs::write(&bad, "[storag]\n").unwrap();
    let status = memoryd(h, &["status", "--config", bad.to_str().unwrap()]);
    assert!(!status.status.success());
    assert!(String::from_utf8_lossy(&status.stderr).contains("bad.toml"));
}
