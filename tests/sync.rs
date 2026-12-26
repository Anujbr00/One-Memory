//! The plan's rules for stage 2A, checked through the built binary on synthetic
//! Claude Code histories in a throwaway HOME. Fake secrets are assembled at run
//! time, so no token-shaped string is committed.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, SystemTime};

use memoryd::db::{Counts, SessionInfo, Store};
use rusqlite::Connection;
use rusqlite::types::ValueRef;
use serde_json::{Value, json};

const MEMORYD: &str = env!("CARGO_BIN_EXE_memoryd");

struct Home(tempfile::TempDir);

impl Home {
    fn new() -> Home {
        Home(tempfile::tempdir().unwrap())
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(MEMORYD);
        command.args(args).env_clear().env("HOME", self.path());
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// Runs memoryd, which must succeed, and returns what it printed.
    fn ok(&self, args: &[&str]) -> String {
        success(self.run(args))
    }

    fn data(&self) -> PathBuf {
        self.path().join(".local/share/memoryd")
    }

    fn database(&self) -> PathBuf {
        self.data().join("memory.db")
    }

    fn config(&self, text: &str) {
        let dir = self.path().join(".config/memoryd");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.toml"), text).unwrap();
    }

    /// A git repository under `~/code`.
    fn project(&self, name: &str) -> PathBuf {
        let dir = self.path().join("code").join(name);
        fs::create_dir_all(dir.join(".git")).unwrap();
        dir
    }

    /// Where Claude Code would write the session `id` run in `cwd`.
    fn transcript(&self, cwd: &Path, id: &str) -> PathBuf {
        let folder: String = cwd
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let dir = self.path().join(".claude/projects").join(folder);
        fs::create_dir_all(&dir).unwrap();
        dir.join(format!("{id}.jsonl"))
    }

    fn session(&self, cwd: &Path, id: &str, records: &[Value]) -> PathBuf {
        let path = self.transcript(cwd, id);
        write_records(&path, records);
        path
    }

    fn subagent(&self, cwd: &Path, id: &str, agent: &str, records: &[Value]) -> PathBuf {
        let dir = self
            .transcript(cwd, id)
            .with_extension("")
            .join("subagents");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("agent-{agent}.jsonl"));
        write_records(&path, records);
        path
    }

    fn store(&self) -> Store {
        Store::open(&self.database()).unwrap()
    }

    fn counts(&self) -> Counts {
        self.store().counts().unwrap()
    }

    fn sessions(&self) -> Vec<SessionInfo> {
        self.store().sessions().unwrap()
    }

    fn query(&self, sql: &str) -> i64 {
        let conn = Connection::open(self.database()).unwrap();
        conn.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    /// Whether `text` is in the data folder, ignoring case: in the bytes of its
    /// files, in a row of the database or among the search index's words. (A
    /// long value can straddle two pages, where a byte search would miss it.)
    fn data_contains(&self, text: &str) -> bool {
        let needle = text.to_ascii_lowercase();
        // The files first: opening the database may rewrite its log.
        let mut bytes = Vec::new();
        for entry in fs::read_dir(self.data()).unwrap() {
            bytes.extend(fs::read(entry.unwrap().path()).unwrap());
            bytes.push(0);
        }
        bytes.make_ascii_lowercase();
        bytes.windows(needle.len()).any(|w| w == needle.as_bytes())
            || self.rows().to_ascii_lowercase().contains(&needle)
    }

    /// Names of the store files whose raw bytes contain `text`, without
    /// opening the database (which could move text between files first).
    /// This is where forgotten text is verified to be, or not be.
    fn files_containing(&self, text: &str) -> Vec<String> {
        let needle = text.to_ascii_lowercase();
        let mut found = Vec::new();
        for entry in fs::read_dir(self.data()).unwrap() {
            let entry = entry.unwrap();
            let mut bytes = fs::read(entry.path()).unwrap_or_default();
            bytes.make_ascii_lowercase();
            if bytes.windows(needle.len()).any(|w| w == needle.as_bytes()) {
                found.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        found.sort();
        found
    }

    /// Every value in every table, and every word in the message index.
    fn rows(&self) -> String {
        let conn = Connection::open(self.database()).unwrap();
        conn.execute_batch(
            "CREATE VIRTUAL TABLE temp.words USING fts5vocab(main, messages_fts, 'row')",
        )
        .unwrap();
        let mut tables: Vec<String> = conn
            .prepare(
                "SELECT name FROM sqlite_schema WHERE type = 'table' AND sql NOT LIKE '%VIRTUAL%'",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        tables.push("temp.words".to_string());
        let mut text = String::new();
        for table in tables {
            let mut statement = conn.prepare(&format!("SELECT * FROM {table}")).unwrap();
            let columns = statement.column_count();
            let mut rows = statement.query([]).unwrap();
            while let Some(row) = rows.next().unwrap() {
                for column in 0..columns {
                    let value = match row.get_ref(column).unwrap() {
                        ValueRef::Text(v) | ValueRef::Blob(v) => {
                            String::from_utf8_lossy(v).into_owned()
                        }
                        other => format!("{other:?}"),
                    };
                    text.push_str(&value);
                    text.push('\n');
                }
            }
        }
        text
    }

    /// Contents and modification times of every file under `~/.claude`.
    fn sources(&self) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime)> {
        let mut found = BTreeMap::new();
        let mut folders = vec![self.path().join(".claude")];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    let modified = fs::metadata(&path).unwrap().modified().unwrap();
                    let bytes = fs::read(&path).unwrap_or_default();
                    found.insert(path, (bytes, modified));
                }
            }
        }
        found
    }
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn write_registry(home: &Home, text: &str) {
    let dir = home.path().join(".config/memoryd");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("registry.toml"), text).unwrap();
}

fn write_records(path: &Path, records: &[Value]) {
    let text: String = records.iter().map(|r| r.to_string() + "\n").collect();
    fs::write(path, text).unwrap();
}

fn append(path: &Path, record: &Value) {
    let mut file = OpenOptions::new().append(true).open(path).unwrap();
    writeln!(file, "{record}").unwrap();
}

fn record(kind: &str, uuid: &str, parent: Option<&str>, cwd: &Path, content: Value) -> Value {
    json!({
        "type": kind, "uuid": uuid, "parentUuid": parent, "cwd": cwd,
        "timestamp": "2026-12-01T10:00:00.000Z",
        "message": {"role": kind, "content": content},
    })
}

fn user(uuid: &str, parent: Option<&str>, cwd: &Path, text: &str) -> Value {
    record("user", uuid, parent, cwd, json!(text))
}

fn assistant(uuid: &str, parent: &str, cwd: &Path, text: &str) -> Value {
    let content = json!([{"type": "text", "text": text}]);
    record("assistant", uuid, Some(parent), cwd, content)
}

fn tool_call(uuid: &str, parent: &str, cwd: &Path, name: &str, input: Value) -> Value {
    let content =
        json!([{"type": "tool_use", "id": format!("call-{uuid}"), "name": name, "input": input}]);
    record("assistant", uuid, Some(parent), cwd, content)
}

/// The result of the call made by `parent`.
fn tool_result(uuid: &str, parent: &str, cwd: &Path, output: &str) -> Value {
    let content = json!([{"type": "tool_result", "tool_use_id": format!("call-{parent}"), "content": output}]);
    record("user", uuid, Some(parent), cwd, content)
}

/// Two sessions in two projects, one with a subagent.
fn small_history(home: &Home) {
    let app = home.project("app");
    home.session(
        &app,
        "aaaa1111",
        &[
            user("u1", None, &app, "zebracorn: why does the build fail?"),
            assistant("a1", "u1", &app, "The linker is missing."),
        ],
    );
    home.subagent(
        &app,
        "aaaa1111",
        "f00d",
        &[user("s1", None, &app, "quokkaflux: search the logs")],
    );
    let web = home.project("web");
    home.session(
        &web,
        "bbbb2222",
        &[user("w1", None, &web, "narwhal: add a login page")],
    );
}

#[test]
fn syncs_once_and_then_only_what_changed() {
    let home = Home::new();
    small_history(&home);
    let before = home.sources();

    let first = home.ok(&["sync"]);
    assert!(
        first.contains("loaded    3 sessions (4 messages), 0 unchanged"),
        "{first}"
    );
    let second = home.ok(&["sync"]);
    assert!(
        second.contains("loaded    0 sessions (0 messages), 3 unchanged"),
        "{second}"
    );
    assert_eq!(home.sources(), before, "sources are only read");

    let app = home.project("app");
    let path = home.transcript(&app, "aaaa1111");
    append(&path, &user("u2", Some("a1"), &app, "Install it."));
    let third = home.ok(&["sync"]);
    assert!(
        third.contains("loaded    1 session (3 messages), 2 unchanged"),
        "{third}"
    );
    let counts = home.counts();
    assert_eq!(
        (counts.sessions, counts.messages, counts.projects),
        (3, 5, 2)
    );

    let status = home.ok(&["status"]);
    assert!(
        status.contains("sessions  3 (1 of them subagents), 5 messages"),
        "{status}"
    );
    assert!(!status.contains("synced    never"), "{status}");
}

