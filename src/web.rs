//! Local HTTP JSON API server (`memoryd web`).
//!
//! Binds strictly to `127.0.0.1`, authenticates `/api/*` requests with a
//! per-launch random session token (`X-Memoryd-Token`), reads through
//! `Store::open_readonly` under a shared lock, and passes every assembled
//! JSON string through the [`Redactor`] final scan.

pub mod intelligence;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::db::{SearchOptions, Store};
use crate::lock;
use crate::redact::Redactor;
use crate::registry::Registry;

const MAX_REQUEST_LINE: usize = 8192;
const MAX_HEADERS: usize = 64;

/// Shared server configuration for each request handler.
pub struct WebContext {
    pub approvals: intelligence::Approvals,
    pub database: PathBuf,
    pub epoch: String,
    pub store_tool_output: bool,
    pub redactor: Mutex<Redactor>,
    pub registry: Registry,
    pub token: String,
    pub bind_addr: String,
}

/// An HTTP response ready to write to a socket or inspect in tests.
pub struct HttpResponse {
    pub status: u16,
    pub status_text: &'static str,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

impl HttpResponse {
    fn text(
        status: u16,
        status_text: &'static str,
        content_type: &'static str,
        body: String,
    ) -> Self {
        Self {
            status,
            status_text,
            content_type,
            body: body.into_bytes(),
        }
    }

    fn json(
        status: u16,
        status_text: &'static str,
        value: Value,
        redactor: &Mutex<Redactor>,
    ) -> Self {
        let guard = redactor.lock().unwrap_or_else(|e| e.into_inner());
        let redacted = redact_json(value, &guard);
        Self::text(
            status,
            status_text,
            "application/json; charset=utf-8",
            redacted.to_string(),
        )
    }

    fn ok_json(value: Value, redactor: &Mutex<Redactor>) -> Self {
        Self::json(200, "OK", value, redactor)
    }

    fn error_json(
        status: u16,
        status_text: &'static str,
        message: &str,
        redactor: &Mutex<Redactor>,
    ) -> Self {
        Self::json(status, status_text, json!({ "error": message }), redactor)
    }
}

/// Generates a 32-byte random hex token for per-launch API authentication.
pub fn generate_token() -> Result<String> {
    let mut buf = [0u8; 32];
    File::open("/dev/urandom")?.read_exact(&mut buf)?;
    Ok(hex_encode(&buf))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Starts the local HTTP JSON API server on `127.0.0.1:<port>` and blocks until exit.
pub fn serve(
    database: &Path,
    epoch: &str,
    store_tool_output: bool,
    redactor: Redactor,
    registry: Registry,
    port: u16,
) -> Result<()> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener =
        TcpListener::bind(addr).with_context(|| format!("binding API server on {addr}"))?;
    let local_addr = listener.local_addr()?;
    let token = generate_token()?;
    let ctx = Arc::new(WebContext {
        approvals: Default::default(),
        database: database.to_path_buf(),
        epoch: epoch.to_string(),
        store_tool_output,
        redactor: Mutex::new(redactor),
        registry,
        token: token.clone(),
        bind_addr: local_addr.to_string(),
    });

    println!("Open One Memory: http://{local_addr}/#token={token}");
    println!("Keep this link private. It grants access until the server stops.");
    println!("Press Ctrl+C to stop.");

    for stream in listener.incoming() {
        match stream {
            Ok(mut stream) => {
                if Arc::strong_count(&ctx) > 32 {
                    let _ = write_response(
                        &mut stream,
                        HttpResponse::text(
                            503,
                            "Busy",
                            "application/json",
                            r#"{"error":"Too many connections"}"#.into(),
                        ),
                    );
                    continue;
                }
                let ctx = Arc::clone(&ctx);
                thread::spawn(move || {
                    let _ = handle_connection(stream, &ctx);
                });
            }
            Err(e) => {
                eprintln!("memoryd web: accept error: {e}");
            }
        }
    }
    Ok(())
}

fn handle_connection(mut stream: TcpStream, ctx: &WebContext) -> Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let mut reader = BufReader::new(stream.try_clone()?);

