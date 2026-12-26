//! Behaviour the schema guarantees: full-text indexes stay in step, sessions
//! outlive the files they came from, and older databases migrate.

use rusqlite::params;

use super::*;

/// A store with one project, one source and one session.
fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("memory.db")).unwrap();
    store
        .conn
        .execute_batch(
            "INSERT INTO projects (id, identity_key, name, created_at, updated_at)
                 VALUES (1, 'path:/p', 'p', 0, 0);
             INSERT INTO sources (id, tool, path, stat_signature, adapter_version, first_seen_at)
                 VALUES (1, 'claude-code', '/a.jsonl', 's', 1, 0);
             INSERT INTO sessions (id, tool, external_id, project_id, content_hash, ingested_at)
                 VALUES (1, 'claude-code', 'x', 1, 'h', 0);
             INSERT INTO session_sources VALUES (1, 1);",
        )
        .unwrap();
    (dir, store)
}

fn hits(conn: &Connection, table: &str, query: &str) -> i64 {
    conn.query_row(
        &format!("SELECT count(*) FROM {table} WHERE {table} MATCH ?1"),
        [query],
        |row| row.get(0),
    )
    .unwrap()
}

fn add_message(conn: &Connection, seq: i64, role: &str, kind: &str, text: &str) {
    conn.execute(
        "INSERT INTO messages (session_id, seq, role, kind, content, search_parts)
         VALUES (1, ?1, ?2, ?3, ?4, ?5)",
        params![seq, role, kind, text, identifier_parts(text)],
    )
    .unwrap();
}

#[test]
fn enum_strings_satisfy_the_check_constraints() {
    let (_dir, store) = store();
    let conn = &store.conn;
    let mut seq = 0;
    for role in Role::ALL {
        for kind in Kind::ALL {
            add_message(conn, seq, role.as_str(), kind.as_str(), "x");
            seq += 1;
        }
    }
    for action in Action::ALL {
        conn.execute(
            "INSERT INTO session_files (session_id, path, action) VALUES (1, '/f', ?1)",
            [action.as_str()],
        )
        .unwrap();
    }
    let bad = conn.execute(
        "INSERT INTO messages (session_id, seq, role, kind, content) VALUES (1, 999, 'robot', 'text', '')",
        [],
    );
    assert!(bad.is_err());
}

#[test]
fn message_search_follows_inserts_updates_and_deletes() {
    let (_dir, store) = store();
    let conn = &store.conn;
    add_message(
        conn,
        0,
        "user",
        "text",
        "Two decisions about get_project_context",
    );
    // C10: no stemming under the v1.7 tokenizer.
    assert_eq!(hits(conn, "messages_fts", "decision"), 0, "not stemmed");
    assert_eq!(hits(conn, "messages_fts", "decisions"), 1);
    assert_eq!(hits(conn, "messages_fts", "\"get_project_context\""), 1);

    conn.execute("UPDATE messages SET content = 'redacted'", [])
        .unwrap();
    assert_eq!(hits(conn, "messages_fts", "decision"), 0);
    assert_eq!(hits(conn, "messages_fts", "redacted"), 1);

    // Deleting the session cascades to messages, which updates the index.
    conn.execute("DELETE FROM sessions WHERE id = 1", [])
        .unwrap();
    assert_eq!(hits(conn, "messages_fts", "redacted"), 0);
    conn.execute(
        "INSERT INTO messages_fts (messages_fts, rank) VALUES ('integrity-check', 1)",
        [],
    )
    .unwrap();
}

