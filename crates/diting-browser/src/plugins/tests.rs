use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::manifest::{
    detect_conflicts, discover_plugins, is_reserved_path, validate_manifest, PluginManifest,
};
use super::supervisor::{PluginManager, HDR_BYPASS_PLUGIN, HDR_HOST_TOKEN};
use super::{plugin_docs_handler, plugins_list_handler, proxy_middleware};

fn sample_manifest(id: &str, path: &str) -> PluginManifest {
    serde_json::from_value(json!({
        "protocol_version": 1,
        "id": id,
        "version": "0.1.0",
        "command": "echo",
        "routes": [{ "path": path, "methods": ["GET", "POST"], "match": "prefix" }]
    }))
    .unwrap()
}

#[test]
fn reserved_paths_are_rejected() {
    for p in [
        "/",
        "/health",
        "/status",
        "/doctor",
        "/engines",
        "/plugins",
        "/plugins/foo",
        "/json",
        "/json/version",
        "/devtools/browser/abc",
        "/wd/hub/session",
        "/_plugin/health",
    ] {
        assert!(is_reserved_path(p), "expected {p} to be reserved");
        let m = sample_manifest("demo", p);
        assert!(
            validate_manifest(m, Path::new("/tmp"), Some("demo")).is_err(),
            "manifest with reserved route {p} must fail"
        );
    }
    assert!(!is_reserved_path("/video"));
    assert!(!is_reserved_path("/activation/quota"));
    assert!(!is_reserved_path("/flow/run"));
}

#[test]
fn builtin_routes_require_explicit_override_and_native_search_is_protected() {
    for builtin in [
        "/fetch",
        "/search",
        "/v1/scrape",
        "/flow/run",
        "/session/create",
        "/session",
        "/render",
        "/pdf",
        "/video",
    ] {
        let m = sample_manifest("demo", builtin);
        assert!(
            validate_manifest(m, Path::new("/tmp"), Some("demo")).is_err(),
            "built-in route {builtin} without override:true must be rejected"
        );
    }

    // Prefix `/flow` would shadow `/flow/run`, so it must also require override:true.
    let m_prefix_flow = sample_manifest("demo", "/flow");
    assert!(validate_manifest(m_prefix_flow, Path::new("/tmp"), Some("demo")).is_err());

    // Exact `/flow/install` (used by overlay) does not overlap `/flow/run`, so override:false is valid.
    let m_flow_install: PluginManifest = serde_json::from_value(json!({
        "protocol_version": 1,
        "id": "overlay",
        "version": "0.1.0",
        "command": "echo",
        "routes": [
            { "path": "/flow/install", "methods": ["POST"], "match": "exact" },
            { "path": "/flow/run", "methods": ["POST"], "match": "exact", "override": true }
        ]
    }))
    .unwrap();
    assert!(validate_manifest(m_flow_install, Path::new("/tmp"), Some("overlay")).is_ok());

    // Native search engines cannot be claimed by plugins; custom additive names are allowed.
    for native in [
        "baidu",
        "bing",
        "sogou",
        "wikipedia",
        "arxiv",
        "github",
        "huggingface",
    ] {
        let mut m = sample_manifest("demo", "/ext");
        m.search_providers = vec![native.into()];
        assert!(
            validate_manifest(m, Path::new("/tmp"), Some("demo")).is_err(),
            "native search engine {native} must not be claimable by a plugin"
        );
    }
    let mut m_custom = sample_manifest("demo", "/ext");
    m_custom.search_providers = vec!["corp_kb".into()];
    assert!(validate_manifest(m_custom, Path::new("/tmp"), Some("demo")).is_ok());
}

