//! MCP over stdio (stage 2B, C18): exactly three read-only tools —
//! `search`, `recent`, `read`. No network and no writes: calls read through
//! a cached read-only connection (refreshed when the store changes), and every
//! result reports withheld sessions with their reasons (C17) instead of
//! silently omitting them. Stdout is the protocol channel; nothing else
//! may print there.

use std::fs;
use std::io::{self, BufRead, BufWriter, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::db::{Store, WithheldSession};
use crate::lock;

const SUPPORTED: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18"];
const LATEST: &str = "2025-03-26";
const DEFAULT_LIMIT: usize = 20;

/// Serves until stdin closes. `database` is the store path; `epoch` is the
/// current policy epoch, against which withheld sessions are judged.
pub fn serve(database: &Path, epoch: &str) -> Result<()> {
    let stdin = io::stdin().lock();
    let mut out = BufWriter::new(io::stdout().lock());
    let mut live = Live::new(database);
    for line in stdin.lines() {
        let line = line.context("reading stdin")?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(response) = handle(&line, &mut live, epoch) {
            writeln!(out, "{response}")?;
            out.flush()?;
        }
    }
    Ok(())
}

/// Identity of the database and WAL files, so a changed store is re-read.
type Stamp = (u64, i64, i64, u64);

fn stamp_of(path: &Path) -> Option<Stamp> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.len(), meta.mtime(), meta.mtime_nsec(), meta.ino()))
}

/// The cached read connection, refreshed when the live files change.
struct Live<'a> {
    database: &'a Path,
    store: Option<Store>,
    stamp: Option<(Option<Stamp>, Option<Stamp>)>,
}

impl<'a> Live<'a> {
    fn new(database: &'a Path) -> Live<'a> {
        Live {
            database,
            store: None,
            stamp: None,
        }
    }

    fn store(&mut self) -> Result<&Store> {
        ensure!(
            self.database.exists(),
            "no store yet; run `memoryd sync` first"
        );
        let dir = self
            .database
            .parent()
            .context("the database has no folder")?;
        // Brief shared lock while (re)opening, as in `status`.
        let _lock = lock::acquire_shared_if_present(dir, Duration::from_secs(5))?;
        let mut wal = self.database.as_os_str().to_owned();
        wal.push("-wal");
        let stamp = (stamp_of(self.database), stamp_of(Path::new(&wal)));
        if self.store.is_none() || self.stamp != Some(stamp) {
            let store = Store::open_readonly(self.database)?;
            ensure!(
                store.schema_version()? >= 3,
                "database schema is older than v3; run `memoryd sync` to migrate it"
            );
            self.store = Some(store);
            self.stamp = Some(stamp);
        }
        Ok(self.store.as_ref().expect("just opened"))
    }
}

fn handle(line: &str, live: &mut Live<'_>, epoch: &str) -> Option<Value> {
    let request: Value = match serde_json::from_str(line) {
        Ok(request) => request,
        Err(_) => return Some(error(None, -32700, "parse error")),
    };
    let id = request.get("id").cloned();
    let method = request.get("method").and_then(Value::as_str).unwrap_or("");
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    match method {
        "initialize" => Some(result(id, initialize(&params))),
        "ping" => Some(result(id, json!({}))),
        "tools/list" => Some(result(id, json!({ "tools": tools() }))),
        "tools/call" => Some(call(id, &params, live, epoch)),
        // Notifications need no reply.
        _ if id.is_none() => None,
        _ => Some(error(id, -32601, "method not found")),
    }
}

fn initialize(params: &Value) -> Value {
    let version = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .filter(|version| SUPPORTED.contains(version))
        .unwrap_or(LATEST);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": "memoryd", "version": env!("CARGO_PKG_VERSION") },
        "instructions": "Read-only memory of past coding sessions. Withheld \
            sessions (damaged or policy-mismatched sources) never appear in \
            results; every result lists them under \"withheld\" with the reason."
    })
}

fn tools() -> Value {
    json!([
        {
            "name": "search",
            "description": "Find stored messages by words or parts of \
                identifiers. Every word must match; exact body matches \
                rank above identifier-parts matches.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Words to find, e.g. `replace rows`." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "default": 20 }
                },
                "required": ["query"],
                "additionalProperties": false
            }
        },
        {
            "name": "recent",
            "description": "Most recent visible sessions, newest first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "default": 20 }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "read",
            "description": "Read one session's messages in order. `session` \
                is `tool:id`, as shown by search and recent. A withheld \
                session returns no messages and is listed under `withheld`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "<tool>:<id>, e.g. claude-code:abc123" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 1000, "default": 200 }
                },
                "required": ["session"],
                "additionalProperties": false
            }
        }
    ])
}

