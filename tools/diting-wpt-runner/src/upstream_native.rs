//! Native Rust HTTP/HTTPS Axum fallback server for upstream WPT runs when
//! official Python `wptserve` is disabled (`--native-server`) or unavailable.

use crate::meta::extract_wpt_meta_script_references;
use anyhow::Result;
use axum::{
    Router,
    body::Body,
    extract::{Query, State},
    http::{HeaderName, HeaderValue, StatusCode, Uri, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
    routing::any,
};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

const UPSTREAM_GENERATE_TESTS_SHIM: &str = r#"
;(function (global) {
  if (typeof global.generate_tests !== "function" && typeof global.test === "function") {
    global.generate_tests = function generate_tests(func, args, properties) {
      const isArray = Array.isArray(properties);
      Array.prototype.forEach.call(args, function (x, i) {
        global.test(
          function () {
            func.apply(this, x.slice(1));
          },
          x[0],
          isArray ? properties[i] : properties
        );
      });
    };
  }
})(typeof globalThis !== "undefined" ? globalThis : self);
"#;

const UPSTREAM_TESTHARNESSREPORT_JS: &str = r#"(function (global) {
  "use strict";
  if (typeof global.setup === "function") {
    global.setup({ output: false });
  }
  if (typeof global.generate_tests !== "function" && typeof global.test === "function") {
    global.generate_tests = function generate_tests(func, args, properties) {
      const isArray = Array.isArray(properties);
      Array.prototype.forEach.call(args, function (x, i) {
        global.test(
          function () {
            func.apply(this, x.slice(1));
          },
          x[0],
          isArray ? properties[i] : properties
        );
      });
    };
  }
  const SUBTEST_STATUS = { 0: "PASS", 1: "FAIL", 2: "TIMEOUT", 3: "NOTRUN", 4: "PRECONDITION_FAILED" };
  const HARNESS_STATUS = { 0: "OK", 1: "ERROR", 2: "TIMEOUT", 3: "PRECONDITION_FAILED" };
  global.__moliWptReport = { complete: false, status: { status: "PENDING", message: "" }, tests: [] };
  function cleanStr(v) {
    const s = String(v == null ? "" : v);
    return typeof s.toWellFormed === "function" ? s.toWellFormed() : s;
  }
  function normSub(r) {
    return (typeof r === "number" && Object.prototype.hasOwnProperty.call(SUBTEST_STATUS, r))
      ? SUBTEST_STATUS[r]
      : cleanStr(r || "NOTRUN");
  }
  function normHar(r) {
    return (typeof r === "number" && Object.prototype.hasOwnProperty.call(HARNESS_STATUS, r))
      ? HARNESS_STATUS[r]
      : cleanStr(r || "ERROR");
  }
  function mapTest(t) {
    return { name: cleanStr(t && t.name), status: normSub(t && t.status), message: cleanStr(t && t.message) };
  }
  if (typeof global.add_result_callback === "function") {
    global.add_result_callback(function (t) { global.__moliWptReport.tests.push(mapTest(t)); });
  }
  if (typeof global.add_completion_callback === "function") {
    global.add_completion_callback(function (tests, status) {
      global.__moliWptReport.tests = Array.from(tests || [], mapTest);
      global.__moliWptReport.status = {
        status: normHar(status && status.status),
        message: cleanStr(status && status.message),
      };
      global.__moliWptReport.complete = true;
      if (global.document && global.document.documentElement) {
        global.document.documentElement.dataset.moliWptDone = "true";
      }
    });
  }
})(typeof window !== "undefined" ? window : globalThis);
"#;

const UPSTREAM_TESTDRIVER_VENDOR_JS: &str = include_str!("../testdriver-vendor.js");

pub(crate) struct NativeUpstreamHandle {
    pub http_port: u16,
    pub https_port: u16,
    pub shutdown_txs: Vec<oneshot::Sender<()>>,
    pub tasks: Vec<JoinHandle<()>>,
}