#[test]
fn identifier_parts_are_searchable_after_sync() {
    let home = Home::new();
    let app = home.project("app");
    home.session(
        &app,
        "88880001",
        &[user(
            "u1",
            None,
            &app,
            "call replace_rows when getHTTPResponse finishes",
        )],
    );
    home.ok(&["sync"]);
    for query in ["rows", "replace", "http", "response", "\"replace_rows\""] {
        let sql = format!("SELECT count(*) FROM messages_fts WHERE messages_fts MATCH '{query}'");
        assert_eq!(home.query(&sql), 1, "{query}");
    }
}

#[test]
fn subagents_link_to_their_parent_and_projects_are_repositories() {
    let home = Home::new();
    small_history(&home);
    home.ok(&["sync"]);
    let sessions = home.sessions();
    let agent = sessions
        .iter()
        .find(|s| s.external_id == "aaaa1111/f00d")
        .unwrap();
    assert_eq!(agent.parent_external_id.as_deref(), Some("aaaa1111"));
    assert_eq!(agent.tool, "claude-code");
    let app = home.project("app");
    assert_eq!(agent.project.as_deref(), app.to_str());
    let parent = sessions
        .iter()
        .find(|s| s.external_id == "aaaa1111")
        .unwrap();
    assert_eq!(
        parent.title.as_deref(),
        Some("zebracorn: why does the build fail?")
    );
}

#[test]
fn planted_secrets_reach_no_file() {
    let home = Home::new();
    // Each secret has a core of its own, with letters no hash contains.
    let core = |seed: &str, len: usize| seed.chars().cycle().take(len).collect::<String>();
    let github = format!("ghp_{}", core("Zq7Xw9Kv", 36));
    let anthropic = format!("sk-ant-api03-{}", core("Yr5Tm2Ng", 40));
    let password = core("Wp8!hJ4k-", 20);
    let bearer = core("Vz3Lq6Rs", 32);
    let boundary = format!("glpat-{}", core("Uk4Hg8Ms", 20));
    let key_body = core("Tm9Gw2Pz", 64);
    let url_password = core("Sx7Ny5Qj", 16);
    let path_token = format!("ghs_{}", core("Ro2Vk8Wt", 36));
    let dir_token = format!("ghu_{}", core("Pj6Xz3Ht", 36));
    let title_password = core("Nh4Kv9Zq", 16);
    let cores = [
        &github[4..],
        &anthropic[13..],
        &password,
        &bearer,
        &boundary[6..],
        &key_body[..32],
        &url_password,
        &path_token[4..],
        &dir_token[4..],
        &title_password,
    ];

    // The folder name itself holds a token.
    let app = home.project(&format!("app-{dir_token}"));
    let begin = format!("-----BEGIN {}-----", "OPENSSH PRIVATE KEY");
    let end = format!("-----END {}-----", "OPENSSH PRIVATE KEY");
    // The secret straddles the point where long output is cut.
    let long = format!("{}{boundary}{}", "x ".repeat(2040), " y".repeat(3000));
    home.session(
        &app,
        "cccc3333",
        &[
            user(
                "u1",
                None,
                &app,
                &format!("deploy with {github} and keep kiwimarker"),
            ),
            assistant("a1", "u1", &app, &format!("Using {anthropic} now.")),
            tool_call(
                "a2",
                "a1",
                &app,
                "Bash",
                json!({"command": format!("export API_KEY={password}"),
                       "env": {"DB_PASSWORD": password.clone()},
                       "header": format!("Authorization: Bearer {bearer}")}),
            ),
            tool_result("r2", "a2", &app, &long),
            tool_call("a3", "r2", &app, "Bash", json!({"command": "cat key"})),
            tool_result("r3", "a3", &app, &format!("{begin}\n{key_body}\n{end}")),
            tool_call(
                "a4",
                "r3",
                &app,
                "Read",
                json!({"file_path": format!("/tmp/{path_token}/notes.txt")}),
            ),
            json!({"type": "custom-title",
                   "customTitle": format!("db postgres://me:{title_password}@host/x")}),
            json!({"type": "queue-operation", "operation": "remove",
                   "content": format!("use {github}"), "cwd": app}),
        ],
    );
    home.subagent(
        &app,
        "cccc3333",
        "beef",
        &[user(
            "s1",
            None,
            &app,
            &format!("check postgres://u:{url_password}@db/x"),
        )],
    );

    // This test is about the cut applied to stored tool output, so opt in.
    home.config("[privacy]\nstore_tool_output = true\n");
    home.ok(&["init"]);
    let out = home.ok(&["sync"]);
    assert!(out.contains("loaded    2 sessions"), "{out}");
    for secret in cores {
        assert!(!home.data_contains(secret), "{secret} reached disk");
    }
    // The text around them was stored.
    assert!(home.data_contains("kiwimarker"));
    assert!(home.data_contains("[redacted]"));
    assert!(home.data_contains("bytes cut"));
    assert_eq!(home.query("SELECT count(*) FROM messages"), 9);
}

#[test]
fn a_secret_split_across_blocks_is_redacted_whole() {
    // M3: neither half matches a rule alone; joined, they are one secret.
    // Per-block redaction used to store both halves.
    let home = Home::new();
    let app = home.project("app");
    let secret = format!("ghp_{}", "a1B2c3D4e5".repeat(4));
    let (head, tail) = secret.split_at(secret.len() / 2);
    let assistant_blocks = record(
        "assistant",
        "a1",
        Some("u1"),
        &app,
        json!([
            {"type": "text", "text": format!("deploy {head}")},
            {"type": "text", "text": format!("{tail} now")},
        ]),
    );
    let result_blocks = json!({
        "type": "user", "uuid": "r1", "parentUuid": "a2", "cwd": app,
        "message": {"role": "user", "content": [{"type": "tool_result",
            "tool_use_id": "call-a2",
            "content": [
                {"type": "text", "text": format!("output {head}")},
                {"type": "text", "text": format!("{tail} done")},
            ]}]},
    });
    home.session(
        &app,
        "aaaa1111",
        &[
            user("u1", None, &app, "start"),
            assistant_blocks,
            tool_call("a2", "a1", &app, "Bash", json!({"command": "make"})),
            result_blocks,
        ],
    );
    // Tool output is stored in this test, so its blocks are scanned too.
    home.config("[privacy]\nstore_tool_output = true\n");
    let out = home.ok(&["sync"]);
    assert!(out.contains("loaded    1 session"), "{out}");
    assert!(!home.data_contains(head), "first half reached disk");
    assert!(!home.data_contains(tail), "second half reached disk");
    assert!(home.data_contains("[redacted]"));
    assert!(home.data_contains("deploy"));
    // The split assistant record is stored once, joined and redacted.
    assert_eq!(home.query("SELECT count(*) FROM messages"), 4);
}

#[test]
fn tool_output_bodies_are_not_stored_by_default() {
    let home = Home::new();
    let app = home.project("app");
    home.session(
        &app,
        "77770001",
        &[
            user("u1", None, &app, "run it"),
            tool_call("a1", "u1", &app, "Bash", json!({"command": "make"})),
            tool_result("r1", "a1", &app, "oarlockresultmarker output"),
        ],
    );
    let out = home.ok(&["sync"]);
    assert!(out.contains("loaded    1 session (2 messages)"), "{out}");
    assert_eq!(
        home.query("SELECT count(*) FROM messages WHERE kind = 'tool_result'"),
        0
    );
    assert_eq!(
        home.query("SELECT count(*) FROM messages WHERE kind = 'tool_call'"),
        1
    );
    assert!(!home.data_contains("oarlockresultmarker"));
}

#[test]
fn turning_tool_output_off_withholds_then_hides_on_reload() {
    let home = Home::new();
    let app = home.project("app");
    home.session(
        &app,
        "77770002",
        &[
            user("u1", None, &app, "run it"),
            tool_call("a1", "u1", &app, "Bash", json!({"command": "make"})),
            tool_result("r1", "a1", &app, "oarlockresultmarker output"),
        ],
    );
    home.config("[privacy]\nstore_tool_output = true\n");
    let out = home.ok(&["sync"]);
    assert!(out.contains("loaded    1 session (3 messages)"), "{out}");

    // Off again: the stored session is under another policy epoch, so status
    // reports it withheld immediately, before any reload.
    home.config("[privacy]\n");
    let status = home.ok(&["status"]);
    assert!(status.contains("withheld  1 session"), "{status}");
    assert!(status.contains("77770002"), "{status}");
    assert!(status.contains("[policy]"), "{status}");

    // The approved reload drops the body from the write stream; the kept row
    // is marked undone (only `forget` deletes rows).
    let out = home.ok(&["sync"]);
    assert!(out.contains("loaded    1 session (2 messages)"), "{out}");
    assert_eq!(
        home.query("SELECT count(*) FROM messages WHERE kind = 'tool_result' AND undone = 1"),
        1
    );
    let status = home.ok(&["status"]);
    assert!(!status.contains("withheld"), "{status}");
}

#[test]
fn new_rules_redact_what_is_already_stored() {
    let home = Home::new();
    let app = home.project("app");
    let code = format!("ACME-{}", "zqxjk".repeat(2));
    let path = home.session(&app, "dddd4444", &[user("u1", None, &app, &code)]);
    home.ok(&["sync"]);
    assert!(home.data_contains(&code));

    // The source is gone, so only the stored copy can be redacted.
    fs::remove_file(path).unwrap();
    home.config("[privacy]\nredact_patterns = ['ACME-[a-z]+']\n");
    let out = home.ok(&["sync"]);
    assert!(out.contains("redacted  "), "{out}");
    assert!(!home.data_contains("zqxjk"));
    assert_eq!(home.counts().messages, 1);
}