#[test]
fn memory_search_covers_summaries_and_notes() {
    let (_dir, store) = store();
    let conn = &store.conn;
    conn.execute_batch(
        "INSERT INTO session_summaries
             (session_id, input_hash, model, prompt_version, summary, decisions, created_at)
             VALUES (1, 'h', 'm', 1, 'Chose SQLite', '[\"use FTS5\"]', 0);
         INSERT INTO project_summaries
             (project_id, input_hash, model, prompt_version, status, created_at)
             VALUES (1, 'h', 'm', 1, 'Watcher in progress', 0);
         INSERT INTO notes (project_id, body, created_at) VALUES (1, 'Deploys go to hetzner', 0);",
    )
    .unwrap();
    for term in ["sqlite", "fts5", "watcher", "hetzner"] {
        assert_eq!(hits(conn, "memory_fts", term), 1, "{term}");
    }

    conn.execute(
        "INSERT INTO session_summaries
             (session_id, input_hash, model, prompt_version, summary, created_at)
             VALUES (1, 'h2', 'm', 1, 'Moved to Postgres', 1)
             ON CONFLICT (session_id) DO UPDATE SET
                 summary = excluded.summary, decisions = excluded.decisions,
                 input_hash = excluded.input_hash",
        [],
    )
    .unwrap();
    assert_eq!(hits(conn, "memory_fts", "sqlite OR fts5"), 0);
    assert_eq!(hits(conn, "memory_fts", "postgres"), 1);

    conn.execute("DELETE FROM projects WHERE id = 1", [])
        .unwrap();
    conn.execute("DELETE FROM sessions WHERE id = 1", [])
        .unwrap();
    let left: i64 = conn
        .query_row("SELECT count(*) FROM memory_fts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(left, 0);
}

#[test]
fn identifier_parts_are_indexed_beside_exact_tokens() {
    // C10 as amended: exact identifiers match as tokens, and their parts
    // match as parts.
    assert_eq!(
        identifier_parts("call replace_rows and getHTTPResponse now"),
        "replace rows get http response"
    );
    let (_dir, store) = store();
    let conn = &store.conn;
    add_message(
        conn,
        0,
        "assistant",
        "text",
        "call replace_rows after getHTTPResponse",
    );
    for query in ["\"replace_rows\"", "rows", "replace", "http", "response"] {
        assert_eq!(hits(conn, "messages_fts", query), 1, "{query}");
    }
    assert_eq!(hits(conn, "messages_fts", "\"replace rows\""), 1);
    conn.execute(
        "INSERT INTO messages_fts (messages_fts, rank) VALUES ('integrity-check', 1)",
        [],
    )
    .unwrap();
}

#[test]
fn generation_moves_on_committed_loads_and_withheld_reports_why() {
    let (_dir, mut store) = store();
    assert_eq!(store.generation().unwrap(), Some(0));
    assert!(store.store_id().unwrap().is_some());

    // The helper session was stored under another (empty) epoch.
    let withheld = store.withheld("epoch1").unwrap();
    assert_eq!(withheld.len(), 1);
    assert_eq!(withheld[0].category, "policy");
    store
        .conn
        .execute("UPDATE sessions SET policy_epoch = 'epoch1'", [])
        .unwrap();
    assert!(store.withheld("epoch1").unwrap().is_empty());

    let redactor = Redactor::new(&[]).unwrap();
    let session = redactor.id("x");
    store
        .withhold(
            "claude-code",
            &session,
            &redactor.text("/a.jsonl"),
            "incomplete",
            &redactor.text("2 records could not be read, the first at line 3"),
            "epoch1",
            Some(3),
        )
        .unwrap();
    let withheld = store.withheld("epoch1").unwrap();
    assert_eq!(withheld.len(), 1);
    assert_eq!(withheld[0].category, "incomplete");
    assert!(withheld[0].reason.contains("line 3"), "{withheld:?}");
    assert!(withheld[0].since.is_some());

    let mut writer = store.session_writer("claude-code", &session).unwrap();
    writer
        .message(NewMessage {
            external_id: SafeId::local((0, 1, 0)),
            role: Role::User,
            kind: Kind::Text,
            tool_name: None,
            content: redactor.text("hello replace_rows"),
            created_at: None,
            undone: false,
            source_line: Some(1),
            source_block: Some(0),
        })
        .unwrap();
    writer
        .finish(&SessionMeta {
            parent: None,
            title: None,
            cwd: None,
            project: None,
            fingerprint: "fp".to_string(),
            redaction_version: "1".to_string(),
            complete: true,
            locator: Some(redactor.text("/a.jsonl")),
            policy_epoch: "epoch1".to_string(),
        })
        .unwrap();

    assert_eq!(store.generation().unwrap(), Some(1));
    assert!(store.withheld("epoch1").unwrap().is_empty());
    assert_eq!(hits(&store.conn, "messages_fts", "rows"), 1);
}

#[test]
fn readonly_open_leaves_the_database_untouched_and_refuses_writes() {
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    {
        let store = Store::open(&path).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO sessions (id, tool, external_id, content_hash, ingested_at)
                 VALUES (1, 'claude-code', 'x', 'h', 0)",
                [],
            )
            .unwrap();
        add_message(&store.conn, 0, "user", "text", "kept");
    }
    let snapshot = || {
        let mut found = BTreeMap::new();
        for entry in std::fs::read_dir(dir.path()).unwrap() {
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
    let before = snapshot();

    let store = Store::open_readonly(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), 4);
    assert_eq!(store.counts().unwrap().messages, 1);
    // While the read connection is open, any sidecar SQLite has made beside
    // the database is owner-only, like the database file itself.
    for suffix in ["-wal", "-shm"] {
        let sidecar = dir.path().join(format!("memory.db{suffix}"));
        if sidecar.exists() {
            let mode = std::fs::metadata(&sidecar).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{sidecar:?} is not owner-only");
        }
    }
    assert!(
        store
            .conn
            .execute("INSERT INTO state (key, value) VALUES ('x', 'y')", [])
            .is_err(),
        "query_only refuses writes"
    );
    drop(store);
    let after = snapshot();
    // The database file is untouched. The only files a read may leave
    // behind are SQLite's own -wal/-shm, owner-only like the database
    // itself (C12 as amended); -shm contents are SQLite's business.
    let is_sidecar = |path: &Path| {
        let name = path.file_name().unwrap().to_string_lossy();
        name.ends_with("-wal") || name.ends_with("-shm")
    };
    for (path, (bytes, mtime)) in &after {
        match before.get(path) {
            None => {
                assert!(is_sidecar(path), "created {}", path.display());
                let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "{} is not owner-only", path.display());
            }
            Some((before_bytes, before_mtime)) => {
                if is_sidecar(path) {
                    continue;
                }
                assert_eq!(before_bytes, bytes, "bytes changed {}", path.display());
                assert_eq!(before_mtime, mtime, "mtime changed {}", path.display());
            }
        }
    }
    for path in before.keys() {
        assert!(after.contains_key(path), "removed {}", path.display());
    }
}