fn call(id: Option<Value>, params: &Value, live: &mut Live<'_>, epoch: &str) -> Value {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params.get("arguments").cloned().unwrap_or(Value::Null);
    let outcome = match name {
        "search" => tool_search(&args, live, epoch),
        "recent" => tool_recent(&args, live, epoch),
        "read" => tool_read(&args, live, epoch),
        _ => return error(id, -32602, "unknown tool"),
    };
    match outcome {
        Ok(payload) => result(id, tool_ok(payload)),
        Err(error) => result(id, tool_err(&format!("{error:#}"))),
    }
}

fn tool_search(args: &Value, live: &mut Live<'_>, epoch: &str) -> Result<Value> {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .context("search needs a `query` string")?;
    ensure!(!query.trim().is_empty(), "search needs a `query` string");
    let limit = limit_arg(args, DEFAULT_LIMIT, 100);
    let store = live.store()?;
    let hits = store.search(epoch, query, limit)?;
    let withheld = withheld_json(&store.withheld(epoch)?);
    Ok(json!({
        "results": hits
            .iter()
            .map(|hit| json!({
                "session": format!("{}:{}", hit.tool, hit.external_id),
                "seq": hit.seq,
                "role": hit.role,
                "kind": hit.kind,
                "created_at": hit.created_at,
                "text": hit.excerpt,
            }))
            .collect::<Vec<_>>(),
        "withheld": withheld,
    }))
}

fn tool_recent(args: &Value, live: &mut Live<'_>, epoch: &str) -> Result<Value> {
    let limit = limit_arg(args, DEFAULT_LIMIT, 100);
    let store = live.store()?;
    let sessions = store.recent(epoch, limit)?;
    let withheld = withheld_json(&store.withheld(epoch)?);
    Ok(json!({
        "sessions": sessions
            .iter()
            .map(|session| json!({
                "session": format!("{}:{}", session.tool, session.external_id),
                "title": session.title,
                "cwd": session.cwd,
                "project": session.project,
                "parent": session.parent_external_id,
                "started_at": session.started_at,
                "messages": session.messages,
            }))
            .collect::<Vec<_>>(),
        "withheld": withheld,
    }))
}

fn tool_read(args: &Value, live: &mut Live<'_>, epoch: &str) -> Result<Value> {
    let session = args
        .get("session")
        .and_then(Value::as_str)
        .context("read needs a `session` string like tool:id")?;
    let (tool, external_id) = session
        .split_once(':')
        .with_context(|| format!("session must look like tool:id, not {session:?}"))?;
    let limit = limit_arg(args, 200, 1000);
    let store = live.store()?;
    let withheld = store.withheld(epoch)?;
    let messages = store.session_messages(epoch, tool, external_id, limit)?;
    let payload = match messages {
        Some(rows) => json!({
            "session": session,
            "messages": rows
                .iter()
                .map(|row| json!({
                    "seq": row.seq,
                    "role": row.role,
                    "kind": row.kind,
                    "tool_name": row.tool_name,
                    "created_at": row.created_at,
                    "source_line": row.source_line,
                    "source_block": row.source_block,
                    "content": row.content,
                }))
                .collect::<Vec<_>>(),
        }),
        None if withheld
            .iter()
            .any(|w| w.tool == tool && w.external_id == external_id) =>
        {
            json!({ "session": session, "messages": [] })
        }
        None => bail!("no such session: {session}"),
    };
    let mut payload = payload;
    payload["withheld"] = withheld_json(&withheld);
    Ok(payload)
}

/// Withheld sessions as tools report them: identity, category, reason (C17).
fn withheld_json(withheld: &[WithheldSession]) -> Value {
    json!(
        withheld
            .iter()
            .map(|session| json!({
                "session": format!("{}:{}", session.tool, session.external_id),
                "category": session.category,
                "reason": session.reason,
                "locator": session.locator,
                "since": session.since,
            }))
            .collect::<Vec<_>>()
    )
}

fn limit_arg(args: &Value, default: usize, max: usize) -> usize {
    args.get("limit")
        .and_then(Value::as_u64)
        .map_or(default, |n| (n as usize).clamp(1, max))
}

fn tool_ok(payload: Value) -> Value {
    json!({
        "content": [{ "type": "text", "text": payload.to_string() }],
        "structuredContent": payload,
        "isError": false,
    })
}

fn tool_err(message: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": message }],
        "isError": true,
    })
}

fn result(id: Option<Value>, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error(id: Option<Value>, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
}