    let mut request_line = String::new();
    let read = reader
        .by_ref()
        .take(MAX_REQUEST_LINE as u64)
        .read_line(&mut request_line)?;
    if read == 0 {
        return Ok(());
    }
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return write_response(
            &mut stream,
            HttpResponse::error_json(400, "Bad Request", "malformed request", &ctx.redactor),
        );
    }
    let method = parts[0];
    let target = parts[1];

    let mut token_header: Option<String> = None;
    let mut host = None;
    let mut complete = false;
    let mut valid_origin = true;
    for _ in 0..MAX_HEADERS {
        let mut line = String::new();
        let n = reader
            .by_ref()
            .take(MAX_REQUEST_LINE as u64)
            .read_line(&mut line)?;
        if line == "\r\n" || line == "\n" {
            complete = true;
            break;
        }
        if n == 0 || !line.ends_with('\n') {
            break;
        }
        if let Some((name, val)) = line.split_once(':') {
            let value = val.trim();
            match name.trim().to_ascii_lowercase().as_str() {
                "host" if host.is_none() => host = Some(value.to_string()),
                "host" => break,
                "origin" => valid_origin &= value == format!("http://{}", ctx.bind_addr),
                "x-memoryd-token" => token_header = Some(value.to_owned()),
                _ => {}
            }
        }
    }

    if !complete || host.as_deref() != Some(ctx.bind_addr.as_str()) || !valid_origin {
        return write_response(
            &mut stream,
            HttpResponse::error_json(403, "Forbidden", "Use the local launch URL", &ctx.redactor),
        );
    }
    let response = handle_request(ctx, method, target, token_header.as_deref());
    write_response(&mut stream, response)
}

fn write_response(stream: &mut TcpStream, resp: HttpResponse) -> Result<()> {
    write!(
        stream,
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'self'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
        resp.status,
        resp.status_text,
        resp.content_type,
        resp.body.len()
    )?;
    stream.write_all(&resp.body)?;
    stream.flush()?;
    Ok(())
}

/// Routes one HTTP request. Exposed publicly for integration tests.
pub fn handle_request(
    ctx: &WebContext,
    method: &str,
    target: &str,
    token_header: Option<&str>,
) -> HttpResponse {
    let (path, query_str) = target.split_once('?').unwrap_or((target, ""));
    let requires_post = path == "/api/reveal"
        || matches!(
            path,
            "/api/intelligence/settings" | "/api/intelligence/preview" | "/api/intelligence/send"
        );
    if (requires_post && method != "POST") || (!requires_post && method != "GET") {
        return HttpResponse::error_json(
            405,
            "Method Not Allowed",
            "Method not allowed for this endpoint",
            &ctx.redactor,
        );
    }

    {
        let asset = match path {
            "/" | "/index.html" => Some(("text/html", include_str!("web/ui/index.html"))),
            "/style.css" => Some(("text/css", include_str!("web/ui/style.css"))),
            "/purify.js" => Some(("text/javascript", include_str!("web/ui/purify.js"))),
            "/LICENSE-DOMPurify" => Some(("text/plain", include_str!("web/ui/LICENSE-DOMPurify"))),
            "/app.js" => Some(("text/javascript", include_str!("web/ui/app.js"))),
            "/favicon.svg" => Some(("image/svg+xml", include_str!("web/ui/favicon.svg"))),
            "/project.js" => Some(("text/javascript", include_str!("web/ui/project.js"))),
            "/batch.js" => Some(("text/javascript", include_str!("web/ui/batch.js"))),
            "/LICENSE-lucide" => Some(("text/plain", include_str!("web/ui/LICENSE-lucide"))),
            "/icons.js" => Some(("text/javascript", include_str!("web/ui/icons.js"))),
            _ => None,
        };
        if let Some((mime, content)) = asset {
            return HttpResponse::text(200, "OK", mime, content.to_owned());
        }
    }
    if path == "/health" {
        return HttpResponse::ok_json(
            json!({
                "service": "memoryd",
                "mode": "web",
                "bind": ctx.bind_addr,
            }),
            &ctx.redactor,
        );
    }

    if !path.starts_with("/api/") {
        return HttpResponse::error_json(404, "Not Found", "not found", &ctx.redactor);
    }

    if token_header != Some(ctx.token.as_str()) {
        return HttpResponse::error_json(
            401,
            "Unauthorized",
            "invalid or missing session token",
            &ctx.redactor,
        );
    }

    let params = parse_query(query_str);
    match dispatch_api(ctx, path, &params) {
        Ok(resp) => resp,
        Err(e) => {
            let msg = format!("{e:#}");
            HttpResponse::error_json(500, "Internal Server Error", &msg, &ctx.redactor)
        }
    }
}