#[test]
fn manifest_rejects_bad_version_and_path_traversal() {
    let mut m = sample_manifest("demo", "/ext");
    m.protocol_version = 2;
    assert!(validate_manifest(m, Path::new("/tmp"), Some("demo")).is_err());

    let mut m = sample_manifest("demo", "/ext");
    m.command = "../evil".to_string();
    assert!(validate_manifest(m, Path::new("/tmp"), Some("demo")).is_err());

    let mut m = sample_manifest("demo", "/ext");
    m.docs.readme = Some("../../etc/passwd".to_string());
    assert!(validate_manifest(m, Path::new("/tmp"), Some("demo")).is_err());

    let m = sample_manifest("demo", "/ext");
    assert!(validate_manifest(m, Path::new("/tmp"), Some("other_dir")).is_err());

    let mut m_min_ok = sample_manifest("demo", "/ext");
    m_min_ok.min_diting_version = Some("0.13.0".to_string());
    assert!(validate_manifest(m_min_ok, Path::new("/tmp"), Some("demo")).is_ok());

    let mut m_min_future = sample_manifest("demo", "/ext");
    m_min_future.min_diting_version = Some("99.0.0".to_string());
    assert!(validate_manifest(m_min_future, Path::new("/tmp"), Some("demo")).is_err());

    let mut m_min_bad = sample_manifest("demo", "/ext");
    m_min_bad.min_diting_version = Some("not-a-semver".to_string());
    assert!(validate_manifest(m_min_bad, Path::new("/tmp"), Some("demo")).is_err());
}

#[test]
fn conflict_detection_catches_overlapping_routes_and_providers() {
    let a = validate_manifest(sample_manifest("alpha", "/ext"), Path::new("/tmp"), None).unwrap();
    let b =
        validate_manifest(sample_manifest("beta", "/ext/sub"), Path::new("/tmp"), None).unwrap();
    assert!(detect_conflicts(&[a, b]).is_err());

    let mut ma = sample_manifest("alpha", "/a");
    ma.search_providers = vec!["custom_s".into()];
    let mut mb = sample_manifest("beta", "/b");
    mb.search_providers = vec!["custom_s".into()];
    let sa = validate_manifest(ma, Path::new("/tmp"), None).unwrap();
    let sb = validate_manifest(mb, Path::new("/tmp"), None).unwrap();
    assert!(detect_conflicts(&[sa, sb]).is_err());
}

#[test]
fn net_watch_matches_url_status_body_and_drains() {
    let mut nw = diting::diting_browser::page::net_watch::NetWatch::default();
    let armed = nw.set_rules_json(&json!([
        {
            "id": "pub_ok",
            "url_contains": "/api/publish",
            "status_min": 200,
            "status_max": 299,
            "body_contains": "\"ok\":true"
        },
        {
            "id": "any_track",
            "url_contains": "/track",
            "status_min": 200
        }
    ]));
    assert_eq!(armed, 2);

    nw.observe("https://ex.test/api/publish", 200, Some(b"{\"ok\":false}"));
    assert!(nw.peek_hits_json().is_empty());

    nw.observe("https://ex.test/api/publish", 200, Some(b"{\"ok\":true}"));
    nw.observe("https://ex.test/track?x=1", 204, None);
    let peeked = nw.peek_hits_json();
    assert_eq!(peeked.len(), 2);
    assert_eq!(peeked[0]["rule_id"], "pub_ok");
    assert_eq!(peeked[1]["rule_id"], "any_track");

    let drained = nw.take_hits_json();
    assert_eq!(drained.len(), 2);
    assert!(nw.peek_hits_json().is_empty());

    // Shorthand flow signature format (`contains` + `status` without `id`)
    // plus redirected final_url deduplication.
    let armed_shorthand = nw.set_rules_json(&json!([
        {
            "contains": "success.htm?primaryId=",
            "status": 200,
            "body_contains": "published"
        }
    ]));
    assert_eq!(armed_shorthand, 1);
    nw.observe_pair(
        "https://seller.test/submit.htm",
        "https://seller.test/success.htm?primaryId=99",
        200,
        Some(b"{\"state\":\"published\"}"),
    );
    let hits = nw.take_hits_json();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["rule_id"], "sig_0");
    assert_eq!(
        hits[0]["url"],
        "https://seller.test/success.htm?primaryId=99"
    );

    // `observe_redirect_only` fires only when initial_url did NOT already match.
    nw.observe(
        "https://seller.test/submit.htm",
        200,
        Some(b"{\"state\":\"published\"}"),
    );
    nw.observe_redirect_only(
        "https://seller.test/submit.htm",
        "https://seller.test/success.htm?primaryId=100",
        200,
        Some(b"{\"state\":\"published\"}"),
    );
    assert_eq!(nw.take_hits_json().len(), 1);

    nw.observe(
        "https://seller.test/success.htm?primaryId=101",
        200,
        Some(b"{\"state\":\"published\"}"),
    );
    nw.observe_redirect_only(
        "https://seller.test/success.htm?primaryId=101",
        "https://seller.test/success.htm?primaryId=101&step=2",
        200,
        Some(b"{\"state\":\"published\"}"),
    );
    assert_eq!(
        nw.take_hits_json().len(),
        1,
        "must not double-count when initial_url already matched"
    );
}