struct NativeUpstreamState {
    wpt_root: PathBuf,
    fallback_roots: Vec<PathBuf>,
    http_primary: SocketAddr,
    http_alt: SocketAddr,
    https_primary: SocketAddr,
    https_alt: SocketAddr,
}

pub(crate) async fn spawn_native_upstream(wpt_root: &Path) -> Result<NativeUpstreamHandle> {
    let mut fallback_roots = Vec::new();
    if let Some(parent) = wpt_root.parent()
        && parent.join("resources/testharness.js").is_file()
    {
        fallback_roots.push(parent.to_path_buf());
    }
    let l_http1 = TcpListener::bind("127.0.0.1:0").await?;
    let p_http1 = l_http1.local_addr()?;
    let l_http2 = TcpListener::bind("127.0.0.1:0").await?;
    let p_http2 = l_http2.local_addr()?;
    let l_https1 = TcpListener::bind("127.0.0.1:0").await?;
    let p_https1 = l_https1.local_addr()?;
    let l_https2 = TcpListener::bind("127.0.0.1:0").await?;
    let p_https2 = l_https2.local_addr()?;

    let tls = build_self_signed_acceptor()?;
    let state = Arc::new(NativeUpstreamState {
        wpt_root: wpt_root.to_path_buf(),
        fallback_roots,
        http_primary: p_http1,
        http_alt: p_http2,
        https_primary: p_https1,
        https_alt: p_https2,
    });

    let app = Router::new()
        .route("/", any(serve_native_upstream))
        .route("/*path", any(serve_native_upstream))
        .with_state(state);

    let (tx1, rx1) = oneshot::channel();
    let (tx2, rx2) = oneshot::channel();
    let (tx3, rx3) = oneshot::channel();
    let (tx4, rx4) = oneshot::channel();

    let app1 = app.clone();
    let t1 = tokio::spawn(async move {
        let _ = axum::serve(l_http1, app1)
            .with_graceful_shutdown(async {
                let _ = rx1.await;
            })
            .await;
    });
    let app2 = app.clone();
    let t2 = tokio::spawn(async move {
        let _ = axum::serve(l_http2, app2)
            .with_graceful_shutdown(async {
                let _ = rx2.await;
            })
            .await;
    });
    let app3 = app.clone();
    let tls3 = tls.clone();
    let t3 = tokio::spawn(async move {
        serve_native_https(l_https1, tls3, app3, rx3).await;
    });
    let t4 = tokio::spawn(async move {
        serve_native_https(l_https2, tls, app, rx4).await;
    });

    Ok(NativeUpstreamHandle {
        http_port: p_http1.port(),
        https_port: p_https1.port(),
        shutdown_txs: vec![tx1, tx2, tx3, tx4],
        tasks: vec![t1, t2, t3, t4],
    })
}

pub(crate) fn build_self_signed_acceptor() -> Result<Arc<btls::ssl::SslAcceptor>> {
    use btls::{
        asn1::Asn1Time,
        hash::MessageDigest,
        pkey::PKey,
        rsa::Rsa,
        ssl::{SslAcceptor, SslMethod},
        x509::{X509, X509NameBuilder, extension::SubjectAlternativeName},
    };
    let rsa = Rsa::generate(2048)?;
    let pkey = PKey::from_rsa(rsa)?;
    let mut name = X509NameBuilder::new()?;
    name.append_entry_by_text("CN", "localhost")?;
    let name = name.build();

    let mut cert = X509::builder()?;
    cert.set_version(2)?;
    cert.set_subject_name(&name)?;
    cert.set_issuer_name(&name)?;
    cert.set_pubkey(&pkey)?;
    let not_before = Asn1Time::days_from_now(0)?;
    let not_after = Asn1Time::days_from_now(7)?;
    cert.set_not_before(&not_before)?;
    cert.set_not_after(&not_after)?;
    let san = SubjectAlternativeName::new()
        .dns("localhost")
        .dns("localhost.")
        .ip("127.0.0.1")
        .build(&cert.x509v3_context(None, None))?;
    cert.append_extension(&san)?;
    cert.sign(&pkey, MessageDigest::sha256())?;
    let cert = cert.build();

    let mut b = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls())?;
    b.set_private_key(&pkey)?;
    b.set_certificate(&cert)?;
    b.set_alpn_protos(b"\x08http/1.1").ok();
    Ok(Arc::new(b.build()))
}