fn dispatch_api(
    ctx: &WebContext,
    path: &str,
    params: &HashMap<String, String>,
) -> Result<HttpResponse> {
    if path == "/api/reveal" {
        return reveal_folder(ctx, params);
    }
    if path.starts_with("/api/intelligence/") {
        return Ok(match intelligence::handle(ctx, path, params) {
            Ok(data) => HttpResponse::ok_json(data, &ctx.redactor),
            Err(e) => HttpResponse::error_json(400, "Bad Request", &e.to_string(), &ctx.redactor),
        });
    }
    if path == "/api/inventory" {
        let mut data = crate::inventory::discover(&ctx.registry, &crate::paths::process_env);
        data["memoryd_tools"] = crate::mcp::tools();
        data["executable"] = json!(std::env::current_exe().ok());
        return Ok(HttpResponse::ok_json(data, &ctx.redactor));
    }
    if !ctx.database.exists() {
        return Ok(uninitialized_response(ctx, path));
    }

    let _lock = match ctx.database.parent() {
        Some(dir) => lock::acquire_shared_if_present(dir, Duration::from_secs(5))?,
        None => None,
    };
    let mut store = Store::open_readonly(&ctx.database)?;
    let epoch = &ctx.epoch;

    match path {
        "/api/batch" => {
            let key = params.get("project").map(String::as_str).unwrap_or("");
            Ok(HttpResponse::ok_json(
                store.batch_candidates(epoch, key, offset_param(params))?,
                &ctx.redactor,
            ))
        }
        "/api/overview" => {
            let counts = store.counts()?;
            let withheld = store.withheld(epoch)?;
            let projects = store.projects(epoch)?;
            let (latest_sessions, _) = store.sessions_filtered(epoch, None, None, None, 5, 0)?;
            let last_sync_at = store
                .state("last_sync_at")?
                .and_then(|s| s.parse::<i64>().ok());
            let db_size = fs::metadata(&ctx.database).map(|m| m.len()).ok();
            let schema_version = store.schema_version()?;
            let enabled_tools: Vec<&str> = ctx
                .registry
                .tools
                .iter()
                .filter(|t| t.enabled)
                .map(|t| t.name.as_str())
                .collect();

            Ok(HttpResponse::ok_json(
                json!({
                    "initialized": true,
                    "counts": {
                        "sources": counts.sources,
                        "sessions": counts.sessions,
                        "subagents": counts.subagents,
                        "projects": counts.projects,
                        "messages": counts.messages,
                    },
                    "withheld": withheld.iter().map(withheld_json).collect::<Vec<_>>(),
                    "recent_projects": projects.iter().take(5).map(project_json).collect::<Vec<_>>(),
                    "latest_sessions": latest_sessions.iter().map(session_json).collect::<Vec<_>>(),
                    "last_sync_at": last_sync_at,
                    "database_size": db_size,
                    "schema_version": schema_version,
                    "enabled_tools": enabled_tools,
                }),
                &ctx.redactor,
            ))
        }
        "/api/projects" => {
            let projects = store.projects(epoch)?;
            let withheld = store.withheld(epoch)?;
            Ok(HttpResponse::ok_json(
                json!({
                    "modes":store.project_modes()?,
                    "projects": projects.iter().map(project_json).collect::<Vec<_>>(),
                    "withheld": withheld.iter().map(withheld_json).collect::<Vec<_>>(),
                }),
                &ctx.redactor,
            ))
        }
        "/api/project" => {
            let Some(key) = params
                .get("key")
                .map(String::as_str)
                .filter(|s| !s.is_empty())
            else {
                return Ok(HttpResponse::error_json(
                    400,
                    "Bad Request",
                    "missing key parameter",
                    &ctx.redactor,
                ));
            };
            let Some(detail) = store.project_detail(epoch, key)? else {
                return Ok(HttpResponse::error_json(
                    404,
                    "Not Found",
                    "project not found",
                    &ctx.redactor,
                ));
            };
            Ok(HttpResponse::ok_json(
                json!({
                    "project": project_json(&detail.project),
                    "evidence": store.project_evidence(epoch, &detail.sessions)?,
                    "sessions": detail.sessions.iter().map(session_json).collect::<Vec<_>>(),
                    "files": detail.files.iter().map(file_summary_json).collect::<Vec<_>>(),
                }),
                &ctx.redactor,
            ))
        }
        "/api/sessions" => {
            let project = params
                .get("project")
                .map(String::as_str)
                .filter(|s| !s.is_empty());
            let tool = params
                .get("tool")
                .map(String::as_str)
                .filter(|s| !s.is_empty());
            let q = params
                .get("q")
                .map(String::as_str)
                .filter(|s| !s.is_empty());
            let limit = parse_usize(params.get("limit"), 50, 200);
            let offset = offset_param(params);
            let (sessions, total) =
                store.sessions_filtered(epoch, project, tool, q, limit, offset)?;
            let withheld = store.withheld(epoch)?;
            let mut listed = Vec::new();
            for session in &sessions {
                let mut item = session_json(session);
                if params.get("briefs").is_some_and(|v| v == "true") {
                    item["brief"] =
                        json!(store.session_brief(epoch, &session.tool, &session.external_id)?);
                }
                listed.push(item);
            }
            Ok(HttpResponse::ok_json(
                json!({
                    "sessions": listed,
                    "total": total,
                    "withheld": withheld.iter().map(withheld_json).collect::<Vec<_>>(),
                }),
                &ctx.redactor,
            ))
        }
        "/api/session" => {
            let Some(tool) = params
                .get("tool")
                .map(String::as_str)
                .filter(|s| !s.is_empty())
            else {
                return Ok(HttpResponse::error_json(
                    400,
                    "Bad Request",
                    "missing tool parameter",
                    &ctx.redactor,
                ));
            };
            let Some(id) = params
                .get("id")
                .map(String::as_str)
                .filter(|s| !s.is_empty())
            else {
                return Ok(HttpResponse::error_json(
                    400,
                    "Bad Request",
                    "missing id parameter",
                    &ctx.redactor,
                ));
            };
            let offset = params
                .get("offset")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let limit = parse_usize(params.get("limit"), 50, 200);
            let Some(detail) = store.session_detail(epoch, tool, id)? else {
                return Ok(HttpResponse::error_json(
                    404,
                    "Not Found",
                    "session not found or withheld",
                    &ctx.redactor,
                ));
            };
            let (messages, total_messages) = store
                .session_messages(epoch, tool, id, offset, limit)?
                .unwrap_or_default();
            Ok(HttpResponse::ok_json(
                json!({
                    "brief":store.session_brief(epoch,tool,id)?,
                    "detail": {
                        "session": session_json(&detail.session),
                        "locator": detail.locator,
                        "quality": detail.quality,
                        "undone_count": detail.undone_count,
                        "files": detail.files.iter().map(|f| json!({
                            "path": f.path,
                            "action": f.action,
                        })).collect::<Vec<_>>(),
                        "subagents": detail.subagents.iter().map(session_json).collect::<Vec<_>>(),
                    },
                    "messages": messages.iter().map(|m| json!({
                        "seq": m.seq,
                        "role": m.role,
                        "kind": m.kind,
                        "tool_name": m.tool_name,
                        "content": m.content,
                        "created_at": m.created_at,
                    })).collect::<Vec<_>>(),
                    "total_messages": total_messages,
                }),
                &ctx.redactor,
            ))
        }
        "/api/activity" => {
            let days = store.activity(epoch)?.into_iter().map(|(day, sessions, messages)| {
                json!({"day": day * 86_400_000, "sessions": sessions, "messages": messages})
            }).collect::<Vec<_>>();
            Ok(HttpResponse::ok_json(json!({"days": days}), &ctx.redactor))
        }
        "/api/files" => {
            let project = params
                .get("project")
                .map(String::as_str)
                .filter(|s| !s.is_empty());
            let q = params
                .get("q")
                .map(String::as_str)
                .filter(|s| !s.is_empty());
            let limit = parse_usize(params.get("limit"), 150, 500);
            let offset = offset_param(params);
            let files = store.files(epoch, project, q, usize::MAX)?;
            let total = files.len();
            Ok(HttpResponse::ok_json(
                json!({
                    "total": total,
                    "files": files.iter().skip(offset).take(limit).map(file_summary_json).collect::<Vec<_>>(),
                }),
                &ctx.redactor,
            ))
        }
        "/api/file" => {
            let Some(file_path) = params
                .get("path")
                .map(String::as_str)
                .filter(|s| !s.is_empty())
            else {
                return Ok(HttpResponse::error_json(
                    400,
                    "Bad Request",
                    "missing path parameter",
                    &ctx.redactor,
                ));
            };
            let project = params
                .get("project")
                .map(String::as_str)
                .filter(|s| !s.is_empty());
            let timeline = store.project_file_timeline(epoch, file_path, project)?;
            Ok(HttpResponse::ok_json(
                json!({
                    "path": file_path,
                    "timeline": timeline.iter().map(|e| json!({
                        "tool": e.tool,
                        "external_id": e.external_id,
                        "title": e.title,
                        "project_name": e.project_name,
                        "action": e.action,
                        "timestamp": e.timestamp,
                    })).collect::<Vec<_>>(),
                }),
                &ctx.redactor,
            ))
        }
        "/api/context" => {
            let Some(project) = params
                .get("project")
                .map(String::as_str)
                .filter(|s| !s.is_empty())
            else {
                return Ok(HttpResponse::error_json(
                    400,
                    "Bad Request",
                    "missing project parameter",
                    &ctx.redactor,
                ));
            };
            let Some(packet) = store.context_packet(epoch, project, ctx.store_tool_output)? else {
                return Ok(HttpResponse::error_json(
                    404,
                    "Not Found",
                    "project not found",
                    &ctx.redactor,
                ));
            };
            Ok(HttpResponse::ok_json(
                json!({
                    "packet": {
                        "project_key": packet.project_key,
                        "project_name": packet.project_name,
                        "items": packet.items.iter().map(|i| json!({
                            "label": i.label,
                            "tool": i.tool,
                            "session_id": i.session_id,
                            "seq": i.seq,
                            "text": i.text,
                        })).collect::<Vec<_>>(),
                        "files": packet.files,
                        "withheld_count": packet.withheld_count,
                        "omissions": packet.omissions,
                        "packet_text": packet.packet_text,
                    }
                }),
                &ctx.redactor,
            ))
        }
        "/api/handoff" => {
            let Some(tool) = params
                .get("tool")
                .map(String::as_str)
                .filter(|s| !s.is_empty())
            else {
                return Ok(HttpResponse::error_json(
                    400,
                    "Bad Request",
                    "missing tool parameter",
                    &ctx.redactor,
                ));
            };
            let Some(id) = params
                .get("id")
                .map(String::as_str)
                .filter(|s| !s.is_empty())
            else {
                return Ok(HttpResponse::error_json(
                    400,
                    "Bad Request",
                    "missing id parameter",
                    &ctx.redactor,
                ));
            };
            let Some(handoff) = store.handoff_preview(epoch, tool, id)? else {
                return Ok(HttpResponse::error_json(
                    404,
                    "Not Found",
                    "session not found or withheld",
                    &ctx.redactor,
                ));
            };
            Ok(HttpResponse::ok_json(
                json!({
                    "handoff": {
                        "project_name": handoff.project_name,
                        "tool": handoff.tool,
                        "session_id": handoff.session_id,
                        "title": handoff.title,
                        "objective": handoff.objective,
                        "last_progress": handoff.last_progress,
                        "has_final_response": handoff.has_final_response,
                        "files": handoff.files.iter().map(|f| json!({
                            "path": f.path,
                            "action": f.action,
                        })).collect::<Vec<_>>(),
                        "withheld_count": handoff.withheld_count,
                        "handoff_text": handoff.handoff_text,
                    }
                }),
                &ctx.redactor,
            ))
        }
        "/api/search" => {
            let query = params.get("q").map(String::as_str).unwrap_or("");
            let limit = parse_usize(params.get("limit"), 30, 100);
            let options = SearchOptions {
                include_system: params.get("include_system").is_some_and(|v| v == "true"),
                include_undone: params.get("include_undone").is_some_and(|v| v == "true"),
                include_tools: params.get("include_tools").is_some_and(|v| v == "true"),
            };
            let (hits, total) = store.search(epoch, query, limit, options)?;
            let withheld = store.withheld(epoch)?;
            Ok(HttpResponse::ok_json(
                json!({
                    "query": query,
                    "total": total,
                    "hits": hits.iter().map(|h| json!({
                        "tool": h.tool,
                        "external_id": h.external_id,
                        "project": h.project,
                        "seq": h.seq,
                        "role": h.role,
                        "kind": h.kind,
                        "created_at": h.created_at,
                        "excerpt": h.excerpt,
                    })).collect::<Vec<_>>(),
                    "withheld": withheld.iter().map(withheld_json).collect::<Vec<_>>(),
                }),
                &ctx.redactor,
            ))
        }
        "/api/system" => {
            let counts = store.counts()?;
            let withheld = store.withheld(epoch)?;
            let sources = store.source_summary()?;
            let redactions = store.redaction_totals()?;
            let last_sync_at = store
                .state("last_sync_at")?
                .and_then(|s| s.parse::<i64>().ok());
            let db_size = fs::metadata(&ctx.database).map(|m| m.len()).ok();
            let schema_version = store.schema_version()?;
            let generation = store.generation()?;
            Ok(HttpResponse::ok_json(
                json!({
                    "initialized": true,
                    "database": ctx.database.display().to_string(),
                    "database_size": db_size,
                    "schema_version": schema_version,
                    "generation": generation,
                    "counts": {
                        "sources": counts.sources,
                        "sessions": counts.sessions,
                        "subagents": counts.subagents,
                        "projects": counts.projects,
                        "messages": counts.messages,
                    },
                    "last_sync_at": last_sync_at,
                    "redaction_totals": redactions.iter().map(|(c, h)| json!({
                        "category": c,
                        "hits": h,
                    })).collect::<Vec<_>>(),
                    "withheld": withheld.iter().map(withheld_json).collect::<Vec<_>>(),
                    "sources": {
                        "total": sources.total,
                        "ok": sources.ok,
                        "error": sources.error,
                        "missing": sources.missing,
                    },
                    "tools": ctx.registry.tools.iter().map(|t| json!({
                        "id": t.id,
                        "name": t.name,
                        "format": t.format,
                        "enabled": t.enabled,
                    })).collect::<Vec<_>>(),
                    "bind": ctx.bind_addr,
                    "store_tool_output": ctx.store_tool_output,
                }),
                &ctx.redactor,
            ))
        }
        _ => Ok(HttpResponse::error_json(
            404,
            "Not Found",
            "unknown endpoint",
            &ctx.redactor,
        )),
    }
}