#[tokio::test]
async fn wildcard_bind_loopback_and_auth_gate_permit_plugin_host_callbacks() {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

    let v4_url = super::loopback_host_url(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8089));
    assert!(v4_url.ends_with(&format!("{}:8089", Ipv4Addr::LOCALHOST)));
    let v6_url = super::loopback_host_url(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 8089));
    assert!(v6_url.ends_with(&format!("[{}]:8089", Ipv6Addr::LOCALHOST)));

    let spec = validate_manifest(sample_manifest("demo", "/ext"), Path::new("/tmp"), None).unwrap();
    let mgr = PluginManager::from_specs(vec![spec], v4_url);
    let valid_host_token = mgr.slots[0].host_token.clone();
    let expected = "t-ok-0123456789abcdef".to_string();
    let pm = mgr.clone();

    let app = Router::new()
        .route("/session/s1/net-watch", post(|| async { "armed" }))
        .layer(axum::middleware::from_fn(move |req, next| {
            crate::auth::gate_with_plugins(expected.clone(), Some(pm.clone()), req, next)
        }));

    let bad = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/session/s1/net-watch")
                .header(HDR_HOST_TOKEN, "spoofed")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);

    let ok = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/session/s1/net-watch")
                .header(HDR_HOST_TOKEN, valid_host_token)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
}