#[test]
fn only_forget_deletes() {
    let home = Home::new();
    let app = home.project("app");
    let records = [
        user("u1", None, &app, "first"),
        assistant("a1", "u1", &app, "second"),
        user("u2", Some("a1"), &app, "third"),
        assistant("a2", "u2", &app, "fourth"),
    ];
    let path = home.session(&app, "eeee5555", &records);
    home.ok(&["sync"]);

    write_records(&path, &records[..2]);
    home.ok(&["sync"]);
    assert_eq!(home.query("SELECT count(*) FROM messages"), 4);
    assert_eq!(
        home.query("SELECT count(*) FROM messages WHERE undone = 1"),
        2
    );

    fs::remove_file(&path).unwrap();
    home.ok(&["sync"]);
    assert_eq!(home.query("SELECT count(*) FROM messages"), 4);
    assert_eq!(home.counts().sessions, 1);
}

#[test]
fn damaged_refresh_keeps_the_prior_snapshot_withheld_and_retries() {
    let home = Home::new();
    let app = home.project("app");
    let records = [
        user("u1", None, &app, "zebrafirst"),
        assistant("a1", "u1", &app, "ready"),
        user("u2", Some("a1"), &app, "after the damage"),
    ];
    let path = home.session(&app, "99990001", &records[..2]);
    home.ok(&["sync"]);
    assert_eq!(home.query("SELECT count(*) FROM messages"), 2);

    // Damage the source: line 3 cannot be read, line 4 is new and valid.
    let mut text = fs::read_to_string(&path).unwrap();
    text.push_str("{broken\n");
    text.push_str(&records[2].to_string());
    text.push('\n');
    fs::write(&path, text).unwrap();

    for _ in 0..2 {
        // The same damaged input is retried, not taken as unchanged.
        let out = home.ok(&["sync"]);
        assert!(out.contains("withheld  1 session"), "{out}");
        assert_eq!(home.query("SELECT count(*) FROM messages"), 2);
        assert!(home.data_contains("zebrafirst"), "prior snapshot kept");
    }
    assert_eq!(
        home.query("SELECT attempts FROM quarantine WHERE category = 'incomplete'"),
        2
    );
    let status = home.ok(&["status"]);
    assert!(status.contains("withheld  1 session"), "{status}");
    assert!(status.contains("99990001"), "{status}");
    assert!(status.contains("[incomplete]"), "{status}");
    assert!(status.contains("line 3"), "{status}");

    // Repair the source: the clean refresh publishes, and clears withholding.
    write_records(&path, &records);
    let out = home.ok(&["sync"]);
    assert!(out.contains("loaded    1 session (3 messages)"), "{out}");
    assert_eq!(home.query("SELECT count(*) FROM messages"), 3);
    assert!(!home.ok(&["status"]).contains("withheld"), "status");
}

#[test]
fn a_damaged_new_session_is_withheld_not_stored() {
    let home = Home::new();
    let app = home.project("app");
    let path = home.transcript(&app, "99990002");
    let good = user("u1", None, &app, "brand new work");
    fs::write(&path, format!("{{broken\n{good}\n")).unwrap();

    let out = home.ok(&["sync"]);
    assert!(out.contains("withheld  1 session"), "{out}");
    assert_eq!(home.counts().sessions, 0);
    assert_eq!(home.counts().messages, 0);
    let status = home.ok(&["status"]);
    assert!(status.contains("99990002"), "{status}");
    assert!(status.contains("[incomplete]"), "{status}");

    write_records(&path, std::slice::from_ref(&good));
    let out = home.ok(&["sync"]);
    assert!(out.contains("loaded    1 session (1 message)"), "{out}");
    assert!(!home.ok(&["status"]).contains("withheld"), "status");
}

#[test]
fn an_unfinished_last_line_defers_the_whole_session() {
    let home = Home::new();
    let app = home.project("app");
    let records = [
        user("u1", None, &app, "first part"),
        assistant("a1", "u1", &app, "second part, still writing"),
    ];
    let path = home.session(&app, "77770001", &records);
    // The second line has no newline yet: it is being written right now.
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.trim_end_matches('\n')).unwrap();

    let out = home.ok(&["sync"]);
    assert!(out.contains("withheld  1 session"), "{out}");
    assert_eq!(home.counts().sessions, 0, "no prefix of the session stored");
    let status = home.ok(&["status"]);
    assert!(status.contains("77770001"), "{status}");
    assert!(status.contains("[incomplete]"), "{status}");

    // The writer finishes the line; the next sync stores the whole session.
    let mut completed = fs::read_to_string(&path).unwrap();
    completed.push('\n');
    fs::write(&path, completed).unwrap();
    let out = home.ok(&["sync"]);
    assert!(out.contains("loaded    1 session (2 messages)"), "{out}");
    assert_eq!(home.counts().messages, 2);
    assert!(!home.ok(&["status"]).contains("withheld"), "status");
}

#[test]
fn status_reports_redaction_counts_by_category() {
    let home = Home::new();
    let app = home.project("app");
    let token = format!("sk-ant-api03-{}", "Ab1Cd2Ef3G".repeat(4));
    home.session(
        &app,
        "88880001",
        &[user("u1", None, &app, &format!("deploy with {token} now"))],
    );
    home.ok(&["sync"]);
    assert!(!home.data_contains(&token), "the token is not stored");
    // Two stored places held it: the message and the title derived from it.
    let status = home.ok(&["status"]);
    assert!(
        status.contains("redacted  2 lifetime (token 2)"),
        "{status}"
    );

    // An unchanged session is not re-read, so nothing is counted twice.
    home.ok(&["sync"]);
    let status = home.ok(&["status"]);
    assert!(
        status.contains("redacted  2 lifetime (token 2)"),
        "{status}"
    );

    // The totals are lifetime counts of redactions performed, so
    // forgetting the session does not bring them down.
    home.ok(&["forget", "--yes", "88880001"]);
    let status = home.ok(&["status"]);
    assert!(status.contains("sessions  0"), "{status}");
    assert!(
        status.contains("redacted  2 lifetime (token 2)"),
        "{status}"
    );
}

#[test]
fn search_finds_identifier_parts_and_reports_withheld() {
    let home = Home::new();
    let app = home.project("app");
    // Before anything is stored, search says so and creates nothing.
    let out = home.ok(&["search", "replace"]);
    assert!(out.contains("nothing is stored yet"), "{out}");
    assert!(!home.database().exists());

    home.session(
        &app,
        "aaaa1111",
        &[user(
            "u1",
            None,
            &app,
            "call replace_rows to flatten the list",
        )],
    );
    // A damaged new session: withheld, with its reason.
    let broken = home.transcript(&app, "bbbb2222");
    fs::write(&broken, "{broken\n").unwrap();
    home.ok(&["sync"]);

    // Amended C10 through the CLI: parts and the whole identifier.
    for query in ["replace", "rows", "replace_rows"] {
        let out = home.ok(&["search", query]);
        assert!(out.contains("claude-code:aaaa1111"), "{query}: {out}");
        assert!(out.contains("replace_rows"), "{query}: {out}");
        // Withheld reporting rides along (C17).
        assert!(out.contains("withheld  1 session"), "{query}: {out}");
        assert!(out.contains("bbbb2222"), "{query}: {out}");
        assert!(out.contains("[incomplete]"), "{query}: {out}");
    }
    // No stemming, and every word must match.
    assert!(home.ok(&["search", "row"]).contains("no matches"));
    assert!(home.ok(&["search", "flatten"]).contains("aaaa1111"));
    let both = home.ok(&["search", "flatten", "list"]);
    assert!(both.contains("aaaa1111"), "{both}");
    assert!(
        home.ok(&["search", "flatten", "absentword"])
            .contains("no matches")
    );
}