#[test]
fn sessions_outlive_their_source_files() {
    let (_dir, store) = store();
    add_message(&store.conn, 0, "user", "text", "kept");
    store.conn.execute("DELETE FROM sources", []).unwrap();
    assert_eq!(
        store.counts().unwrap(),
        Counts {
            sessions: 1,
            projects: 1,
            messages: 1,
            ..Counts::default()
        }
    );
}

#[test]
fn reopening_is_a_no_op_and_newer_schemas_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    Store::open(&path).unwrap();
    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), 4);
    store
        .conn
        .execute_batch("PRAGMA user_version = 99")
        .unwrap();
    drop(store);
    let error = Store::open(&path).err().unwrap().to_string();
    assert!(error.contains("newer"), "{error}");
}

#[test]
fn a_stage_1_database_migrates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(MIGRATIONS[0]).unwrap();
    conn.pragma_update(None, "user_version", 1).unwrap();
    conn.execute_batch(
        "INSERT INTO sessions (id, tool, external_id, content_hash, ingested_at)
             VALUES (1, 'claude-code', 'x', 'h', 0);
         INSERT INTO messages (session_id, seq, role, kind, content)
             VALUES (1, 0, 'user', 'text', 'older words');",
    )
    .unwrap();
    drop(conn);

    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), 4);
    assert_eq!(hits(&store.conn, "messages_fts", "older"), 1);
    assert_eq!(store.counts().unwrap().messages, 1);
}

#[test]
fn search_finds_identifier_parts_and_hides_withheld() {
    let (_dir, mut store) = store();
    {
        let conn = &store.conn;
        conn.execute("UPDATE sessions SET policy_epoch = 'e1' WHERE id = 1", [])
            .unwrap();
        add_message(
            conn,
            0,
            "user",
            "text",
            "call replace_rows then getHTTPResponse",
        );
    }

    // Amended C10 at the store level: parts, exact tokens, and no stemming.
    for query in ["replace", "rows", "replace_rows", "http", "get"] {
        let (hits, total) = store
            .search("e1", query, 10, SearchOptions::default())
            .unwrap();
        assert_eq!(hits.len(), 1, "{query}");
        assert_eq!(total, 1, "{query}");
        assert_eq!(hits[0].external_id, "x");
        assert!(hits[0].excerpt.contains("replace_rows"), "{query}");
    }
    assert!(
        store
            .search("e1", "row", 10, SearchOptions::default())
            .unwrap()
            .0
            .is_empty(),
        "no stemming"
    );
    assert_eq!(
        store
            .search("other-epoch", "replace", 10, SearchOptions::default())
            .unwrap()
            .0
            .len(),
        0
    );

    // Quarantined: invisible to search, recent and read alike, but reported.
    store
        .conn
        .execute(
            "INSERT INTO quarantine (tool, session_external_id, category, detail, first_seen_at, last_seen_at)
             VALUES ('claude-code', 'x', 'incomplete', 'broken', 1, 1)",
            [],
        )
        .unwrap();
    assert!(
        store
            .search("e1", "replace", 10, SearchOptions::default())
            .unwrap()
            .0
            .is_empty()
    );
    assert!(store.recent("e1", 10).unwrap().is_empty());
    assert!(
        store
            .session_messages("e1", "claude-code", "x", 0, 10)
            .unwrap()
            .is_none()
    );
    let withheld = store.withheld("e1").unwrap();
    assert_eq!(withheld.len(), 1);
    assert_eq!(withheld[0].category, "incomplete");
}