#[tokio::test]
async fn e2e_out_of_process_plugin_proxy_override_and_bypass() {
    let tmp = tempfile::tempdir().unwrap();
    let pdir = tmp.path().join("echo_plugin");
    std::fs::create_dir_all(&pdir).unwrap();
    std::fs::write(pdir.join("README.md"), "# Echo Plugin\nHello agent.").unwrap();

    let py_script = r#"
import http.server, json, os, sys, threading

bind = os.environ["DITING_PLUGIN_BIND"]
host, port = bind.rsplit(":", 1)
token = os.environ["DITING_PLUGIN_TOKEN"]
host_url = os.environ["DITING_HOST_URL"]
host_token = os.environ["DITING_HOST_TOKEN"]

class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass
    def _auth_ok(self):
        return self.headers.get("X-Diting-Plugin-Token") == token
    def do_GET(self):
        if self.path == "/_plugin/health":
            self._json(200, {"ok": True, "id": "echo_plugin", "version": "0.1.0", "protocol_version": 1})
            return
        if not self._auth_ok():
            self._json(401, {"error": "unauthorized"})
            return
        if self.path.startswith("/ext/ping"):
            self._json(200, {"pong": True, "path": self.path, "has_host_url": bool(host_url), "has_host_token": bool(host_token)})
            return
        self._json(404, {"error": "not_found"})
    def do_POST(self):
        if self.path == "/_plugin/shutdown":
            if not self._auth_ok():
                self._json(401, {"error": "unauthorized"})
                return
            self._json(200, {"ok": True})
            threading.Thread(target=self.server.shutdown, daemon=True).start()
            return
        if not self._auth_ok():
            self._json(401, {"error": "unauthorized"})
            return
        if self.path == "/wrapped":
            length = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(length).decode("utf-8") if length else ""
            self._json(200, {"handled_by": "plugin", "body": raw})
            return
        self._json(404, {"error": "not_found"})
    def _json(self, code, obj):
        data = json.dumps(obj).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

server = http.server.ThreadingHTTPServer((host, int(port)), Handler)
server.serve_forever()
"#;
    std::fs::write(pdir.join("server.py"), py_script).unwrap();
    std::fs::write(
        pdir.join("plugin.json"),
        serde_json::to_string_pretty(&json!({
            "protocol_version": 1,
            "id": "echo_plugin",
            "version": "0.1.0",
            "description": "Test echo plugin",
            "command": "python3",
            "args": ["server.py"],
            "activation": "on_demand",
            "startup_timeout_ms": 5000,
            "routes": [
                { "path": "/ext", "methods": ["GET"], "match": "prefix" },
                { "path": "/wrapped", "methods": ["POST"], "match": "exact", "override": true }
            ],
            "docs": { "readme": "README.md" }
        }))
        .unwrap(),
    )
    .unwrap();

    let specs = discover_plugins(tmp.path(), None).unwrap();
    assert_eq!(specs.len(), 1);
    let mgr = PluginManager::from_specs(specs, "http://127.0.0.1:18089".to_string());
    let host_token = mgr.slots[0].host_token.clone();

    let app = Router::new()
        .route(
            "/wrapped",
            post(|| async { Json(json!({ "handled_by": "core" })) }),
        )
        .merge(
            Router::new()
                .route("/plugins", get(plugins_list_handler))
                .route("/plugins/:id/docs", get(plugin_docs_handler))
                .with_state(mgr.clone()),
        )
        .layer(axum::middleware::from_fn_with_state(
            mgr.clone(),
            proxy_middleware,
        ));

    // 1. On-demand cold start via /ext/ping?a=1
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ext/ping?a=1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["pong"], json!(true));
    assert_eq!(body["path"], json!("/ext/ping?a=1"));
    assert_eq!(body["has_host_token"], json!(true));

    // 2. GET /plugins shows running + docs
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let list: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(list["plugins"][0]["id"], json!("echo_plugin"));
    assert_eq!(list["plugins"][0]["status"], json!("running"));
    assert_eq!(list["plugins"][0]["has_docs"], json!(true));

    // 3. GET /plugins/echo_plugin/docs returns README
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins/echo_plugin/docs")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let md = String::from_utf8(
        resp.into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(md.contains("Echo Plugin"));

    // 4. Overridden route goes to plugin (even with spoofed bypass header without host token)
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/wrapped")
                .header(HDR_BYPASS_PLUGIN, "1")
                .body(Body::from("hello"))
                .unwrap(),
        )
        .await
        .unwrap();
    let v: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(v["handled_by"], json!("plugin"));
    assert_eq!(v["body"], json!("hello"));

    // 5. Valid host token + bypass header reaches core handler directly
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/wrapped")
                .header(HDR_BYPASS_PLUGIN, "1")
                .header(HDR_HOST_TOKEN, host_token)
                .body(Body::from("hello"))
                .unwrap(),
        )
        .await
        .unwrap();
    let v: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(v["handled_by"], json!("core"));

    mgr.shutdown_all().await;
    assert_eq!(mgr.slots[0].status_label().await, "idle");
}