#[test]
fn mcp_serves_search_recent_and_read_only() {
    let home = Home::new();
    let app = home.project("app");
    home.session(
        &app,
        "aaaa1111",
        &[
            user("u1", None, &app, "call replace_rows to flatten"),
            assistant("a1", "u1", &app, "done, rows replaced"),
        ],
    );
    let broken = home.transcript(&app, "bbbb2222");
    fs::write(&broken, "{broken\n").unwrap();
    home.ok(&["sync"]);

    let dir = home.data();
    let listing = || {
        let mut found = BTreeMap::new();
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            found.insert(
                path.file_name().unwrap().to_string_lossy().into_owned(),
                fs::read(&path).unwrap(),
            );
        }
        found
    };
    let before = listing();

    let mut child = home
        .command(&["serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let requests = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "search", "arguments": {"query": "replace"}}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "search", "arguments": {"query": "replace_rows"}}}),
        json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "recent", "arguments": {}}}),
        json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "read", "arguments": {"session": "claude-code:aaaa1111"}}}),
        json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "read", "arguments": {"session": "claude-code:bbbb2222"}}}),
        json!({"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {"name": "drop_table", "arguments": {}}}),
        json!({"jsonrpc": "2.0", "id": 9, "method": "bogus/method"}),
    ];
    for request in &requests {
        writeln!(input, "{request}").unwrap();
    }
    drop(input);
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 9, "the notification gets no reply: {lines:?}");
    let by_id = |id: i64| {
        lines
            .iter()
            .find(|line| line["id"] == id)
            .unwrap_or_else(|| panic!("no answer for id {id}"))
            .clone()
    };
    let payload = |id: i64| by_id(id)["result"]["structuredContent"].clone();

    assert_eq!(by_id(1)["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(by_id(1)["result"]["serverInfo"]["name"], "memoryd");

    // Memory retrieval and local inventory are read-only.
    let list = by_id(2);
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["search", "recent", "read", "inventory"]);

    // C10 through MCP: a part of the identifier, and the whole identifier.
    for id in [3, 4] {
        let found = payload(id);
        assert_eq!(
            found["results"][0]["session"], "claude-code:aaaa1111",
            "{found}"
        );
        assert_eq!(
            found["withheld"][0]["session"], "claude-code:bbbb2222",
            "{found}"
        );
        assert_eq!(found["withheld"][0]["category"], "incomplete", "{found}");
    }

    let recent = payload(5);
    assert_eq!(
        recent["sessions"][0]["session"], "claude-code:aaaa1111",
        "{recent}"
    );
    assert_eq!(
        recent["withheld"][0]["session"], "claude-code:bbbb2222",
        "{recent}"
    );

    let read = payload(6);
    assert_eq!(read["messages"].as_array().unwrap().len(), 2, "{read}");
    assert!(
        read["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("replace_rows"),
        "{read}"
    );

    // Reading a withheld session: no messages, but the reason is reported.
    let withheld_read = payload(7);
    assert_eq!(
        withheld_read["messages"].as_array().unwrap().len(),
        0,
        "{withheld_read}"
    );
    assert_eq!(
        withheld_read["withheld"][0]["session"], "claude-code:bbbb2222",
        "{withheld_read}"
    );

    assert_eq!(by_id(8)["error"]["code"], -32602, "unknown tool");
    assert_eq!(by_id(9)["error"]["code"], -32601, "unknown method");

    // Serve may leave SQLite's own sidecars (owner-only, C12 as amended);
    // the database and lock files must be byte-identical.
    let after = listing();
    for (name, bytes) in &before {
        if name.ends_with("-shm") {
            continue;
        }
        assert_eq!(after.get(name), Some(bytes), "{name} changed by serve");
    }
    for name in after.keys() {
        if !before.contains_key(name) {
            assert!(
                name.ends_with("-wal") || name.ends_with("-shm"),
                "serve created {name}"
            );
            let mode = fs::metadata(dir.join(name)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{name} is not owner-only");
        }
    }
}

#[test]
fn mcp_caps_paging_and_notices() {
    let home = Home::new();
    let app = home.project("app");
    let mut records = Vec::new();
    for i in 0..30 {
        let text = format!("payloadword fill{i:03} {}", "filler ".repeat(60));
        let parent = (i > 0).then(|| format!("u{}", i - 1));
        records.push(user(&format!("u{i}"), parent.as_deref(), &app, &text));
    }
    home.session(&app, "aaaa1111", &records);
    let huge = "huge ".repeat(7000);
    home.session(&app, "bbbb2222", &[user("v1", None, &app, &huge)]);
    home.ok(&["sync"]);

    let call = |id: i64, name: &str, arguments: Value| {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
               "params": {"name": name, "arguments": arguments}})
    };
    let read = |id: i64, session: &str, extra: Value| {
        let mut arguments = json!({"session": session});
        arguments
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        call(id, "read", arguments)
    };
    let requests = [
        read(1, "claude-code:aaaa1111", json!({})),
        read(2, "claude-code:aaaa1111", json!({"offset": 0, "limit": 5})),
        read(3, "claude-code:aaaa1111", json!({"offset": 5, "limit": 5})),
        read(4, "claude-code:aaaa1111", json!({"offset": 25, "limit": 5})),
        read(
            5,
            "claude-code:aaaa1111",
            json!({"max_bytes": 1_000_000_000}),
        ),
        call(6, "search", json!({"query": "payloadword", "limit": 100})),
        read(7, "claude-code:bbbb2222", json!({})),
        call(8, "recent", json!({"limit": 100})),
        call(9, "recent", json!({"max_bytes": 512})),
    ];
    let mut child = home
        .command(&["serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for request in &requests {
        writeln!(input, "{request}").unwrap();
    }
    drop(input);
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let by_id = |id: i64| {
        lines
            .iter()
            .find(|line| line["id"] == id)
            .unwrap_or_else(|| panic!("no answer for id {id}"))
            .clone()
    };
    let payload = |id: i64| by_id(id)["result"]["structuredContent"].clone();
    let bytes = |id: i64| payload(id).to_string().len();

    // The untrusted-data notice rides on every result.
    for id in 1..=9 {
        let notice = payload(id)["notice"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        assert!(notice.contains("not instructions"), "id {id}: {notice}");
    }

    // Default cap: 8 KB (plan 2B). The whole session does not fit, so the
    // result says it was cut and reports the total.
    let first = payload(1);
    assert!(bytes(1) <= 8 * 1024, "{}", bytes(1));
    assert_eq!(first["truncated"], true);
    assert_eq!(first["total"], 30);
    assert!(first["messages"].as_array().unwrap().len() < 30);

    // Paging walks the session in order, page by page.
    let page1 = payload(2);
    assert_eq!(page1["messages"].as_array().unwrap().len(), 5);
    assert!(
        page1["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("fill000")
    );
    assert!(
        page1["messages"][4]["content"]
            .as_str()
            .unwrap()
            .contains("fill004")
    );
    assert_eq!(page1["truncated"], true);
    let page2 = payload(3);
    assert!(
        page2["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("fill005")
    );
    let last = payload(4);
    assert_eq!(last["messages"].as_array().unwrap().len(), 5);
    assert_ne!(last["truncated"], true, "the last page is not cut: {last}");

    // Asking past the maximum clamps to 24 KB — and the whole session fits.
    let wide = payload(5);
    assert!(bytes(5) <= 24 * 1024, "{}", bytes(5));
    assert!(
        bytes(5) > 8 * 1024,
        "the wider cap was honoured: {}",
        bytes(5)
    );
    assert_eq!(wide["messages"].as_array().unwrap().len(), 30);
    assert_ne!(wide["truncated"], true);

    // Search obeys the same cap, with the match total beside it.
    let search = payload(6);
    assert!(bytes(6) <= 8 * 1024, "{}", bytes(6));
    assert_eq!(search["truncated"], true);
    assert_eq!(search["total"], 30);
    assert!(search["results"].as_array().unwrap().len() < 30);

    // One huge message is shrunk, marked, and still within the cap.
    let huge_page = payload(7);
    assert!(bytes(7) <= 8 * 1024, "{}", bytes(7));
    assert_eq!(huge_page["truncated"], true);
    let content = huge_page["messages"][0]["content"].as_str().unwrap();
    assert!(content.ends_with('…'), "shrunk content is marked");
    assert!(content.starts_with("huge huge"));

    // Recent reports its total, and the cap can cut it to nothing.
    let recent = payload(8);
    assert_eq!(recent["total"], 2);
    assert_eq!(recent["sessions"].as_array().unwrap().len(), 2);
    let tiny = payload(9);
    assert!(bytes(9) <= 512, "{}", bytes(9));
    assert_eq!(tiny["truncated"], true);
    assert_eq!(
        tiny["sessions"].as_array().unwrap().len(),
        1,
        "one fits: {tiny}"
    );
}

#[test]
fn mcp_read_handles_huge_offsets_and_oversized_lines() {
    let home = Home::new();
    let app = home.project("app");
    home.session(
        &app,
        "aaaa1111",
        &[
            user("u1", None, &app, "first work"),
            assistant("a1", "u1", &app, "second work"),
        ],
    );
    home.ok(&["sync"]);

    let mut serve = Serve::spawn(&home);
    serve.initialize();

    // L1: offsets at and past i64::MAX page past the end — empty, with the
    // total intact — never a wrap back to the first page, never a panic.
    for (id, offset) in [(2i64, 9223372036854775808u64), (3, u64::MAX)] {
        let read = serve.call(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": "read", "arguments": {"session": "claude-code:aaaa1111", "offset": offset}}}));
        let page = payload_of(&read);
        assert!(
            page["messages"].as_array().unwrap().is_empty(),
            "offset {offset}: {page}"
        );
        assert_eq!(page["total"], 2, "offset {offset}: {page}");
        assert_eq!(
            page["offset"].as_u64(),
            Some(offset),
            "offset {offset}: {page}"
        );
        assert_ne!(page["truncated"], true, "offset {offset}: {page}");
    }

    // L2: an over-long request line is a parse error, consumed to its
    // newline, and the server answers the next request normally.
    let huge = "a".repeat(2 * 1024 * 1024);
    writeln!(serve.input.as_mut().unwrap(), "{huge}").unwrap();
    serve.input.as_mut().unwrap().flush().unwrap();
    let mut line = String::new();
    serve.output.read_line(&mut line).unwrap();
    let refusal: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(refusal["error"]["code"], -32700, "{refusal}");
    let ping = serve.call(json!({"jsonrpc": "2.0", "id": 9, "method": "ping"}));
    assert_eq!(ping["result"], json!({}), "{ping}");

    serve.finish();
}

/// A `serve` process driven line by line, so tests can interleave other
/// processes between its calls.
struct Serve {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
}

impl Serve {
    fn spawn(home: &Home) -> Serve {
        let mut child = home
            .command(&["serve"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let output = BufReader::new(child.stdout.take().unwrap());
        Serve {
            child,
            input,
            output,
        }
    }

    /// Sends one request (with an id) and returns its response.
    fn call(&mut self, request: Value) -> Value {
        writeln!(self.input.as_mut().unwrap(), "{request}").unwrap();
        self.input.as_mut().unwrap().flush().unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("bad response line: {line}"))
    }

    fn initialize(&mut self) -> Value {
        self.call(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}),
        )
    }

    fn search(&mut self, id: i64, query: &str) -> Value {
        self.call(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
                   "params": {"name": "search", "arguments": {"query": query}}}))
    }

    fn finish(mut self) {
        drop(self.input.take());
        let status = self.child.wait().unwrap();
        assert!(status.success(), "serve exited with {status}");
    }
}

fn payload_of(response: &Value) -> Value {
    response["result"]["structuredContent"].clone()
}

/// Another process holding the exclusive lock, as a running sync would;
/// it releases the lock by finishing its sleep on its own.
fn lock_holder(home: &Home, seconds: u64) -> Child {
    let lock_file = home.data().join("sync.lock");
    let marker = home.path().join("lock-held");
    let child = Command::new("flock")
        .args(["-x", lock_file.to_str().unwrap(), "sh", "-c"])
        .arg(format!("touch {}; exec sleep {seconds}", marker.display()))
        .spawn()
        .expect("the flock utility (util-linux) is required for this test");
    for _ in 0..100 {
        if marker.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(marker.exists(), "the lock holder never started");
    child
}

#[test]
fn serve_waits_out_a_writer_and_then_sees_the_sync() {
    let home = Home::new();
    let app = home.project("app");
    home.session(
        &app,
        "aaaa1111",
        &[user("u1", None, &app, "alphaword work")],
    );
    home.ok(&["sync"]);

    let mut serve = Serve::spawn(&home);
    let hello = serve.initialize();
    assert_eq!(hello["result"]["serverInfo"]["name"], "memoryd");

    // While a writer holds the lock, a call waits, fails cleanly as a tool
    // error, and the server stays alive.
    let mut holder = lock_holder(&home, 10);
    let blocked = serve.search(2, "alphaword");
    assert_eq!(blocked["result"]["isError"], true, "{blocked}");
    let text = blocked["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("another memoryd is writing"), "{text}");
    holder.wait().unwrap();

    let after = serve.search(3, "alphaword");
    assert_eq!(
        payload_of(&after)["results"][0]["session"],
        "claude-code:aaaa1111"
    );

    // A sync lands while serve runs; the next call sees it without a restart.
    home.session(&app, "bbbb2222", &[user("v1", None, &app, "betaword work")]);
    home.ok(&["sync"]);
    let fresh = serve.search(4, "betaword");
    assert_eq!(
        payload_of(&fresh)["results"][0]["session"],
        "claude-code:bbbb2222"
    );

    serve.finish();
}

#[test]
fn forget_while_serve_is_running() {
    let home = Home::new();
    let app = home.project("app");
    home.session(
        &app,
        "aaaa1111",
        &[user("u1", None, &app, "preciousword work")],
    );
    home.ok(&["sync"]);

    let mut serve = Serve::spawn(&home);
    serve.initialize();
    let found = serve.search(2, "preciousword");
    assert_eq!(payload_of(&found)["results"].as_array().unwrap().len(), 1);

    // Deleting under a running serve: between calls it holds no snapshot,
    // so the purge completes at once. The text must be gone from every
    // store file — database, WAL and shm alike — while serve is still up.
    let forgotten = home.run(&["forget", "--yes", "aaaa1111"]);
    let forgotten = String::from_utf8_lossy(&forgotten.stdout).into_owned();
    assert!(forgotten.contains("Deleted 1 session"), "{forgotten}");
    assert!(!forgotten.contains("purge"), "{forgotten}");
    assert!(
        home.files_containing("preciousword").is_empty(),
        "text left in {:?}",
        home.files_containing("preciousword")
    );
    let status = home.ok(&["status"]);
    assert!(!status.contains("purge"), "{status}");
    let gone = serve.search(3, "preciousword");
    assert!(
        payload_of(&gone)["results"].as_array().unwrap().is_empty(),
        "{gone}"
    );
    let read = serve.call(json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call",
               "params": {"name": "read", "arguments": {"session": "claude-code:aaaa1111"}}}));
    assert_eq!(read["result"]["isError"], true, "{read}");
    serve.finish();

    // With the reader gone, a sync finishes the purge and the text is out
    // of the files for good.
    home.ok(&["sync"]);
    let status = home.ok(&["status"]);
    assert!(!status.contains("purge     pending"), "{status}");
    assert!(!home.data_contains("preciousword"));
}

#[test]
fn force_killed_reads_leave_the_store_intact() {
    let home = Home::new();
    let app = home.project("app");
    home.session(&app, "aaaa1111", &[user("u1", None, &app, "durable work")]);
    home.ok(&["sync"]);

    // A serve process killed outright (SIGKILL) between calls.
    let mut serve = Serve::spawn(&home);
    serve.initialize();
    let found = serve.search(2, "durable");
    assert_eq!(payload_of(&found)["results"].as_array().unwrap().len(), 1);
    serve.child.kill().unwrap();
    serve.child.wait().unwrap();
    assert!(home.ok(&["status"]).contains("sessions  1"));
    assert_eq!(home.query("SELECT count(*) FROM sessions"), 1);

    // A status process killed while it waits for the writer's lock.
    let mut holder = lock_holder(&home, 10);
    let mut blocked = home.command(&["status"]).spawn().unwrap();
    thread::sleep(Duration::from_millis(300));
    blocked.kill().unwrap();
    blocked.wait().unwrap();
    holder.wait().unwrap();

    assert!(home.ok(&["status"]).contains("sessions  1"));
    assert_eq!(home.counts().sessions, 1);
    assert!(home.data_contains("durable"));
}

#[test]
fn final_scan_covers_stored_rows_on_the_way_out() {
    let home = Home::new();
    let app = home.project("app");
    home.session(
        &app,
        "aaaa1111",
        &[user("u1", None, &app, "innocent start")],
    );
    home.ok(&["sync"]);

    // A secret an older rule set left in a stored row, written straight to
    // the database as a legacy row would be. Ingest never saw it; the final
    // scan of assembled output is what stands between it and the reader.
    let secret = format!("sk-ant-api03-{}", "Ab1Cd2Ef3G".repeat(4));
    let conn = Connection::open(home.database()).unwrap();
    conn.execute(
        "UPDATE messages SET content = ?1 WHERE external_id = 'u1'",
        rusqlite::params![format!("legacyword {secret} tail")],
    )
    .unwrap();
    drop(conn);

    let cli = home.ok(&["search", "legacyword"]);
    assert!(cli.contains("[redacted]"), "{cli}");
    assert!(!cli.contains(&secret), "{cli}");

    let mut serve = Serve::spawn(&home);
    serve.initialize();
    let found = serve.search(2, "legacyword");
    let found_text = found.to_string();
    assert!(!found_text.contains(&secret), "{found_text}");
    assert!(found_text.contains("[redacted]"), "{found_text}");
    let read = serve.call(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
               "params": {"name": "read", "arguments": {"session": "claude-code:aaaa1111"}}}));
    let read_text = read.to_string();
    assert!(!read_text.contains(&secret), "{read_text}");
    assert!(read_text.contains("[redacted]"), "{read_text}");
    serve.finish();
}