async fn serve_native_https(
    listener: TcpListener,
    acceptor: Arc<btls::ssl::SslAcceptor>,
    app: Router,
    mut shutdown_rx: oneshot::Receiver<()>,
) {
    use hyper::server::conn::http1;
    use hyper_util::rt::TokioIo;
    use hyper_util::service::TowerToHyperService;

    loop {
        tokio::select! {
            _ = &mut shutdown_rx => break,
            accepted = listener.accept() => {
                let Ok((tcp, _)) = accepted else { continue };
                let acceptor = acceptor.clone();
                let svc = app.clone();
                tokio::spawn(async move {
                    let Ok(ssl) = btls::ssl::Ssl::new(acceptor.context()) else { return };
                    let Ok(mut tls_stream) = tokio_btls::SslStream::new(ssl, tcp) else { return };
                    if std::pin::Pin::new(&mut tls_stream).accept().await.is_err() { return }
                    let io = TokioIo::new(tls_stream);
                    let _ = http1::Builder::new()
                        .serve_connection(io, TowerToHyperService::new(svc))
                        .with_upgrades()
                        .await;
                });
            }
        }
    }
}

fn try_serve_native_py_handler(
    clean_rel: &str,
    query: &HashMap<String, String>,
) -> Option<Response> {
    match clean_rel {
        "common/redirect.py" | "workers/modules/resources/redirect.py" => {
            let loc = query.get("location")?;
            Some(axum::response::Redirect::temporary(loc).into_response())
        }
        "service-workers/service-worker/resources/redirect.py" => {
            let loc = query.get("Redirect")?;
            Some(axum::response::Redirect::temporary(loc).into_response())
        }
        "workers/support/nosiniff-error-worker.py" => {
            let mut r = typed_response(Vec::new(), "text/html");
            r.headers_mut().insert(
                HeaderName::from_static("x-content-type-options"),
                HeaderValue::from_static("nosniff"),
            );
            Some(r)
        }
        "workers/support/imported_script.py" => {
            let Some(mime) = query.get("mime") else {
                return Some((StatusCode::BAD_REQUEST, "missing mime query").into_response());
            };
            let Ok(hv) = HeaderValue::from_str(mime) else {
                return Some((StatusCode::BAD_REQUEST, "invalid mime query").into_response());
            };
            let mut r = Body::empty().into_response();
            r.headers_mut().insert(CONTENT_TYPE, hv);
            Some(r)
        }
        "workers/interfaces/WorkerGlobalScope/location/helper-redirect.py" => {
            Some(axum::response::Redirect::temporary("post-location-members.js?a").into_response())
        }
        "workers/modules/resources/export-on-load-script.py" => {
            let mut r = typed_response(
                b"export const importedModules = ['export-on-load-script.js'];".to_vec(),
                "text/javascript",
            );
            r.headers_mut().insert(
                HeaderName::from_static("access-control-allow-origin"),
                HeaderValue::from_static("*"),
            );
            r.headers_mut().insert(
                HeaderName::from_static("access-control-allow-headers"),
                HeaderValue::from_static("Service-Worker"),
            );
            Some(r)
        }
        "workers/baseurl/beta/import.py" => {
            Some(axum::response::Redirect::temporary("../gamma/import.js").into_response())
        }
        "workers/baseurl/beta/importScripts.py" => {
            Some(axum::response::Redirect::temporary("../gamma/importScripts.js").into_response())
        }
        "workers/baseurl/beta/sharedworker.py" => {
            Some(axum::response::Redirect::temporary("../gamma/sharedworker.js").into_response())
        }
        "workers/baseurl/beta/worker.py" => {
            Some(axum::response::Redirect::temporary("../gamma/worker.js").into_response())
        }
        "workers/baseurl/beta/xhr.py" => {
            Some(axum::response::Redirect::temporary("../gamma/xhr.js").into_response())
        }
        "workers/baseurl/beta/xhr-worker.py" => {
            Some(axum::response::Redirect::temporary("../gamma/xhr-worker.js").into_response())
        }
        _ => None,
    }
}

