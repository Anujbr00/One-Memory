use std::sync::Mutex;

use memoryd::adapters::{Action, Kind, Role};
use memoryd::db::{NewMessage, SessionMeta, Store, policy_epoch};
use memoryd::redact::{Redactor, SafeId};
use memoryd::registry::Registry;
use memoryd::web::{WebContext, handle_request};
use serde_json::Value;

fn build_ctx(database: std::path::PathBuf, epoch: String) -> WebContext {
    let redactor = Redactor::new(&[]).unwrap();
    let registry = Registry::builtin().unwrap();
    WebContext {
        approvals: Default::default(),
        database,
        epoch,
        store_tool_output: false,
        redactor: Mutex::new(redactor),
        registry,
        token: "test-token-123".to_string(),
        bind_addr: "127.0.0.1:506".to_string(),
    }
}

fn json_body(resp: memoryd::web::HttpResponse) -> Value {
    serde_json::from_slice(&resp.body).expect("valid JSON response")
}

#[test]
fn uninitialized_and_auth_checks() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("missing.db");
    let redactor = Redactor::new(&[]).unwrap();
    let epoch = policy_epoch(redactor.version(), false);
    let ctx = build_ctx(db_path, epoch);

    for (path, mime) in [
        ("/", "text/html"),
        ("/purify.js", "text/javascript"),
        ("/app.js", "text/javascript"),
        ("/project.js", "text/javascript"),
        ("/batch.js", "text/javascript"),
        ("/icons.js", "text/javascript"),
        ("/style.css", "text/css"),
        ("/favicon.svg", "image/svg+xml"),
    ] {
        let asset = handle_request(&ctx, "GET", path, None);
        assert_eq!(asset.status, 200);
        assert_eq!(asset.content_type, mime);
        assert!(!asset.body.is_empty());
        assert!(!String::from_utf8(asset.body).unwrap().contains(&ctx.token));
    }
    let health = handle_request(&ctx, "GET", "/health", None);
    assert_eq!(health.status, 200);
    let health_json = json_body(health);
    assert_eq!(health_json["mode"], "web");

    // API rejects missing/wrong token and non-GET methods.
    assert_eq!(
        handle_request(&ctx, "GET", "/api/overview", None).status,
        401
    );
    assert_eq!(
        handle_request(&ctx, "GET", "/api/overview", Some("wrong")).status,
        401
    );
    assert_eq!(
        handle_request(&ctx, "POST", "/api/overview", Some("test-token-123")).status,
        405
    );

    assert_eq!(
        handle_request(&ctx, "GET", "/api/inventory", None).status,
        401
    );
    let inventory = json_body(handle_request(
        &ctx,
        "GET",
        "/api/inventory",
        Some("test-token-123"),
    ));
    assert_eq!(inventory["memoryd_tools"][3]["name"], "inventory");
    assert_eq!(
        inventory["tools"].as_array().unwrap().len(),
        ctx.registry.tools.len()
    );
    // Uninitialized DB returns initialized: false cleanly.
    let overview = handle_request(&ctx, "GET", "/api/overview", Some("test-token-123"));
    assert_eq!(overview.status, 200);
    let body = json_body(overview);
    assert_eq!(body["initialized"], false);
}