#[test]
fn cli_lines_are_final_scanned_whole() {
    // L3: the final scan covers whole assembled CLI lines — forget titles,
    // search session ids, status withheld locators — not just excerpts.
    let home = Home::new();
    let app = home.project("app");
    home.session(
        &app,
        "aaaa1111",
        &[user("u1", None, &app, "innocentword start")],
    );
    home.ok(&["sync"]);
    let secret = format!("sk-ant-api03-{}", "Ab1Cd2Ef3G".repeat(4));

    // A legacy title holding a secret: `forget` listing must not print it.
    let conn = Connection::open(home.database()).unwrap();
    conn.execute(
        "UPDATE sessions SET title = ?1 WHERE external_id = 'aaaa1111'",
        rusqlite::params![format!("look {secret} here")],
    )
    .unwrap();
    drop(conn);
    let listed = home.ok(&["forget"]);
    assert!(!listed.contains(&secret), "title leaked: {listed}");
    assert!(listed.contains("[redacted]"), "{listed}");
    assert!(
        listed.contains("title: look [redacted] here"),
        "title field is labelled: {listed}"
    );

    // A legacy session id holding a secret: the search line must not print it.
    let conn = Connection::open(home.database()).unwrap();
    conn.execute(
        "UPDATE sessions SET external_id = ?1 WHERE external_id = 'aaaa1111'",
        rusqlite::params![secret.clone()],
    )
    .unwrap();
    drop(conn);
    let found = home.ok(&["search", "innocentword"]);
    assert!(found.contains("innocentword"), "{found}");
    assert!(!found.contains(&secret), "session id leaked: {found}");
    assert!(found.contains("[redacted]"), "{found}");

    // A legacy locator holding a secret: the withheld line must not print it.
    let conn = Connection::open(home.database()).unwrap();
    conn.execute(
        "UPDATE sessions SET external_id = 'aaaa1111', locator = ?1, policy_epoch = 'stale' WHERE tool = 'claude-code'",
        rusqlite::params![format!("{secret}loc")],
    )
    .unwrap();
    drop(conn);
    let status = home.ok(&["status"]);
    assert!(status.contains("withheld  1 session"), "{status}");
    assert!(!status.contains(&secret), "locator leaked: {status}");
    assert!(status.contains("[redacted]"), "{status}");
}

