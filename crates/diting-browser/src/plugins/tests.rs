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