fn uninitialized_response(ctx: &WebContext, path: &str) -> HttpResponse {
    match path {
        "/api/overview" => HttpResponse::ok_json(
            json!({
                "initialized": false,
                "counts": { "sources": 0, "sessions": 0, "subagents": 0, "projects": 0, "messages": 0 },
                "withheld": [],
                "recent_projects": [],
                "latest_sessions": [],
                "last_sync_at": null,
                "database_size": null,
                "schema_version": null,
                "enabled_tools": ctx.registry.tools.iter().filter(|t| t.enabled).map(|t| t.name.as_str()).collect::<Vec<_>>(),
            }),
            &ctx.redactor,
        ),
        "/api/system" => HttpResponse::ok_json(
            json!({
                "initialized": false,
                "database": ctx.database.display().to_string(),
                "database_size": null,
                "schema_version": null,
                "generation": null,
                "counts": { "sources": 0, "sessions": 0, "subagents": 0, "projects": 0, "messages": 0 },
                "last_sync_at": null,
                "redaction_totals": [],
                "withheld": [],
                "sources": { "total": 0, "ok": 0, "error": 0, "missing": 0 },
                "tools": ctx.registry.tools.iter().map(|t| json!({
                    "id": t.id,
                    "name": t.name,
                    "format": t.format,
                    "enabled": t.enabled,
                })).collect::<Vec<_>>(),
                "bind": ctx.bind_addr,
                "store_tool_output": ctx.store_tool_output,
            }),
            &ctx.redactor,
        ),
        _ => HttpResponse::ok_json(
            json!({
                "initialized": false,
                "projects": [],
                "sessions": [],
                "files": [],
                "hits": [],
                "days": [],
                "total": 0,
                "withheld": [],
            }),
            &ctx.redactor,
        ),
    }
}