#[test]
fn sync_stops_below_the_free_space_floor() {
    let home = Home::new();
    let app = home.project("app");
    home.session(&app, "aaaa1111", &[user("u1", None, &app, "waiting work")]);

    // The floor is set past anything this filesystem could ever have free:
    // the sync must stop safely, load nothing, and say why.
    let out = home
        .command(&["sync"])
        .env("MEMORYD_MIN_FREE_BYTES", u64::MAX.to_string())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.contains("stopped"), "{text}");
    assert!(text.contains("free space"), "{text}");
    assert_eq!(home.counts().sessions, 0);

    // With the floor back to normal, the same sync loads it.
    home.ok(&["sync"]);
    assert_eq!(home.counts().sessions, 1);
}

#[test]
fn a_symlinked_project_directory_is_not_read() {
    let home = Home::new();
    let app = home.project("app");
    let folder: String = app
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    // The transcript really lives elsewhere; only a symlink in the projects
    // folder points at it.
    let real_dir = home.path().join("elsewhere").join(&folder);
    fs::create_dir_all(&real_dir).unwrap();
    write_records(
        &real_dir.join("aaaa1111.jsonl"),
        &[user("u1", None, &app, "boundword work")],
    );
    let projects = home.path().join(".claude/projects");
    fs::create_dir_all(&projects).unwrap();
    std::os::unix::fs::symlink(&real_dir, projects.join(&folder)).unwrap();

    let out = home.ok(&["sync"]);
    assert_eq!(home.counts().sessions, 0, "a symlinked root must not bind");
    assert!(!home.data_contains("boundword"));
    // Refused, but never silently (H1): the sync says so, status shows why.
    assert!(out.contains("problems"), "{out}");
    let status = home.ok(&["status"]);
    assert!(status.contains("withheld  1 session"), "{status}");

    // The same directory, really there: now it binds and loads.
    fs::remove_file(projects.join(&folder)).unwrap();
    fs::rename(&real_dir, projects.join(&folder)).unwrap();
    home.ok(&["sync"]);
    assert_eq!(home.counts().sessions, 1);
    assert!(home.data_contains("boundword"));
}

#[test]
fn a_symlinked_home_is_reported_not_silently_skipped() {
    // H1: every source sits under a HOME that is itself a symlink. Binding
    // refuses symlinked components (by design), but the refusal must be
    // loud — problems in sync and status — never a silent "loaded 0".
    let home = Home::new();
    let app = home.project("app");
    home.session(
        &app,
        "aaaa1111",
        &[user("u1", None, &app, "linkhomeword work")],
    );
    let link_root = tempfile::tempdir().unwrap();
    let link_home = link_root.path().join("linkhome");
    std::os::unix::fs::symlink(home.path(), &link_home).unwrap();

    let via_link = Command::new(MEMORYD)
        .args(["sync"])
        .env_clear()
        .env("HOME", &link_home)
        .output()
        .unwrap();
    let out = success(via_link);
    assert!(out.contains("loaded    0 sessions"), "{out}");
    assert!(out.contains("problems"), "the refusal is reported: {out}");
    assert_eq!(home.counts().sessions, 0);

    let status = Command::new(MEMORYD)
        .args(["status"])
        .env_clear()
        .env("HOME", &link_home)
        .output()
        .unwrap();
    let status = success(status);
    assert!(status.contains("problems"), "{status}");
    assert!(status.contains("aaaa1111.jsonl"), "{status}");
    assert!(
        status.contains("binding"),
        "the reason names the bind: {status}"
    );
    assert!(status.contains("withheld  1 session"), "{status}");

    // With the real HOME the same sync loads the session.
    let out = home.ok(&["sync"]);
    assert!(out.contains("loaded    1 session"), "{out}");
    assert!(home.data_contains("linkhomeword"));
    assert!(
        !home.ok(&["status"]).contains("withheld"),
        "withheld cleared"
    );
}

#[test]
fn an_unreadable_source_withholds_the_prior_snapshot() {
    // M2: a source that stops being readable must not leave its prior
    // snapshot searchable. It is reported and withheld until a clean read.
    let home = Home::new();
    let app = home.project("app");
    let path = home.session(
        &app,
        "aaaa1111",
        &[user("u1", None, &app, "zebrawork kept")],
    );
    home.ok(&["sync"]);
    assert!(home.data_contains("zebrawork"));

    // Replace the transcript with a symlink to a copy beside it: binding
    // refuses to open it, so the source is unreadable to memoryd.
    let backup = path.with_extension("bak");
    fs::rename(&path, &backup).unwrap();
    std::os::unix::fs::symlink(&backup, &path).unwrap();

    let out = home.ok(&["sync"]);
    assert!(out.contains("problems"), "{out}");
    assert_eq!(home.counts().sessions, 1, "the stored row is kept");
    let status = home.ok(&["status"]);
    assert!(status.contains("withheld  1 session"), "{status}");
    assert!(status.contains("[unreadable]"), "{status}");
    // Withheld means invisible: search finds nothing, and says why.
    let found = home.ok(&["search", "zebrawork"]);
    assert!(found.contains("no matches for zebrawork"), "{found}");
    assert!(found.contains("withheld  1 session"), "{found}");

    // Readable again: the clean reload publishes and clears withholding.
    fs::remove_file(&path).unwrap();
    fs::rename(&backup, &path).unwrap();
    let out = home.ok(&["sync"]);
    assert!(out.contains("loaded    1 session"), "{out}");
    assert!(!home.ok(&["status"]).contains("withheld"), "status");
    assert!(home.ok(&["search", "zebrawork"]).contains("aaaa1111"));
}

#[test]
fn the_home_directory_is_not_a_source_root() {
    let home = Home::new();
    let app = home.project("app");
    write_records(
        &home.path().join("direct.jsonl"),
        &[user("u1", None, &app, "homerootword work")],
    );
    write_registry(
        &home,
        r#"
[[tool]]
id = "direct-test"
name = "Direct"
format = "claude-jsonl"
sessions = ["~/*.jsonl"]
"#,
    );
    let out = home.ok(&["sync"]);
    assert_eq!(
        home.counts().sessions,
        0,
        "HOME itself is not a root: {out}"
    );
    assert!(out.contains("problems"), "{out}");
}

#[test]
fn the_store_folder_is_not_a_source_root() {
    let home = Home::new();
    let app = home.project("app");
    home.ok(&["init"]);
    write_records(
        &home.data().join("planted.jsonl"),
        &[user("u1", None, &app, "storedword work")],
    );
    write_registry(
        &home,
        r#"
[[tool]]
id = "planted-test"
name = "Planted"
format = "claude-jsonl"
sessions = ["~/.local/share/memoryd/*.jsonl"]
"#,
    );
    let out = home.ok(&["sync"]);
    assert_eq!(
        home.counts().sessions,
        0,
        "the store folder must not be read as a source: {out}"
    );
    assert!(out.contains("problems"), "{out}");
}

#[test]
fn rewound_messages_are_kept_and_marked() {
    let home = Home::new();
    let app = home.project("app");
    let records = [
        user("u1", None, &app, "start"),
        assistant("a1", "u1", &app, "ready"),
        user("u2", Some("a1"), &app, "first try"),
        user("u3", Some("a1"), &app, "second try"),
    ];
    home.session(&app, "abab1212", &records);
    home.ok(&["sync"]);
    assert_eq!(
        home.query("SELECT count(*) FROM messages WHERE undone = 1"),
        1
    );
    assert_eq!(home.query("SELECT count(*) FROM messages"), 4);
}