#[test]
fn read_returns_messages_in_order_and_recent_is_newest_first() {
    let (_dir, mut store) = store();
    let conn = &store.conn;
    conn.execute_batch(
        "UPDATE sessions SET policy_epoch = 'e1', started_at = 100 WHERE id = 1;
         INSERT INTO sessions (id, tool, external_id, content_hash, ingested_at, policy_epoch, started_at)
         VALUES (2, 'claude-code', 'y', 'h', 0, 'e1', 200);",
    )
    .unwrap();
    add_message(conn, 0, "user", "text", "first");
    add_message(conn, 1, "assistant", "text", "second");

    let recent = store.recent("e1", 10).unwrap();
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0].external_id, "y");

    let (messages, total) = store
        .session_messages("e1", "claude-code", "x", 0, 10)
        .unwrap()
        .unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(total, 2);
    // Paging: the second page holds the second message only.
    let (page, _) = store
        .session_messages("e1", "claude-code", "x", 1, 1)
        .unwrap()
        .unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].content, "second");
    assert_eq!(messages[0].content, "first");
    assert_eq!(messages[1].role, "assistant");
    assert!(
        store
            .session_messages("e1", "claude-code", "nope", 0, 10)
            .unwrap()
            .is_none()
    );
}

#[test]
fn search_hides_undone_tool_and_system_rows_unless_asked() {
    // M6: rewound (undone) messages, tool rows and system rows stay stored
    // but are out of default search; each kind returns only on its
    // explicit option. Default search sees user and assistant text only.
    let (_dir, mut store) = store();
    {
        let conn = &store.conn;
        conn.execute("UPDATE sessions SET policy_epoch = 'e1' WHERE id = 1", [])
            .unwrap();
        add_message(conn, 0, "user", "text", "visibleword kept");
        add_message(conn, 1, "user", "text", "rewoundword dropped");
        conn.execute("UPDATE messages SET undone = 1 WHERE seq = 1", [])
            .unwrap();
        add_message(conn, 2, "tool", "tool_result", "toolresultword body");
        add_message(
            conn,
            3,
            "assistant",
            "tool_call",
            "{\"command\": \"toolcallword\"}",
        );
        add_message(conn, 4, "system", "text", "systemword notification");
    }
    let mut find =
        |query: &str, options: SearchOptions| store.search("e1", query, 10, options).unwrap();
    let plain = SearchOptions::default();
    for query in [
        "rewoundword",
        "toolresultword",
        "toolcallword",
        "systemword",
    ] {
        let (hits, total) = find(query, plain);
        assert!(hits.is_empty() && total == 0, "default hides {query}");
    }
    assert_eq!(find("visibleword", plain).1, 1);

    let undone = SearchOptions {
        include_undone: true,
        ..Default::default()
    };
    assert_eq!(find("rewoundword", undone).1, 1);
    assert_eq!(find("toolresultword", undone).1, 0, "still no tools");

    let tools = SearchOptions {
        include_tools: true,
        ..Default::default()
    };
    assert_eq!(find("toolresultword", tools).1, 1);
    assert_eq!(find("toolcallword", tools).1, 1);
    assert_eq!(find("rewoundword", tools).1, 0, "still no undone");
    assert_eq!(find("systemword", tools).1, 0, "still no system rows");

    let system = SearchOptions {
        include_system: true,
        ..Default::default()
    };
    assert_eq!(find("systemword", system).1, 1);
    assert_eq!(find("toolresultword", system).1, 0, "still no tools");

    let both = SearchOptions {
        include_undone: true,
        include_tools: true,
        ..Default::default()
    };
    assert_eq!(find("rewoundword", both).1, 1);
    assert_eq!(find("toolcallword", both).1, 1);
    assert_eq!(find("systemword", both).1, 0, "system stays opt-in");
}

#[test]
fn search_deadline_aborts_a_long_query() {
    let (_dir, mut store) = store();
    store.arm_deadline(std::time::Duration::ZERO).unwrap();
    let run = store.conn.execute_batch(
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 200000)
         SELECT count(*) FROM c",
    );
    assert!(run.is_err(), "a zero budget must abort the query");
}