fn project_json(p: &crate::db::ProjectSummary) -> Value {
    json!({
        "identity_key": p.identity_key,
        "name": p.name,
        "git_remote": p.git_remote,
        "paths": p.paths,
        "session_count": p.session_count,
        "withheld_count": p.withheld_count,
        "tools": p.tools,
        "latest_activity": p.latest_activity,
        "latest_session": p.latest_session.as_ref().map(|s| json!({"tool":s.tool,"external_id":s.external_id,"title":s.title})),
    })
}

fn session_json(s: &crate::db::VisibleSession) -> Value {
    json!({
        "tool": s.tool,
        "external_id": s.external_id,
        "parent_external_id": s.parent_external_id,
        "project_key": s.project_key,
        "project_name": s.project_name,
        "cwd": s.cwd,
        "title": s.title,
        "started_at": s.started_at,
        "ended_at": s.ended_at,
        "ingested_at": s.ingested_at,
        "message_count": s.message_count,
        "file_count": s.file_count,
    })
}

fn file_summary_json(f: &crate::db::FileSummary) -> Value {
    json!({
        "path": f.path,
        "session_count": f.session_count,
        "actions": f.actions,
        "latest_at": f.latest_at,
        "latest_session": f.latest_session.as_ref().map(|s| json!({"tool":s.tool,"external_id":s.external_id,"title":s.title})),
        "project_name": f.project_name,
    })
}