#[tokio::test]
async fn e2e_additive_plugin_search_provider_dispatches_via_do_search() {
    let tmp = tempfile::tempdir().unwrap();
    let pdir = tmp.path().join("corp_kb_plugin");
    std::fs::create_dir_all(&pdir).unwrap();

    let py_script = r#"
import http.server, json, os, threading

bind = os.environ["DITING_PLUGIN_BIND"]
host, port = bind.rsplit(":", 1)
token = os.environ["DITING_PLUGIN_TOKEN"]

class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass
    def _auth_ok(self):
        return self.headers.get("X-Diting-Plugin-Token") == token
    def do_GET(self):
        if self.path == "/_plugin/health":
            self._json(200, {"ok": True, "id": "corp_kb_plugin", "version": "0.1.0", "protocol_version": 1})
            return
        self._json(404, {"error": "not_found"})
    def do_POST(self):
        if not self._auth_ok():
            self._json(401, {"error": "unauthorized"})
            return
        if self.path == "/_plugin/shutdown":
            self._json(200, {"ok": True})
            threading.Thread(target=self.server.shutdown, daemon=True).start()
            return
        if self.path == "/_plugin/search":
            length = int(self.headers.get("Content-Length", "0"))
            req = json.loads(self.rfile.read(length).decode("utf-8"))
            q = req.get("query", "")
            provider = req.get("provider", "")
            self._json(200, {
                "results": [
                    {
                        "title": f"KB doc for {q}",
                        "url": "https://kb.example.internal/doc/42",
                        "snippet": f"Internal hit from {provider}",
                        "extra": {"doc_id": 42}
                    }
                ]
            })
            return
        self._json(404, {"error": "not_found"})
    def _json(self, code, obj):
        data = json.dumps(obj).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

server = http.server.ThreadingHTTPServer((host, int(port)), Handler)
server.serve_forever()
"#;
    std::fs::write(pdir.join("server.py"), py_script).unwrap();
    std::fs::write(
        pdir.join("plugin.json"),
        serde_json::to_string_pretty(&json!({
            "protocol_version": 1,
            "id": "corp_kb_plugin",
            "version": "0.1.0",
            "command": "python3",
            "args": ["server.py"],
            "activation": "on_demand",
            "search_providers": ["corp_kb"]
        }))
        .unwrap(),
    )
    .unwrap();

    let specs = discover_plugins(tmp.path(), None).unwrap();
    let mgr = PluginManager::from_specs(specs, "http://127.0.0.1:18089".to_string());
    let empty_reg = crate::search::SearchEngineRegistry::with_engines(Vec::new());

    let req: crate::SearchRequest = serde_json::from_value(json!({
        "q": "diting architecture",
        "engines": ["corp_kb"],
        "max_results": 5
    }))
    .unwrap();
    let resp = crate::server::do_search_with_registry_and_plugins(&empty_reg, Some(&mgr), req)
        .await
        .unwrap();
    assert_eq!(resp.number_of_results, 1);
    assert_eq!(resp.results[0].url, "https://kb.example.internal/doc/42");
    assert_eq!(resp.results[0].engines, vec!["corp_kb"]);
    assert_eq!(
        resp.results[0].js_extract_result,
        Some(json!({"doc_id": 42}))
    );

    mgr.shutdown_all().await;
    assert_eq!(mgr.slots[0].last_exit_code_snapshot().await, Some(0));
}