async fn serve_native_upstream(
    uri: Uri,
    Query(query): Query<HashMap<String, String>>,
    State(state): State<Arc<NativeUpstreamState>>,
) -> Response {
    let raw_path = uri.path();
    if raw_path == "/resources/testharnessreport.js" {
        return typed_response(
            UPSTREAM_TESTHARNESSREPORT_JS.as_bytes().to_vec(),
            "application/javascript; charset=utf-8",
        );
    }
    if raw_path == "/resources/testdriver-vendor.js" {
        return typed_response(
            UPSTREAM_TESTDRIVER_VENDOR_JS.as_bytes().to_vec(),
            "application/javascript; charset=utf-8",
        );
    }
    if raw_path == "/common/blank.html" {
        return typed_response(
            b"<!doctype html><title></title>".to_vec(),
            "text/html; charset=utf-8",
        );
    }
    if raw_path == "/common/redirect.py"
        && let Some(loc) = query.get("location")
    {
        return axum::response::Redirect::temporary(loc).into_response();
    }

    let clean_rel = match sanitize_rel_path(raw_path) {
        Some(p) => p,
        None => return (StatusCode::BAD_REQUEST, "invalid path").into_response(),
    };
    if let Some(py_resp) = try_serve_native_py_handler(&clean_rel, &query) {
        return py_resp;
    }
    let raw_query = uri.query().unwrap_or("");

    if let Some(resp) =
        try_serve_synthetic_multi_global(&clean_rel, raw_query, &query, &state).await
    {
        return resp;
    }

    let Some(fs_path) = resolve_fs_file(&state, &clean_rel) else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };

    let ctype = guess_content_type(&fs_path, &clean_rel);
    let mut resp = if (ctype.starts_with("text/")
        && clean_rel != "workers/worker-url-encoding.html")
        || ctype.contains("javascript")
        || ctype.contains("json")
        || ctype.contains("xml")
        || clean_rel.contains(".sub.")
    {
        match tokio::fs::read_to_string(&fs_path).await {
            Ok(text) => {
                let mut text = if clean_rel.contains(".sub.")
                    || query
                        .get("pipe")
                        .is_some_and(|p| p.split('|').any(|s| s.trim() == "sub"))
                {
                    substitute_wpt_vars(&clean_rel, text, &state, &query)
                } else {
                    text
                };
                if clean_rel == "resources/testharness.js" {
                    text.push_str(UPSTREAM_GENERATE_TESTS_SHIM);
                }
                typed_response(text.into_bytes(), ctype)
            }
            Err(_) => match tokio::fs::read(&fs_path).await {
                Ok(bytes) => typed_response(bytes, ctype),
                Err(_) => return (StatusCode::NOT_FOUND, "not found").into_response(),
            },
        }
    } else {
        match tokio::fs::read(&fs_path).await {
            Ok(bytes) => typed_response(bytes, ctype),
            Err(_) => return (StatusCode::NOT_FOUND, "not found").into_response(),
        }
    };

    apply_headers_sidecar(&mut resp, &fs_path).await;
    apply_pipe_query(&mut resp, &query);
    resp
}