fn withheld_json(w: &crate::db::WithheldSession) -> Value {
    json!({
        "tool": w.tool,
        "external_id": w.external_id,
        "category": w.category,
        "reason": w.reason,
        "locator": w.locator,
        "since": w.since,
    })
}

/// Final L3 redaction pass over every string in the outgoing JSON payload.
fn redact_json(value: Value, redactor: &Redactor) -> Value {
    match value {
        Value::String(s) => Value::String(redactor.final_scan(&s).as_str().to_string()),
        Value::Array(arr) => {
            Value::Array(arr.into_iter().map(|v| redact_json(v, redactor)).collect())
        }
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| (k, redact_json(v, redactor)))
                .collect(),
        ),
        other => other,
    }
}

fn offset_param(params: &HashMap<String, String>) -> usize {
    params
        .get("offset")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

fn parse_usize(val: Option<&String>, default: usize, max: usize) -> usize {
    val.and_then(|s| s.parse::<usize>().ok())
        .map(|n| n.clamp(1, max))
        .unwrap_or(default)
}

fn parse_query(query: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
}

fn percent_decode(input: &str) -> String {
    let mut bytes = Vec::with_capacity(input.len());
    let raw = input.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%'
            && i + 2 < raw.len()
            && let Ok(hex) = std::str::from_utf8(&raw[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            bytes.push(val);
            i += 3;
            continue;
        }
        if raw[i] == b'+' {
            bytes.push(b' ');
        } else {
            bytes.push(raw[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn recorded_folder(roots: &[String], path: &Path) -> Option<PathBuf> {
    if path
        .components()
        .any(|c| c == std::path::Component::ParentDir)
    {
        return None;
    }
    let mut matches = roots.iter().filter_map(|root| {
        let root = Path::new(root);
        if !root.is_absolute() || root.parent().is_none() {
            return None;
        }
        let file = root.join(path);
        let dir = file.parent()?.canonicalize().ok()?;
        let root = root.canonicalize().ok()?;
        (root.parent().is_some() && dir.starts_with(root) && file.is_file()).then_some(dir)
    });
    let dir = matches.next()?;
    matches.all(|other| other == dir).then_some(dir)
}

fn reveal_folder(ctx: &WebContext, params: &HashMap<String, String>) -> Result<HttpResponse> {
    let missing = || {
        HttpResponse::error_json(
            404,
            "Not Found",
            "Cannot locate a unique local file in this project.",
            &ctx.redactor,
        )
    };
    let (Some(key), Some(path)) = (params.get("project"), params.get("path")) else {
        return Ok(missing());
    };
    let dir = {
        let _lock = lock::acquire_shared_if_present(
            ctx.database.parent().unwrap_or(Path::new(".")),
            Duration::from_secs(5),
        )?;
        let mut store = Store::open_readonly(&ctx.database)?;
        if store
            .project_file_timeline(&ctx.epoch, path, Some(key))?
            .is_empty()
        {
            return Ok(missing());
        }
        let Some(p) = store
            .projects(&ctx.epoch)?
            .into_iter()
            .find(|p| p.identity_key == *key)
        else {
            return Ok(missing());
        };
        let Some(dir) = recorded_folder(&p.paths, Path::new(path)) else {
            return Ok(missing());
        };
        dir
    };
    // Encode path bytes before embedding the URI in a GVariant string array.
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for &byte in dir.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    let status = std::process::Command::new("gdbus")
        .args([
            "call",
            "--session",
            "--timeout",
            "8",
            "--dest",
            "org.freedesktop.FileManager1",
            "--object-path",
            "/org/freedesktop/FileManager1",
            "--method",
            "org.freedesktop.FileManager1.ShowFolders",
        ])
        .arg(format!("['{uri}']"))
        .arg("''")
        .stdout(std::process::Stdio::null())
        .status()?;
    anyhow::ensure!(
        status.success(),
        "Desktop file manager unavailable. Check your desktop session."
    );
    Ok(HttpResponse::ok_json(json!({"opened":true}), &ctx.redactor))
}

#[cfg(test)]
#[test]
fn desktop_folder_requires_a_unique_local_file() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    fs::create_dir(path.join("src")).unwrap();
    fs::write(path.join("src/lib.rs"), "").unwrap();
    let roots = vec![path.display().to_string()];
    assert_eq!(
        recorded_folder(&roots, Path::new("src/lib.rs")),
        Some(path.join("src"))
    );
    assert_eq!(
        recorded_folder(&roots, &path.join("src/lib.rs")),
        Some(path.join("src"))
    );
    assert!(recorded_folder(&roots, Path::new("missing")).is_none());
    assert!(recorded_folder(&roots, Path::new("src/../src/lib.rs")).is_none());
    let other = tempfile::tempdir().unwrap();
    fs::write(other.path().join("lib.rs"), "").unwrap();
    std::os::unix::fs::symlink(other.path(), path.join("escape")).unwrap();
    assert!(recorded_folder(&roots, Path::new("escape/lib.rs")).is_none());
    assert!(recorded_folder(&roots, &other.path().join("lib.rs")).is_none());
}