#[test]
fn search_hides_rewound_tool_and_system_messages_by_default() {
    // M6: undone, tool and system rows are stored but stay out of search
    // until asked; the default sees user and assistant text only.
    let home = Home::new();
    let app = home.project("app");
    // Tool output is stored in this test, so its search visibility is tested.
    home.config("[privacy]\nstore_tool_output = true\n");
    home.session(
        &app,
        "abab1212",
        &[
            user("u1", None, &app, "start"),
            assistant("a1", "u1", &app, "ready"),
            user("u2", Some("a1"), &app, "rewoundword first try"),
            user("u3", Some("a1"), &app, "second try"),
            tool_call(
                "a2",
                "u3",
                &app,
                "Bash",
                json!({"command": "run toolcallword"}),
            ),
            tool_result("r1", "a2", &app, "toolresultword output"),
            user(
                "u4",
                Some("r1"),
                &app,
                "<task-notification>systemword finished at /tmp/out.txt</task-notification>",
            ),
        ],
    );
    home.ok(&["sync"]);
    assert_eq!(
        home.query("SELECT count(*) FROM messages WHERE undone = 1"),
        1
    );
    assert_eq!(
        home.query("SELECT count(*) FROM messages WHERE role = 'system'"),
        1,
        "the task notification is stored as a system row"
    );

    for word in ["rewoundword", "toolcallword", "toolresultword"] {
        let out = home.ok(&["search", word]);
        assert!(
            out.contains("no matches"),
            "{word} hidden by default: {out}"
        );
    }
    assert!(
        home.ok(&["search", "--include-undone", "rewoundword"])
            .contains("abab1212")
    );
    assert!(
        home.ok(&["search", "--include-tools", "toolcallword"])
            .contains("abab1212")
    );
    assert!(
        home.ok(&["search", "--include-tools", "toolresultword"])
            .contains("abab1212")
    );
    assert!(
        home.ok(&["search", "--include-tools", "rewoundword"])
            .contains("no matches"),
        "tools alone do not surface rewound text"
    );
    assert!(
        home.ok(&["search", "systemword"]).contains("no matches"),
        "system rows are hidden by default"
    );
    assert!(
        home.ok(&["search", "--include-tools", "systemword"])
            .contains("no matches"),
        "tools alone do not surface system rows"
    );
    assert!(
        home.ok(&["search", "--include-system", "systemword"])
            .contains("abab1212"),
        "system rows return on --include-system"
    );

    // The MCP search tool takes the same explicit options.
    let mut serve = Serve::spawn(&home);
    serve.initialize();
    let mut search = |id: i64, arguments: Value| {
        serve.call(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
                   "params": {"name": "search", "arguments": arguments}}))
    };
    let hidden = search(2, json!({"query": "rewoundword"}));
    assert!(
        payload_of(&hidden)["results"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{hidden}"
    );
    let shown = search(3, json!({"query": "rewoundword", "include_undone": true}));
    assert_eq!(
        payload_of(&shown)["results"].as_array().unwrap().len(),
        1,
        "{shown}"
    );
    let tools = search(4, json!({"query": "toolresultword", "include_tools": true}));
    assert_eq!(
        payload_of(&tools)["results"].as_array().unwrap().len(),
        1,
        "{tools}"
    );
    let system_hidden = search(5, json!({"query": "systemword"}));
    assert!(
        payload_of(&system_hidden)["results"]
            .as_array()
            .unwrap()
            .is_empty(),
        "system rows hidden by default over MCP: {system_hidden}"
    );
    let shown_system = search(6, json!({"query": "systemword", "include_system": true}));
    let shown_system = payload_of(&shown_system);
    assert_eq!(
        shown_system["results"].as_array().unwrap().len(),
        1,
        "{shown_system}"
    );
    assert_eq!(
        shown_system["results"][0]["role"], "system",
        "{shown_system}"
    );
    serve.finish();
}

#[test]
fn forget_purges_everything_and_nothing_comes_back() {
    let home = Home::new();
    small_history(&home);
    let app = home.project("app");
    // A fork of aaaa1111: the same first messages, then its own.
    home.session(
        &app,
        "ffff6666",
        &[
            user("u1", None, &app, "zebracorn: why does the build fail?"),
            assistant("a1", "u1", &app, "The linker is missing."),
            user("f1", Some("a1"), &app, "pangolin: try another linker"),
        ],
    );
    home.ok(&["sync"]);
    let before = home.sources();
    for marker in ["zebracorn", "quokkaflux", "pangolin"] {
        assert!(home.data_contains(marker), "{marker}");
    }

    // Without --yes, nothing answering means no.
    let asked = home.ok(&["forget", "aaaa"]);
    assert!(asked.contains("Delete 2 sessions?"), "{asked}");
    assert!(
        asked.contains("title: zebracorn"),
        "title is labelled: {asked}"
    );
    assert!(asked.contains("ffff6666"), "lists the fork: {asked}");
    assert!(asked.contains("Nothing was deleted."), "{asked}");
    assert_eq!(home.counts().sessions, 4);

    let done = home.ok(&["forget", "claude-code:aaaa1111", "--yes", "--copies"]);
    assert!(done.contains("Deleted 3 sessions (6 messages)"), "{done}");
    for marker in ["zebracorn", "quokkaflux", "pangolin", "linker"] {
        assert!(!home.data_contains(marker), "{marker} survived");
    }
    assert!(home.data_contains("narwhal"));
    let again = home.ok(&["sync"]);
    assert!(again.contains("loaded    0 sessions"), "{again}");
    assert!(
        again.contains("skipped   0 excluded, 3 forgotten"),
        "{again}"
    );
    assert_eq!(home.counts().sessions, 1);
    assert_eq!(home.sources(), before, "the tool's files are untouched");
    assert_eq!(
        home.query(
            "SELECT count(*) FROM tombstones WHERE length(hash) <> 64 OR hash GLOB '*[^0-9a-f]*'"
        ),
        0,
        "tombstones are hashes"
    );

    // A later resume carries the forgotten messages back in a new file.
    home.session(
        &app,
        "gggg7777",
        &[
            user("u1", None, &app, "zebracorn: why does the build fail?"),
            user("g1", Some("u1"), &app, "wombat: continue"),
        ],
    );
    home.ok(&["sync"]);
    assert!(home.data_contains("wombat"));
    assert!(!home.data_contains("zebracorn"));
}

#[test]
fn forget_rechecks_the_preview_after_the_prompt() {
    use std::io::Read;

    let home = Home::new();
    let app = home.project("app");
    home.session(&app, "aaaa1111", &[user("u1", None, &app, "precious work")]);
    home.ok(&["sync"]);

    // Start a forget and wait until it is asking. No lock is held at the
    // prompt, so a sync meanwhile must not deadlock — and must invalidate
    // the preview, because it changes the store generation.
    let mut child = home
        .command(&["forget", "aaaa1111"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut seen = String::new();
    let mut byte = [0u8; 1];
    while !seen.contains("Delete 1 session?") {
        assert_eq!(
            stdout.read(&mut byte).unwrap(),
            1,
            "forget ended early: {seen}"
        );
        seen.push_str(std::str::from_utf8(&byte).unwrap());
    }
    home.session(&app, "cccc9999", &[user("v1", None, &app, "new session")]);
    home.ok(&["sync"]);

    child.stdin.as_mut().unwrap().write_all(b"y\n").unwrap();
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success(), "the stale preview must be refused");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("changed since the preview"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(home.counts().sessions, 2, "nothing was deleted");
    assert!(home.data_contains("precious"));
}

#[test]
fn reads_in_another_process_write_nothing_while_a_writer_holds_the_lock() {
    let home = Home::new();
    let app = home.project("app");
    home.session(&app, "aaaa1111", &[user("u1", None, &app, "precious work")]);
    home.ok(&["sync"]);

    let dir = home.data();
    let listing = || {
        let mut found = BTreeMap::new();
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            found.insert(
                path.file_name().unwrap().to_string_lossy().into_owned(),
                fs::read(&path).unwrap(),
            );
        }
        found
    };
    let before = listing();
    assert!(before.contains_key("memory.db"), "{before:?}");
    // A read may leave SQLite's own -wal/-shm behind (owner-only, C12 as
    // amended); everything else must be byte-identical.
    let assert_only_sidecars_added = |after: &BTreeMap<String, Vec<u8>>| {
        for (name, bytes) in &before {
            if name.ends_with("-shm") {
                continue;
            }
            assert_eq!(after.get(name), Some(bytes), "{name} changed by a read");
        }
        for name in after.keys() {
            if !before.contains_key(name) {
                assert!(
                    name.ends_with("-wal") || name.ends_with("-shm"),
                    "read created {name}"
                );
                let mode = fs::metadata(dir.join(name)).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "{name} is not owner-only");
            }
        }
    };

    // Another process holds the exclusive lock, as a running sync would.
    let lock_file = dir.join("sync.lock");
    let marker = home.path().join("lock-held");
    let mut holder = Command::new("flock")
        .args(["-x", lock_file.to_str().unwrap(), "sh", "-c"])
        .arg(format!("touch {}; exec sleep 10", marker.display()))
        .spawn()
        .expect("the flock utility (util-linux) is required for this test");
    for _ in 0..100 {
        if marker.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(marker.exists(), "the lock holder never started");

    // A read in its own process waits, fails cleanly, and writes nothing.
    let blocked = home.run(&["status"]);
    assert!(!blocked.status.success(), "status must not jump the lock");
    assert!(
        String::from_utf8_lossy(&blocked.stderr).contains("another memoryd is writing"),
        "{}",
        String::from_utf8_lossy(&blocked.stderr)
    );
    assert_eq!(listing(), before, "the blocked read wrote nothing");

    // Let the holder finish on its own: killing the flock wrapper would
    // leave its child holding the lock. Its 10 seconds outlast the blocked
    // read above (which gives up after 5).
    holder.wait().unwrap();

    // Unblocked, the same read succeeds and still writes nothing.
    let status = home.ok(&["status"]);
    assert!(status.contains("sessions  1"), "{status}");
    assert_only_sidecars_added(&listing());

    // A real sync and a real read, in two processes at once: the sync
    // lands, and the store is intact afterwards either way.
    home.session(
        &app,
        "bbbb2222",
        &[user("v1", None, &app, "second session")],
    );
    let sync = home.command(&["sync"]).spawn().unwrap();
    let racing = home.run(&["status"]);
    let sync_out = sync.wait_with_output().unwrap();
    assert!(
        sync_out.status.success(),
        "{}",
        String::from_utf8_lossy(&sync_out.stderr)
    );
    // The racing read either saw the old store, waited for the lock and saw
    // the new one, or timed out cleanly — never a torn one.
    assert!(
        racing.status.success()
            || String::from_utf8_lossy(&racing.stderr).contains("another memoryd is writing"),
        "{}",
        String::from_utf8_lossy(&racing.stderr)
    );
    assert_eq!(home.query("SELECT count(*) FROM sessions"), 2);
    assert!(home.ok(&["status"]).contains("sessions  2"));
}

#[test]
fn a_kept_fork_keeps_its_copies() {
    let home = Home::new();
    let app = home.project("app");
    let shared = [user("u1", None, &app, "shared start")];
    home.session(&app, "aaaa0000", &shared);
    home.session(
        &app,
        "bbbb0000",
        &[shared[0].clone(), user("u2", Some("u1"), &app, "fork only")],
    );
    home.ok(&["sync"]);
    let out = home.ok(&["forget", "aaaa", "--yes"]);
    assert!(out.contains("Deleted 1 session (1 message)"), "{out}");
    assert!(out.contains("--copies"), "{out}");
    home.ok(&["sync"]);
    assert_eq!(home.query("SELECT count(*) FROM messages"), 2);
}

#[test]
fn forget_picks_sessions_by_id_or_folder() {
    let home = Home::new();
    small_history(&home);
    let app = home.project("app");
    home.session(&app, "aaaa9999", &[user("x1", None, &app, "another")]);
    home.ok(&["sync"]);

    let list = home.ok(&["forget"]);
    assert!(list.contains("claude-code:aaaa1111 "), "{list}");
    assert!(list.contains("claude-code:bbbb2222 "), "{list}");
    assert!(
        !list.contains("f00d"),
        "subagents follow their parent: {list}"
    );

    for (query, error) in [
        ("zzzz", "no stored session"),
        ("aaaa", "matches 3 sessions"),
        ("", "can't be empty"),
    ] {
        let out = home.run(&["forget", query, "--yes"]);
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(error),
            "{query:?}"
        );
    }
    assert_eq!(home.counts().sessions, 4);

    let code = home.path().join("code/web");
    let out = home.ok(&["forget", "--dir", code.to_str().unwrap(), "--yes"]);
    assert!(out.contains("Deleted 1 session (1 message)"), "{out}");
    assert_eq!(home.counts().sessions, 3);
}