async fn try_serve_synthetic_multi_global(
    clean_rel: &str,
    raw_query: &str,
    query: &HashMap<String, String>,
    state: &NativeUpstreamState,
) -> Option<Response> {
    let q_suffix = if raw_query.is_empty() {
        String::new()
    } else {
        format!("?{raw_query}")
    };

    if let Some(stem) = clean_rel.strip_suffix(".any.html") {
        let js_rel = format!("{stem}.any.js");
        let fs_js = resolve_fs_file(state, &js_rel)?;
        let src = tokio::fs::read_to_string(&fs_js).await.ok()?;
        let scripts = build_meta_script_tags(&js_rel, &src);
        let html = format!(
            "<!doctype html><meta charset=\"utf-8\"><script src=\"/resources/testharness.js\"></script><script src=\"/resources/testharnessreport.js\"></script><body><div id=\"log\"></div>{scripts}<script src=\"/{js_rel}{q_suffix}\"></script>"
        );
        return Some(typed_response(
            html.into_bytes(),
            "text/html; charset=utf-8",
        ));
    }
    if let Some(stem) = clean_rel.strip_suffix(".window.html") {
        let js_rel = format!("{stem}.window.js");
        let fs_js = resolve_fs_file(state, &js_rel)?;
        let src = tokio::fs::read_to_string(&fs_js).await.ok()?;
        let scripts = build_meta_script_tags(&js_rel, &src);
        let html = format!(
            "<!doctype html><meta charset=\"utf-8\"><script src=\"/resources/testharness.js\"></script><script src=\"/resources/testharnessreport.js\"></script><body><div id=\"log\"></div>{scripts}<script src=\"/{js_rel}{q_suffix}\"></script>"
        );
        return Some(typed_response(
            html.into_bytes(),
            "text/html; charset=utf-8",
        ));
    }
    if let Some(stem) = clean_rel.strip_suffix(".worker.html") {
        if let Some(any_stem) = stem.strip_suffix(".any") {
            let worker_url = format!("/{any_stem}.any.worker.js{q_suffix}");
            let html = format!(
                "<!doctype html><meta charset=\"utf-8\"><script src=\"/resources/testharness.js\"></script><script src=\"/resources/testharnessreport.js\"></script><body><div id=\"log\"></div><script>fetch_tests_from_worker(new Worker({}));</script>",
                serde_json::to_string(&worker_url).unwrap()
            );
            return Some(typed_response(
                html.into_bytes(),
                "text/html; charset=utf-8",
            ));
        }
        let js_rel = format!("{stem}.worker.js");
        if resolve_fs_file(state, &js_rel).is_some() {
            let worker_url = format!("/{js_rel}{q_suffix}");
            let html = format!(
                "<!doctype html><meta charset=\"utf-8\"><script src=\"/resources/testharness.js\"></script><script src=\"/resources/testharnessreport.js\"></script><body><div id=\"log\"></div><script>fetch_tests_from_worker(new Worker({}));</script>",
                serde_json::to_string(&worker_url).unwrap()
            );
            return Some(typed_response(
                html.into_bytes(),
                "text/html; charset=utf-8",
            ));
        }
    }
    if let Some(stem) = clean_rel.strip_suffix(".any.sharedworker.html") {
        let worker_url = format!("/{stem}.any.worker.js{q_suffix}");
        let html = format!(
            "<!doctype html><meta charset=\"utf-8\"><script src=\"/resources/testharness.js\"></script><script src=\"/resources/testharnessreport.js\"></script><body><div id=\"log\"></div><script>fetch_tests_from_worker(new SharedWorker({}));</script>",
            serde_json::to_string(&worker_url).unwrap()
        );
        return Some(typed_response(
            html.into_bytes(),
            "text/html; charset=utf-8",
        ));
    }
    if let Some(stem) = clean_rel
        .strip_suffix(".any.worker.js")
        .or_else(|| clean_rel.strip_suffix(".any.sharedworker.js"))
    {
        let js_rel = format!("{stem}.any.js");
        let fs_js = resolve_fs_file(state, &js_rel)?;
        let src = tokio::fs::read_to_string(&fs_js).await.ok()?;
        let src = if js_rel.contains(".sub.") {
            substitute_wpt_vars(&js_rel, src, state, query)
        } else {
            src
        };
        let mut body = String::from(
            "self.GLOBAL = { isWindow: () => false, isWorker: () => true, isShadowRealm: () => false };\nimportScripts(\"/resources/testharness.js\");\n",
        );
        for r in extract_wpt_meta_script_references(&src) {
            let resolved = resolve_script_ref(&js_rel, &r);
            body.push_str(&format!(
                "importScripts({});\n",
                serde_json::to_string(&resolved).unwrap()
            ));
        }
        body.push_str(&format!(
            "importScripts({});\n",
            serde_json::to_string(&format!("/{js_rel}{q_suffix}")).unwrap()
        ));
        return Some(typed_response(
            body.into_bytes(),
            "application/javascript; charset=utf-8",
        ));
    }
    None
}

