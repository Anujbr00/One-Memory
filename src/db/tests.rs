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
        "INSERT INTO messages (session_id, seq, role, kind, content) VALUES (1, ?1, ?2, ?3, ?4)",
        params![seq, role, kind, text],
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
    assert_eq!(hits(conn, "messages_fts", "decision"), 1, "stemmed");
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
    assert_eq!(store.schema_version().unwrap(), 2);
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
    assert_eq!(store.schema_version().unwrap(), 2);
    assert_eq!(hits(&store.conn, "messages_fts", "older"), 1);
    assert_eq!(store.counts().unwrap().messages, 1);
}