#[tokio::test]
async fn plugin_crash_records_last_exit_code_restart_count_and_recovers() {
    let tmp = tempfile::tempdir().unwrap();
    let pdir = tmp.path().join("crashy_plugin");
    std::fs::create_dir_all(&pdir).unwrap();

    let py_script = r#"
import http.server, json, os, threading, time

bind = os.environ["DITING_PLUGIN_BIND"]
host, port = bind.rsplit(":", 1)
token = os.environ["DITING_PLUGIN_TOKEN"]

class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass
    def _auth_ok(self):
        return self.headers.get("X-Diting-Plugin-Token") == token
    def do_GET(self):
        if self.path == "/_plugin/health":
            self._json(200, {"ok": True, "id": "crashy_plugin", "version": "0.1.0", "protocol_version": 1})
            return
        if not self._auth_ok():
            self._json(401, {"error": "unauthorized"})
            return
        if self.path == "/ext/ok":
            self._json(200, {"ok": True, "pid": os.getpid()})
            return
        if self.path == "/ext/crash":
            self._json(200, {"crashing": True})
            def _die():
                time.sleep(0.05)
                os._exit(42)
            threading.Thread(target=_die, daemon=True).start()
            return
        self._json(404, {"error": "not_found"})
    def do_POST(self):
        if self.path == "/_plugin/shutdown" and self._auth_ok():
            self._json(200, {"ok": True})
            threading.Thread(target=self.server.shutdown, daemon=True).start()
            return
        self._json(404, {"error": "not_found"})
    def _json(self, code, obj):
        data = json.dumps(obj).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

server = http.server.ThreadingHTTPServer((host, int(port)), Handler)
server.serve_forever()
"#;
    std::fs::write(pdir.join("server.py"), py_script).unwrap();
    std::fs::write(
        pdir.join("plugin.json"),
        serde_json::to_string_pretty(&json!({
            "protocol_version": 1,
            "id": "crashy_plugin",
            "version": "0.1.0",
            "command": "python3",
            "args": ["server.py"],
            "activation": "on_demand",
            "routes": [
                { "path": "/ext", "methods": ["GET"], "match": "prefix" }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let specs = discover_plugins(tmp.path(), None).unwrap();
    let mgr = PluginManager::from_specs(specs, "http://127.0.0.1:18089".to_string());
    let app = Router::new()
        .route("/plugins", get(plugins_list_handler))
        .with_state(mgr.clone())
        .layer(axum::middleware::from_fn_with_state(
            mgr.clone(),
            proxy_middleware,
        ));

    // Initial spawn: last_exit_code is null.
    let r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ext/ok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let b1: Value =
        serde_json::from_slice(&r1.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let pid1 = b1["pid"].as_u64().unwrap();

    let inv1 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let list1: Value =
        serde_json::from_slice(&inv1.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(list1["plugins"][0]["last_exit_code"], Value::Null);
    assert_eq!(list1["plugins"][0]["restart_count"], json!(0));

    // Trigger exit(42), then send a follow-up request before calling /plugins so ensure_running
    // detects the unexpected exit, increments restart_count, records last_exit_code=42, and respawns.
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ext/crash")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    let r2 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ext/ok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    let b2: Value =
        serde_json::from_slice(&r2.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let pid2 = b2["pid"].as_u64().unwrap();
    assert_ne!(pid1, pid2);

    let inv2 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let list2: Value =
        serde_json::from_slice(&inv2.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(list2["plugins"][0]["status"], json!("running"));
    assert_eq!(list2["plugins"][0]["restart_count"], json!(1));
    assert_eq!(list2["plugins"][0]["last_exit_code"], json!(42));

    mgr.shutdown_all().await;
}

#[test]
fn round33_manifest_bounds_startup_timeout_ms() {
    let tmp = tempfile::tempdir().unwrap();
    let mut m: PluginManifest = serde_json::from_value(json!({
        "protocol_version": 1,
        "id": "demo_timeout",
        "version": "0.1.0",
        "command": "echo",
        "startup_timeout_ms": u64::MAX
    }))
    .unwrap();
    assert!(validate_manifest(m.clone(), tmp.path(), None).is_err());

    m.startup_timeout_ms = 0;
    let loaded = validate_manifest(m, tmp.path(), None).unwrap();
    assert_eq!(
        loaded.manifest.startup_timeout_ms,
        super::manifest::DEFAULT_STARTUP_TIMEOUT_MS
    );
}

#[cfg(unix)]
#[tokio::test]
async fn round60_plugin_symlink_escape_and_env_secret_isolation() {
    use std::os::unix::fs::symlink;

    // 1. Symlinked docs.readme or command escaping plugin dir must be rejected.
    let outside = tempfile::tempdir().unwrap();
    let secret_file = outside.path().join("host_secret.txt");
    std::fs::write(&secret_file, "TOP_SECRET_HOST_DATA").unwrap();

    let plugin_dir = tempfile::tempdir().unwrap();
    symlink(&secret_file, plugin_dir.path().join("README.md")).unwrap();
    symlink("/bin/sh", plugin_dir.path().join("run.sh")).unwrap();

    let m_readme: PluginManifest = serde_json::from_value(json!({
        "protocol_version": 1,
        "id": "sym_docs",
        "version": "0.1.0",
        "command": "echo",
        "docs": { "readme": "README.md" }
    }))
    .unwrap();
    assert!(
        validate_manifest(m_readme, plugin_dir.path(), None).is_err(),
        "symlinked README.md escaping plugin dir must be rejected"
    );

    let m_cmd: PluginManifest = serde_json::from_value(json!({
        "protocol_version": 1,
        "id": "sym_cmd",
        "version": "0.1.0",
        "command": "./run.sh"
    }))
    .unwrap();
    assert!(
        validate_manifest(m_cmd, plugin_dir.path(), None).is_err(),
        "symlinked command escaping plugin dir must be rejected"
    );

    // 2. Host secrets (DITING_TOKEN, DITING_PROXY, etc.) must NEVER be in the
    // subprocess allowlist or leak into plugin subprocesses.
    assert!(!super::supervisor::SAFE_ENV_ALLOWLIST.contains(&"DITING_TOKEN"));
    assert!(!super::supervisor::SAFE_ENV_ALLOWLIST.contains(&"DITING_PROXY"));
    if std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let pdir = tmp.path().join("env_probe");
    std::fs::create_dir_all(&pdir).unwrap();
    let script = r#"#!/usr/bin/env python3
import http.server, json, os, threading
host, port = os.environ["DITING_PLUGIN_BIND"].split(":")
token = os.environ["DITING_PLUGIN_TOKEN"]
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def _j(self, c, obj):
        b = json.dumps(obj).encode()
        self.send_response(c); self.send_header("Content-Type","application/json"); self.send_header("Content-Length",str(len(b))); self.end_headers(); self.wfile.write(b)
    def do_GET(self):
        if self.path == "/_plugin/health":
            self._j(200, {"ok": True, "id": "env_probe"}); return
        if self.headers.get("X-Diting-Plugin-Token") != token:
            self._j(401, {"error": "unauth"}); return
        self._j(200, {
            "has_canary": "DITING_ROUND60_SECRET_CANARY" in os.environ,
            "has_plugin_token": bool(os.environ.get("DITING_PLUGIN_TOKEN")),
        })
    def do_POST(self):
        if self.path == "/_plugin/shutdown" and self.headers.get("X-Diting-Plugin-Token") == token:
            self._j(200, {"ok": True})
            threading.Thread(target=self.server.shutdown, daemon=True).start()
http.server.ThreadingHTTPServer((host, int(port)), H).serve_forever()
"#;
    std::fs::write(pdir.join("probe.py"), script).unwrap();
    let manifest: PluginManifest = serde_json::from_value(json!({
        "protocol_version": 1,
        "id": "env_probe",
        "version": "0.1.0",
        "command": "python3",
        "args": ["probe.py"],
        "activation": "on_demand",
        "routes": [{"path": "/ext/env", "methods": ["GET"]}]
    }))
    .unwrap();
    let spec = validate_manifest(manifest, &pdir, Some("env_probe")).unwrap();
    let mgr = PluginManager::from_specs(vec![spec], "http://127.0.0.1:0".to_string());
    unsafe {
        std::env::set_var("DITING_ROUND60_SECRET_CANARY", "secret_value");
    }

    let app = Router::new()
        .route("/plugins", get(plugins_list_handler))
        .with_state(mgr.clone())
        .layer(axum::middleware::from_fn_with_state(
            mgr.clone(),
            proxy_middleware,
        ));
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/ext/env")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    unsafe {
        std::env::remove_var("DITING_ROUND60_SECRET_CANARY");
    }

    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["has_canary"], json!(false));
    assert_eq!(body["has_plugin_token"], json!(true));
    mgr.shutdown_all().await;
}