fn build_meta_script_tags(js_rel: &str, src: &str) -> String {
    let mut tags = String::new();
    for r in extract_wpt_meta_script_references(src) {
        let resolved = resolve_script_ref(js_rel, &r);
        let escaped = resolved
            .replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;");
        tags.push_str(&format!("<script src=\"{escaped}\"></script>"));
    }
    tags
}

fn resolve_script_ref(base_js_rel: &str, reference: &str) -> String {
    if reference.starts_with('/')
        || reference.starts_with("http://")
        || reference.starts_with("https://")
    {
        return reference.to_string();
    }
    let parent = Path::new(base_js_rel)
        .parent()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    if parent.is_empty() {
        format!("/{reference}")
    } else {
        format!("/{parent}/{reference}")
    }
}

fn resolve_fs_file(state: &NativeUpstreamState, clean_rel: &str) -> Option<PathBuf> {
    let primary = state.wpt_root.join(clean_rel);
    if primary.is_file() {
        return Some(primary);
    }
    for fb in &state.fallback_roots {
        let cand = fb.join(clean_rel);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn sanitize_rel_path(raw: &str) -> Option<String> {
    let mut parts = Vec::new();
    for comp in Path::new(raw.trim_start_matches('/')).components() {
        match comp {
            Component::Normal(s) => parts.push(s.to_str()?.to_string()),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

fn substitute_wpt_vars(
    clean_rel: &str,
    source: String,
    state: &NativeUpstreamState,
    query: &HashMap<String, String>,
) -> String {
    let p_http1 = state.http_primary.port().to_string();
    let p_http2 = state.http_alt.port().to_string();
    let p_https1 = state.https_primary.port().to_string();
    let p_https2 = state.https_alt.port().to_string();

    let mut out = String::with_capacity(source.len());
    let mut rest = source.as_str();
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let tok = after[..end].trim();
        let rep = match tok {
            "host" | "browser_host" | "location[hostname]" => Some("localhost".to_string()),
            "location[scheme]" => Some("http".to_string()),
            "location[port]" | "ports[http][0]" => Some(p_http1.clone()),
            "ports[http][1]" => Some(p_http2.clone()),
            "ports[https][0]" => Some(p_https1.clone()),
            "ports[https][1]" => Some(p_https2.clone()),
            "location[host]" => Some(format!("localhost:{p_http1}")),
            "location[origin]" | "location[server]" => Some(format!("http://localhost:{p_http1}")),
            "location[path]" => Some(format!("/{clean_rel}")),
            _ if tok.starts_with("GET[") && tok.ends_with(']') => {
                let k = &tok[4..tok.len() - 1];
                Some(query.get(k).cloned().unwrap_or_default())
            }
            _ if tok.starts_with("domains[") || tok.starts_with("hosts[") => {
                if tok.contains("nonexistent") {
                    Some("nonexistent.localhost".to_string())
                } else if tok.contains("alt") && tok.contains("www2") {
                    Some("localhost.".to_string())
                } else if tok.contains("alt") || tok.contains("www1") {
                    Some("127.0.0.1".to_string())
                } else {
                    Some("localhost".to_string())
                }
            }
            _ => None,
        };
        if let Some(v) = rep {
            out.push_str(&v);
        } else {
            out.push_str("{{");
            out.push_str(&after[..end]);
            out.push_str("}}");
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

async fn apply_headers_sidecar(resp: &mut Response, fs_path: &Path) {
    let sidecar = PathBuf::from(format!("{}.headers", fs_path.display()));
    let Ok(text) = tokio::fs::read_to_string(&sidecar).await else {
        return;
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once(':')
            && let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(k.trim().as_bytes()),
                HeaderValue::from_str(v.trim()),
            )
        {
            resp.headers_mut().append(hn, hv);
        }
    }
}

fn apply_pipe_query(resp: &mut Response, query: &HashMap<String, String>) {
    let Some(pipe) = query.get("pipe") else {
        return;
    };
    for cmd in pipe.split('|').map(str::trim) {
        if let Some(inner) = cmd
            .strip_prefix("status(")
            .and_then(|s| s.strip_suffix(')'))
            && let Ok(code) = inner.trim().parse::<u16>()
            && let Ok(sc) = StatusCode::from_u16(code)
        {
            *resp.status_mut() = sc;
        } else if let Some(inner) = cmd
            .strip_prefix("header(")
            .and_then(|s| s.strip_suffix(')'))
            && let Some((k, rest)) = inner.split_once(',')
        {
            // WPT pipe `header(name, value)` replaces existing header values;
            // optional 3rd arg `True` appends (`header(name, value, True)`).
            let (val_str, do_append) = match rest.rsplit_once(',') {
                Some((lhs, rhs)) if rhs.trim().eq_ignore_ascii_case("true") => (lhs, true),
                Some((lhs, rhs)) if rhs.trim().eq_ignore_ascii_case("false") => (lhs, false),
                _ => (rest, false),
            };
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(k.trim().as_bytes()),
                HeaderValue::from_str(val_str.trim()),
            ) {
                if do_append {
                    resp.headers_mut().append(hn, hv);
                } else {
                    resp.headers_mut().insert(hn, hv);
                }
            }
        }
    }
}

fn is_extensionless_worker_script(clean_rel: &str) -> bool {
    matches!(
        clean_rel,
        "workers/constructors/Worker/1"
            | "workers/constructors/Worker/Infinity"
            | "workers/constructors/Worker/NaN"
            | "workers/constructors/Worker/null"
            | "workers/constructors/Worker/undefined"
            | "workers/constructors/SharedWorker/1"
            | "workers/constructors/SharedWorker/Infinity"
            | "workers/constructors/SharedWorker/NaN"
            | "workers/constructors/SharedWorker/null"
            | "workers/constructors/SharedWorker/undefined"
            | "workers/interfaces/WorkerUtils/importScripts/1"
            | "workers/interfaces/WorkerUtils/importScripts/Infinity"
            | "workers/interfaces/WorkerUtils/importScripts/NaN"
            | "workers/interfaces/WorkerUtils/importScripts/null"
            | "workers/interfaces/WorkerUtils/importScripts/undefined"
    )
}

fn guess_content_type(path: &Path, clean_rel: &str) -> &'static str {
    if clean_rel == "workers/worker-url-encoding.html" {
        return "text/html";
    }
    match path.extension().and_then(|e| e.to_str()) {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("xhtml") => "application/xhtml+xml; charset=utf-8",
        Some("svg") => "image/svg+xml; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("xml") => "application/xml; charset=utf-8",
        Some("idl" | "txt") => "text/plain; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("woff2") => "font/woff2",
        None if is_extensionless_worker_script(clean_rel) => "application/javascript",
        _ => "application/octet-stream",
    }
}

fn typed_response(bytes: Vec<u8>, content_type: &'static str) -> Response {
    let mut r = Body::from(bytes).into_response();
    r.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    r
}