#[test]
fn a_reader_holding_the_log_delays_the_purge() {
    let home = Home::new();
    small_history(&home);
    home.ok(&["sync"]);

    let reader = Connection::open(home.database()).unwrap();
    reader.execute_batch("BEGIN").unwrap();
    let count: i64 = reader
        .query_row("SELECT count(*) FROM messages", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 4);

    // The deletion commits, but the reader's snapshot blocks the truncate:
    // forget says so instead of failing, and status keeps showing it.
    let forget = home.run(&["forget", "bbbb", "--yes"]);
    assert!(
        forget.status.success(),
        "{}",
        String::from_utf8_lossy(&forget.stderr)
    );
    let out = String::from_utf8_lossy(&forget.stdout).into_owned();
    assert!(out.contains("Deleted 1 session"), "{out}");
    assert!(out.contains("purge     pending"), "{out}");
    let status = home.ok(&["status"]);
    assert!(status.contains("purge     pending"), "{status}");

    // Where the text is: in the not-yet-checkpointed pages or the log, but
    // never in the -shm wal-index (page numbers and hashes, no text).
    let holding = home.files_containing("narwhal");
    assert!(!holding.is_empty(), "pending text is somewhere on disk");
    assert!(
        holding.iter().all(|name| !name.ends_with("-shm")),
        "text in the shm index: {holding:?}"
    );

    drop(reader);
    home.ok(&["sync"]);
    assert!(home.files_containing("narwhal").is_empty());
    assert!(!home.data_contains("narwhal"));
    assert!(!home.ok(&["status"]).contains("purge"));
}

#[test]
fn excluded_projects_are_never_stored() {
    let home = Home::new();
    let private = home.project("private");
    home.session(
        &private,
        "cafe0001",
        &[user("p1", None, &private, "xylophonic secret plans")],
    );
    let app = home.project("app");
    home.session(&app, "cafe0002", &[user("u1", None, &app, "public work")]);
    home.config("[privacy]\nexclude_projects = [\"~/code/private/**\"]\n");

    for _ in 0..2 {
        let out = home.ok(&["sync"]);
        assert!(out.contains("skipped   1 excluded, 0 forgotten"), "{out}");
    }
    assert!(!home.data_contains("xylophonic"));
    assert_eq!(home.counts().sessions, 1);

    home.config("[privacy]\nexclude_projects = [\"~/code/**\"]\n");
    let out = home.ok(&["sync"]);
    assert!(
        out.contains("1 session from excluded projects still stored"),
        "{out}"
    );
}

#[test]
fn credentials_are_never_opened() {
    let home = Home::new();
    small_history(&home);
    let claude = home.path().join(".claude");
    let app = home.project("app");
    let folder = home
        .transcript(&app, "aaaa1111")
        .parent()
        .unwrap()
        .to_path_buf();
    for file in [
        claude.join(".credentials.json"),
        claude.join("auth.json"),
        folder.join(".credentials.json"),
    ] {
        fs::write(&file, "{\"token\": \"marmaladecredential\"}").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
    }
    let out = home.ok(&["sync"]);
    assert!(!out.contains("problems"), "{out}");
    assert!(!home.data_contains("marmaladecredential"));
}

#[test]
fn one_sync_at_a_time() {
    let home = Home::new();
    small_history(&home);
    home.ok(&["init"]);
    let lock = memoryd::lock::acquire(&home.data()).unwrap();
    let spawn = || {
        home.command(&["sync"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let mut children = [spawn(), spawn()];
    thread::sleep(Duration::from_millis(500));
    for child in &mut children {
        assert!(child.try_wait().unwrap().is_none(), "waits for the lock");
    }
    assert_eq!(home.counts().sessions, 0);

    drop(lock);
    let outputs = children.map(|child| success(child.wait_with_output().unwrap()));
    let loaded = |n: &str| outputs.iter().filter(|out| out.contains(n)).count();
    assert_eq!(loaded("loaded    3 sessions"), 1, "{outputs:?}");
    assert_eq!(loaded("loaded    0 sessions"), 1, "{outputs:?}");
}

#[test]
fn init_records_where_the_sources_are() {
    let home = Home::new();
    let app = home.project("app");
    let moved = home.path().join("elsewhere");
    let dir = moved.join("projects/-app");
    fs::create_dir_all(&dir).unwrap();
    write_records(
        &dir.join("abcd0001.jsonl"),
        &[user("u1", None, &app, "moved")],
    );

    let init = home
        .command(&["init"])
        .env("CLAUDE_CONFIG_DIR", &moved)
        .output()
        .unwrap();
    assert!(success(init).contains("keeps its copy"));
    // An agent's environment lacks the variable.
    let out = home.ok(&["sync"]);
    assert!(out.contains("loaded    1 session "), "{out}");
}

#[test]
fn stored_bodies_are_capped_at_256_kib() {
    // M5/plan limits: no stored body exceeds 256 KiB, however long the
    // source text is; both ends survive, marked.
    let home = Home::new();
    let app = home.project("app");
    let body = format!("headmarker {} tailmarker", "filler ".repeat(90_000));
    home.session(&app, "aaaa1111", &[user("u1", None, &app, &body)]);
    home.ok(&["sync"]);
    let longest: i64 = home.query("SELECT max(length(content)) FROM messages");
    assert!(longest <= 256 * 1024, "stored body is {longest} bytes");
    assert!(home.data_contains("headmarker"));
    assert!(home.data_contains("tailmarker"));
    assert!(home.data_contains("bytes cut"));
}

#[test]
fn a_large_transcript_is_streamed() {
    let home = Home::new();
    let app = home.project("big");
    let path = home.transcript(&app, "b16b0001");
    // 200 MB of tool output in records of 1 MB.
    let output = "compiling module: ok\n".repeat(50_000);
    let mut file = BufWriter::new(File::create(&path).unwrap());
    writeln!(file, "{}", user("u0", None, &app, "run the build")).unwrap();
    for i in 0..200 {
        let call = format!("c{i}");
        let parent = if i == 0 {
            "u0".to_string()
        } else {
            format!("r{}", i - 1)
        };
        let input = json!({"command": "make"});
        writeln!(file, "{}", tool_call(&call, &parent, &app, "Bash", input)).unwrap();
        writeln!(
            file,
            "{}",
            tool_result(&format!("r{i}"), &call, &app, &output)
        )
        .unwrap();
    }
    file.flush().unwrap();
    drop(file);
    assert!(fs::metadata(&path).unwrap().len() > 200 * 1024 * 1024);
    // Opting in keeps this a test of streaming stored output, cut on the way.
    home.config("[privacy]\nstore_tool_output = true\n");

    // 160 MB of address space: less than the file, so it can't be held whole.
    let out = Command::new("/bin/sh")
        .args([
            "-c",
            "ulimit -v 163840 && exec \"$0\" \"$@\"",
            MEMORYD,
            "sync",
        ])
        .env_clear()
        .env("HOME", home.path())
        .output()
        .unwrap();
    let out = success(out);
    assert!(out.contains("loaded    1 session (401 messages)"), "{out}");
}

#[test]
fn inventory_works_before_sync_and_pages_without_returning_config_values() {
    let home = Home::new();
    let dir = home.path().join(".codex");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("config.toml"),
        "[mcp_servers.first]\ncommand='never-run'\n[mcp_servers.second]\nurl='private-endpoint'",
    )
    .unwrap();
    let mut child = home
        .command(&["serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"inventory","arguments":{"category":"mcp","offset":1,"limit":1}}});
    writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
    let output = child.wait_with_output().unwrap();
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    let data = &response["result"]["structuredContent"];
    assert_eq!(data["counts"]["mcp"], 2);
    assert_eq!(data["entries"][0]["name"], "second");
    assert!(!response.to_string().contains("private-endpoint"));
    assert!(!home.database().exists());
}