#[test]
fn web_api_serves_visible_data_and_hides_withheld() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("memory.db");
    let redactor = Redactor::new(&[]).unwrap();
    let epoch = policy_epoch(redactor.version(), false);

    let (sid_str, sid_bad_str) = {
        let mut store = Store::open(&db_path).unwrap();

        // Visible session
        let sid = SafeId::local((0, 1, 0));
        let sid_str = sid.as_str().to_string();
        let mut w = store.session_writer("claude-code", &sid).unwrap();
        w.message(NewMessage {
            external_id: SafeId::local((0, 1, 1)),
            role: Role::User,
            kind: Kind::Text,
            tool_name: None,
            content: redactor.final_scan("Implement search_index in src/db.rs"),
            created_at: Some(1_700_000_000_000),
            undone: false,
            source_line: Some(1),
            source_block: Some(0),
        })
        .unwrap();
        w.message(NewMessage {
            external_id: SafeId::local((0, 2, 1)),
            role: Role::Assistant,
            kind: Kind::Text,
            tool_name: None,
            content: redactor.final_scan("Added search_index and verified tests."),
            created_at: Some(1_700_000_010_000),
            undone: false,
            source_line: Some(2),
            source_block: Some(0),
        })
        .unwrap();
        w.file(&redactor.final_scan("src/db.rs"), Action::Edit)
            .unwrap();
        w.finish(&SessionMeta {
            parent: None,
            title: Some(redactor.final_scan("Build search_index")),
            cwd: Some(redactor.final_scan("/tmp/demo-repo")),
            project: Some(redactor.final_scan("/tmp/demo-repo")),
            fingerprint: "fp1".to_string(),
            redaction_version: redactor.version().to_string(),
            complete: true,
            locator: Some(redactor.final_scan("/tmp/sess-visible-1.jsonl")),
            policy_epoch: epoch.clone(),
        })
        .unwrap();

        // Withheld (incomplete) session
        let sid_bad = SafeId::local((1, 1, 0));
        let sid_bad_str = sid_bad.as_str().to_string();
        let mut w2 = store.session_writer("claude-code", &sid_bad).unwrap();
        w2.message(NewMessage {
            external_id: SafeId::local((1, 1, 1)),
            role: Role::User,
            kind: Kind::Text,
            tool_name: None,
            content: redactor.final_scan("Secret hidden_token_query"),
            created_at: Some(1_700_000_020_000),
            undone: false,
            source_line: Some(1),
            source_block: Some(0),
        })
        .unwrap();
        w2.finish(&SessionMeta {
            parent: None,
            title: Some(redactor.final_scan("Broken session")),
            cwd: Some(redactor.final_scan("/tmp/demo-repo")),
            project: Some(redactor.final_scan("/tmp/demo-repo")),
            fingerprint: "fp2".to_string(),
            redaction_version: redactor.version().to_string(),
            complete: false,
            locator: Some(redactor.final_scan("/tmp/sess-withheld-2.jsonl")),
            policy_epoch: epoch.clone(),
        })
        .unwrap();
        (sid_str, sid_bad_str)
    };

    let ctx = build_ctx(db_path, epoch);
    let tok = Some("test-token-123");

    // Overview
    let ov = json_body(handle_request(&ctx, "GET", "/api/overview", tok));
    assert_eq!(ov["initialized"], true);
    assert_eq!(ov["counts"]["sessions"], 2);
    assert_eq!(ov["withheld"].as_array().unwrap().len(), 1);
    assert_eq!(ov["latest_sessions"].as_array().unwrap().len(), 1);

    let activity = json_body(handle_request(&ctx, "GET", "/api/activity", tok));
    assert_eq!(activity["days"].as_array().unwrap().len(), 1);
    assert_eq!(activity["days"][0]["sessions"], 1);
    assert_eq!(activity["days"][0]["messages"], 2);
    let first = json_body(handle_request(&ctx, "GET", "/api/sessions?offset=0", tok));
    assert_eq!(first["sessions"][0]["external_id"], sid_str);

    // Projects & project detail
    let projs = json_body(handle_request(&ctx, "GET", "/api/projects", tok));
    let proj_arr = projs["projects"].as_array().unwrap();
    assert_eq!(proj_arr.len(), 1);
    assert_eq!(proj_arr[0]["session_count"], 1);
    assert_eq!(proj_arr[0]["latest_session"]["external_id"], sid_str);
    assert_eq!(proj_arr[0]["withheld_count"], 1);
    let key = proj_arr[0]["identity_key"].as_str().unwrap();

    let proj_det = json_body(handle_request(
        &ctx,
        "GET",
        &format!("/api/project?key={key}"),
        tok,
    ));
    assert_eq!(proj_det["evidence"].as_array().unwrap().len(), 1);
    assert_eq!(proj_det["evidence"][0]["external_id"], sid_str);
    assert_eq!(
        proj_det["evidence"][0]["reply"],
        "Added search_index and verified tests."
    );
    assert_eq!(proj_det["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(proj_det["files"].as_array().unwrap().len(), 1);

    // Session detail: visible works, withheld returns 404
    let sess_ok = handle_request(
        &ctx,
        "GET",
        &format!("/api/session?tool=claude-code&id={sid_str}"),
        tok,
    );
    assert_eq!(sess_ok.status, 200);
    let sess_ok_json = json_body(sess_ok);
    assert_eq!(sess_ok_json["messages"].as_array().unwrap().len(), 2);

    let sess_hidden = handle_request(
        &ctx,
        "GET",
        &format!("/api/session?tool=claude-code&id={sid_bad_str}"),
        tok,
    );
    assert_eq!(sess_hidden.status, 404);

    // Files & timeline
    let files = json_body(handle_request(&ctx, "GET", "/api/files", tok));
    assert_eq!(files["files"][0]["path"], "src/db.rs");
    assert_eq!(files["files"][0]["latest_session"]["external_id"], sid_str);
    {
        assert_eq!(handle_request(&ctx, "GET", "/api/reveal", tok).status, 405);
        assert_eq!(
            handle_request(&ctx, "POST", "/api/reveal", None).status,
            401
        );
        assert_eq!(
            handle_request(
                &ctx,
                "POST",
                "/api/reveal?project=unknown&path=src/db.rs",
                tok
            )
            .status,
            404
        );
    }
    let tl = json_body(handle_request(
        &ctx,
        "GET",
        "/api/file?path=src%2Fdb.rs",
        tok,
    ));
    assert_eq!(tl["timeline"].as_array().unwrap().len(), 1);

    let page = json_body(handle_request(&ctx, "GET", "/api/files?offset=1", tok));
    assert_eq!(page["total"], 1);
    assert_eq!(page["files"], serde_json::json!([]));
    let scoped = json_body(handle_request(
        &ctx,
        "GET",
        "/api/file?path=src%2Fdb.rs&project=other",
        tok,
    ));
    assert_eq!(scoped["timeline"], serde_json::json!([]));

    // Search finds visible, hides withheld
    let search_ok = json_body(handle_request(
        &ctx,
        "GET",
        "/api/search?q=search_index",
        tok,
    ));
    assert_eq!(search_ok["total"], 2);
    let search_hidden = json_body(handle_request(
        &ctx,
        "GET",
        "/api/search?q=hidden_token_query",
        tok,
    ));
    assert_eq!(search_hidden["total"], 0);

    // Context packet & handoff
    let pkt = json_body(handle_request(
        &ctx,
        "GET",
        &format!("/api/context?project={key}"),
        tok,
    ));
    assert!(
        pkt["packet"]["packet_text"]
            .as_str()
            .unwrap()
            .contains("Implement search_index")
    );

    let handoff = json_body(handle_request(
        &ctx,
        "GET",
        &format!("/api/handoff?tool=claude-code&id={sid_str}"),
        tok,
    ));
    assert_eq!(handoff["handoff"]["has_final_response"], true);
    assert!(
        handoff["handoff"]["handoff_text"]
            .as_str()
            .unwrap()
            .contains("src/db.rs")
    );

    // System health
    let sys = json_body(handle_request(&ctx, "GET", "/api/system", tok));
    assert_eq!(sys["initialized"], true);
    assert_eq!(sys["withheld"].as_array().unwrap().len(), 1);
}

#[test]
fn ui_templates_use_sanitized_fragments_and_errors_are_text() {
    // Guard the application boundary, excluding the vendored sanitizer itself.
    for module in [
        include_str!("../src/web/ui/app.js"),
        include_str!("../src/web/ui/project.js"),
        include_str!("../src/web/ui/batch.js"),
    ] {
        for sink in [
            ".innerHTML",
            ".outerHTML",
            "insertAdjacentHTML",
            "document.write(",
        ] {
            assert!(!module.contains(sink), "avoid raw HTML sink {sink}");
        }
    }
    let app = include_str!("../src/web/ui/app.js");
    assert!(app.contains("DOMPurify.sanitize("));
    assert!(app.contains("RETURN_DOM_FRAGMENT: true"));
    assert!(app.contains(".textContent = error.message"));
}
