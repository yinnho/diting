//! Phase 9C WPT compliance tests: Worklets (`CSS.{animation,layout,paint}Worklet`,
//! `AudioWorklet` + `AudioWorkletNode`), Trusted Types sample clipping & Function
//! family prefix stripping, TT eval mutation throwing `EvalError`, MathML & exact
//! event-handler allowlist, `createHTML()` 0-arg `TypeError`, unified `javascript:`
//! navigation (`'unsafe-hashes'`, TT Pre-Navigation Check, disconnect abort),
//! Module Worker static import CSP & sync `blob:` / JSON `SyntaxError`, Worker
//! TT SPV microtask ordering, `frame-ancestors` report delivery, and SRI polish.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use super::common::setup_runtime;
use crate::runtime::JsRuntime;
use crate::security::{CspPolicyList, has_valid_sri_metadata, verify_subresource_integrity};

struct AllowPrivateNetGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}
impl AllowPrivateNetGuard {
    fn acquire() -> Self {
        let _lock = crate::PRIVATE_NET_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // SAFETY: serialized test-only process env mutation.
        unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };
        Self { _lock }
    }
}
impl Drop for AllowPrivateNetGuard {
    fn drop(&mut self) {
        // SAFETY: serialized test-only process env mutation.
        unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") };
    }
}

fn setup_csp_runtime(
    html: &str,
    url: &str,
    enforced: &[&str],
    report_only: &[&str],
    reporting_endpoints: &str,
    report_to: &str,
) -> JsRuntime {
    let rt = setup_runtime(html);
    rt.set_url(url);
    let mut csp = CspPolicyList::default();
    for h in enforced {
        csp.add_header_value(h);
    }
    for h in report_only {
        csp.add_report_only_header_value(h);
    }
    if !reporting_endpoints.is_empty() || !report_to.is_empty() {
        csp.set_reporting_headers(reporting_endpoints.to_string(), report_to.to_string());
    }
    rt.set_csp(csp);
    rt
}

struct RecordedReq {
    path: String,
    headers: String,
    body: String,
}

fn spawn_test_server(
    handler: impl Fn(&str) -> (u16, Vec<(&'static str, String)>, String) + Send + Sync + 'static,
) -> (u16, Arc<Mutex<Vec<RecordedReq>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let rec_clone = recorded.clone();
    let handler = Arc::new(handler);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let rec = rec_clone.clone();
            let h = handler.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    return;
                }
                let raw = String::from_utf8_lossy(&buf[..n]).to_string();
                let first_line = raw.lines().next().unwrap_or("");
                let path = first_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                let (head, body) = raw
                    .split_once("\r\n\r\n")
                    .map(|(a, b)| (a.to_string(), b.to_string()))
                    .unwrap_or((raw.clone(), String::new()));
                rec.lock().unwrap().push(RecordedReq {
                    path: path.clone(),
                    headers: head,
                    body,
                });
                let (status, extra_hdrs, resp_body) = h(&path);
                let reason = match status {
                    200 => "OK",
                    302 => "Found",
                    404 => "Not Found",
                    _ => "Status",
                };
                let mut out = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    resp_body.len()
                );
                for (k, v) in extra_hdrs {
                    out.push_str(&format!("{k}: {v}\r\n"));
                }
                out.push_str("\r\n");
                out.push_str(&resp_body);
                let _ = stream.write_all(out.as_bytes());
                let _ = stream.flush();
            });
        }
    });
    (port, recorded)
}

#[tokio::test]
async fn worklet_surfaces_csp_redirects_and_audioworklet_eval_tt() {
    let _net_guard = AllowPrivateNetGuard::acquire();

    // 1. Worklet instances & script-src vs worker-src precedence
    let mut rt_ws = setup_csp_runtime(
        "<html><body></body></html>",
        "https://app.example/",
        &["worker-src 'none'"],
        &[],
        "",
        "",
    );
    let ws_check = rt_ws
        .evaluate(
            r#"(() => {
                globalThis.__animOk = false;
                globalThis.__layoutOk = false;
                const isAnim = CSS.animationWorklet instanceof Worklet;
                const isLayout = CSS.layoutWorklet instanceof Worklet;
                const isPaint = CSS.paintWorklet instanceof Worklet;
                CSS.animationWorklet.addModule('data:text/javascript,export default 1;').then(() => { globalThis.__animOk = true; });
                CSS.layoutWorklet.addModule('data:text/javascript,export default 2;').then(() => { globalThis.__layoutOk = true; });
                return { isAnim, isLayout, isPaint };
            })()"#,
        )
        .unwrap();
    assert_eq!(
        ws_check,
        serde_json::json!({ "isAnim": true, "isLayout": true, "isPaint": true })
    );
    rt_ws.run_event_loop_until_idle(2000).await;
    assert_eq!(
        rt_ws
            .evaluate("({ a: globalThis.__animOk, l: globalThis.__layoutOk })")
            .unwrap(),
        serde_json::json!({ "a": true, "l": true })
    );

    // 2. Redirect CSP blocking + JSON import connect-src + AudioWorklet eval/TT blocking
    let (port_other, other_reqs) = spawn_test_server(|_| {
        (
            200,
            vec![
                ("Content-Type", "application/javascript".into()),
                ("Access-Control-Allow-Origin", "*".into()),
            ],
            "export const evil = 1;".into(),
        )
    });
    let (port_main, _) = spawn_test_server(move |path| match path {
        "/import-redir.js" => (
            200,
            vec![
                ("Content-Type", "application/javascript".into()),
                ("Access-Control-Allow-Origin", "*".into()),
            ],
            "import '/redir-to-other.js';".into(),
        ),
        "/redir-to-other.js" => (
            302,
            vec![
                ("Location", format!("http://127.0.0.1:{port_other}/evil.js")),
                ("Access-Control-Allow-Origin", "*".into()),
            ],
            String::new(),
        ),
        "/import-json.js" => (
            200,
            vec![
                ("Content-Type", "application/javascript".into()),
                ("Access-Control-Allow-Origin", "*".into()),
            ],
            "import data from '/dummy.json' with { type: 'json' }; export default data;".into(),
        ),
        "/dummy.json" => (
            200,
            vec![
                ("Content-Type", "application/json".into()),
                ("Access-Control-Allow-Origin", "*".into()),
            ],
            r#"{"ok":true}"#.into(),
        ),
        "/worklet-eval.js" => (
            200,
            vec![
                ("Content-Type", "application/javascript".into()),
                ("Access-Control-Allow-Origin", "*".into()),
            ],
            r#"class EvalProcessor extends AudioWorkletProcessor {
                constructor() {
                    super();
                    this.port.onmessage = () => {
                        try { eval('1 + 2 + 3'); this.port.postMessage('eval allowed'); }
                        catch (e) { this.port.postMessage('eval blocked'); }
                    };
                }
            }
            registerProcessor('eval-processor', EvalProcessor);"#
                .into(),
        ),
        _ => (404, vec![], "not found".into()),
    });

    let base_url = format!("http://127.0.0.1:{port_main}/index.html");
    let mut rt_redir = setup_csp_runtime(
        "<html><body></body></html>",
        &base_url,
        &["script-src 'self' 'unsafe-inline'; connect-src 'none'"],
        &[],
        "",
        "",
    );
    rt_redir
        .evaluate(
            r#"(() => {
                globalThis.__spvs = [];
                globalThis.__reports = [];
                document.addEventListener('securitypolicyviolation', e => {
                    globalThis.__spvs.push({ dir: e.effectiveDirective, blocked: e.blockedURI, ref: e.referrer });
                });
                new ReportingObserver(rs => {
                    for (const r of rs) {
                        globalThis.__reports.push({
                            dir: r.body.effectiveDirective,
                            ref: r.body.referrer,
                            refType: typeof r.body.referrer,
                            sf: r.body.sourceFile,
                            ln: r.body.lineNumber,
                            col: r.body.columnNumber,
                        });
                    }
                }, { types: ['csp-violation'] }).observe();
                globalThis.__redirErr = '';
                globalThis.__jsonErr = '';
                CSS.paintWorklet.addModule('/import-redir.js').catch(e => { globalThis.__redirErr = e.name; });
                new AudioContext().audioWorklet.addModule('/import-json.js').catch(e => { globalThis.__jsonErr = e.name; });
            })()"#,
        )
        .unwrap();
    rt_redir.run_event_loop_until_idle(3000).await;
    let res = rt_redir
        .evaluate("({ redirErr: globalThis.__redirErr, jsonErr: globalThis.__jsonErr, spvs: globalThis.__spvs, reports: globalThis.__reports })")
        .unwrap();
    assert_eq!(res["redirErr"], "AbortError");
    assert_eq!(res["jsonErr"], "AbortError");
    // Redirect target must NOT have been fetched!
    assert_eq!(other_reqs.lock().unwrap().len(), 0);
    let spvs = res["spvs"].as_array().unwrap();
    assert!(spvs.iter().any(|s| s["dir"] == "script-src-elem"));
    assert!(spvs.iter().any(|s| s["dir"] == "connect-src"));
    let reports = res["reports"].as_array().unwrap();
    assert!(!reports.is_empty());
    assert_eq!(reports[0]["ref"], "");
    assert_eq!(reports[0]["refType"], "string");
    assert!(reports[0]["sf"].is_null());

    // 3. AudioWorklet eval blocked by CSP (no 'unsafe-eval')
    let mut rt_aw_csp = setup_csp_runtime(
        "<html><body></body></html>",
        &base_url,
        &["script-src 'self' 'unsafe-inline'; connect-src 'self'"],
        &[],
        "",
        "",
    );
    rt_aw_csp
        .evaluate(
            r#"(() => {
                globalThis.__awRes = '';
                (async () => {
                    const ctx = new OfflineAudioContext(2, 44100, 44100);
                    await ctx.audioWorklet.addModule('/worklet-eval.js');
                    const node = new AudioWorkletNode(ctx, 'eval-processor');
                    node.port.onmessage = ev => { globalThis.__awRes = ev.data; };
                    node.port.postMessage('go');
                })();
            })()"#,
        )
        .unwrap();
    rt_aw_csp.run_event_loop_until_idle(3000).await;
    assert_eq!(
        rt_aw_csp.evaluate("globalThis.__awRes").unwrap(),
        "eval blocked"
    );

    // 4. AudioWorklet eval blocked by Trusted Types (even with 'unsafe-eval')
    let mut rt_aw_tt = setup_csp_runtime(
        "<html><body></body></html>",
        &base_url,
        &[
            "script-src 'self' 'unsafe-inline' 'unsafe-eval'; require-trusted-types-for 'script'; connect-src 'self'",
        ],
        &[],
        "",
        "",
    );
    rt_aw_tt
        .evaluate(
            r#"(() => {
                globalThis.__awTtRes = '';
                (async () => {
                    const ctx = new OfflineAudioContext(2, 44100, 44100);
                    await ctx.audioWorklet.addModule('/worklet-eval.js');
                    const node = new AudioWorkletNode(ctx, 'eval-processor');
                    node.port.onmessage = ev => { globalThis.__awTtRes = ev.data; };
                    node.port.postMessage('go');
                })();
            })()"#,
        )
        .unwrap();
    rt_aw_tt.run_event_loop_until_idle(3000).await;
    assert_eq!(
        rt_aw_tt.evaluate("globalThis.__awTtRes").unwrap(),
        "eval blocked"
    );
}

#[tokio::test]
async fn trusted_types_sample_clipping_function_prefix_and_eval_mutation() {
    let mut rt = setup_csp_runtime(
        "<html><body><div id='d'></div></body></html>",
        "https://app.example/page.html#frag",
        &["require-trusted-types-for 'script'"],
        &[],
        "",
        "",
    );
    rt.evaluate(
        r#"(() => {
            globalThis.__samples = [];
            globalThis.__sourceFiles = [];
            document.addEventListener('securitypolicyviolation', e => {
                globalThis.__samples.push(e.sample);
                globalThis.__sourceFiles.push(e.sourceFile);
            });
            const d = document.getElementById('d');
            try { d.innerHTML = '1234567890123456789012345678901234567890XXXX'; } catch (_) {}
            const evalSample = "evil = '1234567890123456789012345678901234567890;'";
            try { eval(evalSample); } catch (_) {}
            const body = "return '1234567890123456789012345678901234567890';";
            const AsyncFunction = async function() {}.constructor;
            const GeneratorFunction = function*() {}.constructor;
            const AsyncGeneratorFunction = async function*() {}.constructor;
            for (const Ctor of [Function, AsyncFunction, GeneratorFunction, AsyncGeneratorFunction]) {
                try { new Ctor('a', 'b', body); } catch (_) {}
            }
            // UTF-16 surrogate pair clipping per WPT `.tentative.html` (CSP issue #704):
            // 39 ASCII + surrogate pair -> 41 UTF-16 units (keeps whole pair),
            // 40 ASCII + surrogate pair -> 40 UTF-16 units (drops pair).
            try { d.innerHTML = 'a'.repeat(39) + '\u{1F600}tail'; } catch (_) {}
            try { d.innerHTML = 'b'.repeat(40) + '\u{1F600}tail'; } catch (_) {}
        })()"#,
    )
    .unwrap();
    rt.run_event_loop_until_idle(1500).await;
    let samples = rt.evaluate("globalThis.__samples").unwrap();
    let arr = samples.as_array().unwrap();
    assert_eq!(
        arr[0],
        "Element innerHTML|1234567890123456789012345678901234567890"
    );
    assert_eq!(arr[1], "eval|evil = '12345678901234567890123456789012");
    let expected_fn = format!(
        "Function|{}",
        &"(a,b\n) {\nreturn '1234567890123456789012345678901234567890';\n}"[..40]
    );
    for item in &arr[2..6] {
        assert_eq!(item.as_str().unwrap(), expected_fn);
    }
    assert_eq!(
        arr[6].as_str().unwrap(),
        format!("Element innerHTML|{}\u{1F600}", "a".repeat(39))
    );
    assert_eq!(
        arr[7].as_str().unwrap(),
        format!("Element innerHTML|{}", "b".repeat(40))
    );
    // Verify no `#frag` leaked into sourceFile
    let sfs = rt.evaluate("globalThis.__sourceFiles").unwrap();
    for sf in sfs.as_array().unwrap() {
        assert!(!sf.as_str().unwrap_or("").contains('#'));
    }
}

#[test]
fn trusted_types_mathml_allowlist_and_create_zero_args() {
    let mut rt = setup_csp_runtime(
        "<html><body></body></html>",
        "https://app.example/",
        &["require-trusted-types-for 'script'"],
        &[],
        "",
        "",
    );
    let res = rt
        .evaluate(
            r#"(() => {
                const seen = [];
                const p = trustedTypes.createPolicy('default', {
                    createHTML: s => s,
                    createScript: (s, ty, sink) => { seen.push(sink); return 'SAFE'; },
                    createScriptURL: s => s,
                });
                const mrow = document.createElementNS('http://www.w3.org/1998/Math/MathML', 'mrow');
                mrow.setAttribute('onclick', 'bad()');
                const div = document.createElement('div');
                div.setAttribute('onafterprint', 'bad()');
                div.setAttribute('onwaitingforkey', 'bad()');
                div.setAttribute('onbegin', 'bad()');
                // Non-element-handler attributes starting with `on` must NOT invoke default policy
                div.setAttribute('onreadystatechange', 'raw1');
                div.setAttribute('onopen', 'raw2');
                div.setAttribute('onfoo', 'raw3');
                div.setAttribute('one', 'raw4');

                let html0 = false, script0 = false, url0 = false;
                try { p.createHTML(); } catch (e) { html0 = e instanceof TypeError; }
                try { p.createScript(); } catch (e) { script0 = e instanceof TypeError; }
                try { p.createScriptURL(); } catch (e) { url0 = e instanceof TypeError; }
                return {
                    seen,
                    mrowClick: mrow.getAttribute('onclick'),
                    divRaw: [
                        div.getAttribute('onreadystatechange'),
                        div.getAttribute('onopen'),
                        div.getAttribute('onfoo'),
                        div.getAttribute('one'),
                    ],
                    html0,
                    script0,
                    url0,
                };
            })()"#,
        )
        .unwrap();
    assert_eq!(
        res,
        serde_json::json!({
            "seen": [
                "Element onclick",
                "Element onafterprint",
                "Element onwaitingforkey",
                "Element onbegin",
            ],
            "mrowClick": "SAFE",
            "divRaw": ["raw1", "raw2", "raw3", "raw4"],
            "html0": true,
            "script0": true,
            "url0": true,
        })
    );
}

#[tokio::test]
async fn unified_javascript_url_navigation_csp_and_tt() {
    // 1. `<a href="javascript:...">` & `<a target="_blank" rel="opener">` with `'unsafe-hashes'`
    let mut rt_uh = setup_csp_runtime(
        "<html><body></body></html>",
        "https://app.example/",
        &[
            "script-src 'unsafe-hashes' 'sha256-l0Wxf12cHMZT6UQ2zsQ7AcFSb6Y198d37Ki8zWITecM=' 'sha256-N5bidCKdNO1nSPa1G7MdL6S7Y7MKZ7UMIS/40JBMSe4='",
        ],
        &[],
        "",
        "",
    );
    rt_uh
        .evaluate(
            r#"(() => {
                globalThis.__navCount = 0;
                globalThis.__blocked = [];
                window.navigated = () => { globalThis.__navCount++; };
                window.addEventListener('securitypolicyviolation', e => {
                    globalThis.__blocked.push({ dir: e.violatedDirective, uri: e.blockedURI });
                });
                const a1 = document.createElement('a');
                a1.setAttribute('href', 'javascript:navigated();');
                document.body.appendChild(a1);
                a1.click();

                const a2 = document.createElement('a');
                a2.setAttribute('target', '_blank');
                a2.setAttribute('rel', 'opener');
                a2.setAttribute('href', 'javascript:opener.navigated();');
                document.body.appendChild(a2);
                a2.click();

                const a3 = document.createElement('a');
                a3.setAttribute('href', 'javascript:evil();');
                document.body.appendChild(a3);
                a3.click();
            })()"#,
        )
        .unwrap();
    rt_uh.run_event_loop_until_idle(1500).await;
    assert_eq!(
        rt_uh
            .evaluate("({ count: globalThis.__navCount, blocked: globalThis.__blocked })")
            .unwrap(),
        serde_json::json!({
            "count": 2,
            "blocked": [{ "dir": "script-src-elem", "uri": "inline" }],
        })
    );

    // 2. Report-only TT + throwing defaultPolicy on `window.location = "javascript:..."`
    let mut rt_ro = setup_csp_runtime(
        "<html><body></body></html>",
        "https://app.example/",
        &[],
        &["require-trusted-types-for 'script'"],
        "",
        "",
    );
    rt_ro
        .evaluate(
            r#"(() => {
                globalThis.__ran = false;
                globalThis.__viols = [];
                window.addEventListener('securitypolicyviolation', e => {
                    globalThis.__viols.push({ dir: e.violatedDirective, disp: e.disposition, sample: e.sample });
                });
                trustedTypes.createPolicy('default', {
                    createScript: () => { throw new Error('boom'); },
                });
                let threw = false;
                try { window.location = 'javascript:globalThis.__ran = true;'; } catch (_) { threw = true; }
                globalThis.__threw = threw;
            })()"#,
        )
        .unwrap();
    rt_ro.run_event_loop_until_idle(1500).await;
    assert_eq!(
        rt_ro
            .evaluate(
                "({ threw: globalThis.__threw, ran: globalThis.__ran, viols: globalThis.__viols })"
            )
            .unwrap(),
        serde_json::json!({
            "threw": false,
            "ran": true,
            "viols": [{
                "dir": "require-trusted-types-for",
                "disp": "report",
                "sample": "Location href|globalThis.__ran = true;",
            }],
        })
    );

    // 3. `iframe.src = "javascript:..."` disconnect abort inside defaultPolicy (`navigate-to-javascript-url-009.html`)
    let mut rt_if = setup_csp_runtime(
        "<html><head></head><body></body></html>",
        "https://app.example/",
        &["require-trusted-types-for 'script'"],
        &[],
        "",
        "",
    );
    rt_if
        .evaluate(
            r#"(() => {
                globalThis.__ifRan = false;
                globalThis.__ifLoads = 0;
                window.execIf = () => { globalThis.__ifRan = true; };
                const el = document.createElement('iframe');
                el.addEventListener('load', () => { globalThis.__ifLoads++; });
                el.src = 'javascript:parent.execIf()';
                document.head.appendChild(el);
                trustedTypes.createPolicy('default', {
                    createScript: s => { el.remove(); return s; },
                });
            })()"#,
        )
        .unwrap();
    rt_if.run_event_loop_until_idle(1500).await;
    assert_eq!(
        rt_if
            .evaluate("({ ran: globalThis.__ifRan, loads: globalThis.__ifLoads })")
            .unwrap(),
        serde_json::json!({ "ran": false, "loads": 0 })
    );
}

#[tokio::test]
async fn module_worker_static_import_csp_blob_snap_and_json_syntax_error() {
    let _net_guard = AllowPrivateNetGuard::acquire();

    let (port_other, other_reqs) = spawn_test_server(|_| {
        (
            200,
            vec![
                ("Content-Type", "application/javascript".into()),
                ("Access-Control-Allow-Origin", "*".into()),
            ],
            "export const x = 42;".into(),
        )
    });
    let (port_main, _) = spawn_test_server(move |path| match path {
        "/worker-imp.js" => (
            200,
            vec![
                ("Content-Type", "application/javascript".into()),
                ("Access-Control-Allow-Origin", "*".into()),
            ],
            format!("import 'http://127.0.0.1:{port_other}/cross.js';"),
        ),
        "/worker-json-imp.js" => (
            200,
            vec![
                ("Content-Type", "application/javascript".into()),
                ("Access-Control-Allow-Origin", "*".into()),
            ],
            "import j from '/data.json' with { type: 'json' }; postMessage(j);".into(),
        ),
        "/worker-dyn.js" => (
            200,
            vec![
                ("Content-Type", "application/javascript".into()),
                ("Access-Control-Allow-Origin", "*".into()),
            ],
            r#"const b = new Blob(['export const val = 777;'], { type: 'application/javascript' });
            const u = URL.createObjectURL(b);
            const p1 = import(u);
            URL.revokeObjectURL(u);
            const p2 = import('/bad.json', { with: { type: 'json' } }).then(
                () => 'unexpected-ok',
                e => ({ isSyntax: e instanceof SyntaxError, name: e.name })
            );
            Promise.all([p1, p2]).then(([m, r2]) => postMessage({ val: m.val, r2 }));"#
                .into(),
        ),
        "/bad.json" => (
            200,
            vec![
                ("Content-Type", "application/json".into()),
                ("Access-Control-Allow-Origin", "*".into()),
            ],
            "{not valid json".into(),
        ),
        _ => (404, vec![], "not found".into()),
    });

    let base_url = format!("http://127.0.0.1:{port_main}/index.html");

    // 1. Static import blocked by creator doc `worker-src 'self'` & JSON import by `connect-src 'none'`
    let mut rt_csp = setup_csp_runtime(
        "<html><body></body></html>",
        &base_url,
        &["worker-src 'self'; connect-src 'none'"],
        &[],
        "",
        "",
    );
    rt_csp
        .evaluate(
            r#"(() => {
                globalThis.__spvs = [];
                globalThis.__wErr = 0;
                document.addEventListener('securitypolicyviolation', e => {
                    globalThis.__spvs.push(e.effectiveDirective);
                });
                const w1 = new Worker('/worker-imp.js', { type: 'module' });
                w1.onerror = () => { globalThis.__wErr++; };
                const w2 = new Worker('/worker-json-imp.js', { type: 'module' });
                w2.onerror = () => { globalThis.__wErr++; };
            })()"#,
        )
        .unwrap();
    rt_csp.run_event_loop_until_idle(3000).await;
    let res = rt_csp
        .evaluate("({ spvs: globalThis.__spvs, errs: globalThis.__wErr })")
        .unwrap();
    assert_eq!(res["errs"], 2, "res={res}");
    assert_eq!(other_reqs.lock().unwrap().len(), 0);
    let spvs = res["spvs"].as_array().unwrap();
    assert!(spvs.iter().any(|d| d == "worker-src"));
    assert!(spvs.iter().any(|d| d == "connect-src"));

    // 2. Sync blob: snapshot before revokeObjectURL + invalid JSON rejects with worker realm's SyntaxError
    let mut rt_dyn = setup_runtime("<html><body></body></html>");
    rt_dyn.set_url(&base_url);
    rt_dyn
        .evaluate(
            r#"(() => {
                globalThis.__dynRes = null;
                const w = new Worker('/worker-dyn.js', { type: 'module' });
                w.onmessage = e => { globalThis.__dynRes = e.data; };
            })()"#,
        )
        .unwrap();
    rt_dyn.run_event_loop_until_idle(3000).await;
    assert_eq!(
        rt_dyn.evaluate("globalThis.__dynRes").unwrap(),
        serde_json::json!({
            "val": 777,
            "r2": { "isSyntax": true, "name": "SyntaxError" },
        })
    );
}

#[tokio::test]
async fn frame_ancestors_reports_and_sri_base64_polish() {
    let _net_guard = AllowPrivateNetGuard::acquire();

    // 1. SRI malformed base64 skip + CORS gate metadata helper
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    let body = b"console.log(1);";
    let good_hash = format!(
        "sha256-{}",
        STANDARD.encode(crate::ops::crypto_boring::sha256(body))
    );
    assert!(verify_subresource_integrity(
        body,
        &format!("sha256-!!!invalid!!! {good_hash}")
    ));
    assert!(!has_valid_sri_metadata("sha256-!!!invalid!!! sha256-"));
    assert!(has_valid_sri_metadata(&good_hash));

    // 2. Enforced & report-only `frame-ancestors` report delivery (cookie-less, empty referrer)
    let (port, recorded) = spawn_test_server(|path| {
        if path == "/report-enforced" || path == "/report-ro" {
            return (
                200,
                vec![("Content-Type", "text/plain".into())],
                "ok".into(),
            );
        }
        (404, vec![], "not found".into())
    });
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.expose_ops_for_test();
    rt.set_url(&format!("http://127.0.0.1:{port}/parent.html"));
    rt.evaluate(&format!(
        r#"(() => {{
            const frameUrl = 'http://127.0.0.1:{port}/framed.html';
            const anc = ['http://127.0.0.1:{port}'];
            _OPS.op_csp_report_frame_ancestors(
                frameUrl,
                "frame-ancestors 'none'; report-uri /report-ro",
                '',
                '',
                200,
                anc
            );
            const ok = _OPS.op_csp_allows_framing(
                "frame-ancestors 'none'; report-uri /report-enforced",
                '',
                frameUrl,
                anc
            );
            return ok;
        }})()"#
    ))
    .unwrap();
    // Allow spawned tokio report POSTs to arrive on localhost.
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    let reqs = recorded.lock().unwrap();
    let ro = reqs.iter().find(|r| r.path == "/report-ro");
    let enf = reqs.iter().find(|r| r.path == "/report-enforced");
    assert!(ro.is_some(), "report-only frame-ancestors report missing");
    assert!(enf.is_some(), "enforced frame-ancestors report missing");
    for r in [ro.unwrap(), enf.unwrap()] {
        assert!(!r.headers.to_ascii_lowercase().contains("\ncookie:"));
        let v: serde_json::Value = serde_json::from_str(&r.body).unwrap();
        assert_eq!(v["csp-report"]["referrer"], "");
        assert_eq!(v["csp-report"]["effective-directive"], "frame-ancestors");
    }
}

#[tokio::test]
async fn worker_tt_spv_dispatch_and_reporting_observer() {
    let _net_guard = AllowPrivateNetGuard::acquire();
    let (port, _) = spawn_test_server(|path| {
        if path == "/tt-worker.js" {
            return (
                200,
                vec![
                    ("Content-Type", "application/javascript".into()),
                    (
                        "Content-Security-Policy",
                        "require-trusted-types-for 'script'; connect-src 'none'".into(),
                    ),
                ],
                r#"const seen = [];
                const hasSpv = typeof SecurityPolicyViolationEvent === 'function';
                const hasRo = typeof ReportingObserver === 'function';
                self.addEventListener('securitypolicyviolation', e => {
                    seen.push({ dir: e.effectiveDirective, sample: e.sample });
                    if (e.effectiveDirective === 'connect-src') {
                        postMessage({ hasSpv, hasRo, seen });
                    }
                });
                try { eval('worker_eval_payload'); } catch (_) {}
                try { new WebSocket('ws://127.0.0.1/blank'); } catch (_) {}"#
                    .into(),
            );
        }
        (404, vec![], "not found".into())
    });

    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url(&format!("http://127.0.0.1:{port}/index.html"));
    rt.evaluate(
        r#"(() => {
            globalThis.__wTt = null;
            const w = new Worker('/tt-worker.js');
            w.onmessage = e => { globalThis.__wTt = e.data; };
        })()"#,
    )
    .unwrap();
    rt.run_event_loop_until_idle(3000).await;
    let res = rt.evaluate("globalThis.__wTt").unwrap();
    assert_eq!(res["hasSpv"], true);
    assert_eq!(res["hasRo"], true);
    let seen = res["seen"].as_array().unwrap();
    assert_eq!(
        seen.len(),
        2,
        "expected TT SPV before connect-src sentinel: {res}"
    );
    assert_eq!(seen[0]["dir"], "require-trusted-types-for");
    assert_eq!(seen[0]["sample"], "eval|worker_eval_payload");
    assert_eq!(seen[1]["dir"], "connect-src");
}

#[test]
fn phase10c_tt_sinks_attr_value_doc_write_meta_csp_and_window_brand() {
    let mut rt = setup_csp_runtime(
        "<html><head></head><body><div id='d'></div><iframe id='f'></iframe></body></html>",
        "https://app.example/page.html",
        &["require-trusted-types-for 'script'"],
        &[],
        "",
        "",
    );
    super::common::expose_priv_hooks(
        &mut rt,
        &[("__diting_checkElementCsp", b"diting#g:checkElementCsp")],
    );
    let out = rt
        .evaluate(
            r#"(() => {
                // 1. Window.trustedTypes getter brand check + isolated iframe factory
                const g = Object.getOwnPropertyDescriptor(window, 'trustedTypes').get;
                let badReceiverThrew = false;
                try { g.call({}); } catch (e) { badReceiverThrew = e instanceof TypeError; }
                const ifr = document.getElementById('f');
                const iframeTtDistinct = ifr.contentWindow.trustedTypes !== window.trustedTypes;

                // 2. Attr.value stringifies TrustedScript and consults defaultPolicy
                let dpSinks = [];
                const p = trustedTypes.createPolicy('p1', {
                    createHTML: s => s,
                    createScript: s => s,
                });
                trustedTypes.createPolicy('default', {
                    createHTML: (s, _, sink) => { dpSinks.push(sink); return s; },
                    createScript: (s, _, sink) => { dpSinks.push(sink); return s; },
                });
                const d = document.getElementById('d');
                d.setAttribute('onclick', p.createScript('1'));
                const attr = d.getAttributeNode('onclick');
                attr.value = p.createScript('2');

                // 3. setAttributeNS ignores uppercase localName
                let upperThrew = false;
                try { ifr.setAttributeNS(null, 'SRCDOC', 'plain'); } catch (_) { upperThrew = true; }

                // 4. Document.write stream reset after document.body.innerText = ''
                document.body.innerText = '';
                document.write(p.createHTML('abc'));
                const w1 = document.body.innerText;
                document.body.innerText = '';
                document.write(p.createHTML('def'), p.createHTML('ghi'));
                const w2 = document.body.innerText;

                // 5. outerHTML on documentElement preserves NoModificationAllowedError
                let outerErr = '';
                try { document.documentElement.outerHTML = p.createHTML('<p>x</p>'); }
                catch (e) { outerErr = e.name || ''; }

                // 6. HTMLElement.prototype.innerText drops trust without throwing + script.setHTML no-op (WHATWG HTML PR #12753)
                const sc = document.createElement('script');
                let innerTextDirectThrew = false;
                try {
                    Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'innerText').set.call(sc, '1+1');
                } catch (_) { innerTextDirectThrew = true; }
                let setHtmlText = '';
                if (typeof sc.setHTML === 'function') {
                    sc.setHTML('alert(1)');
                    setHtmlText = sc.text;
                }

                // 7. Dynamic <meta> CSP inserted into document.head
                const meta = document.createElement('meta');
                meta.httpEquiv = 'Content-Security-Policy';
                meta.content = "img-src 'none'";
                document.head.appendChild(meta);
                const imgBlocked = !globalThis.__diting_checkElementCsp('img', 'https://app.example/a.png');

                return {
                    badReceiverThrew,
                    iframeTtDistinct,
                    dpSinks,
                    upperThrew,
                    w1,
                    w2,
                    outerErr,
                    innerTextDirectThrew,
                    setHtmlText,
                    imgBlocked,
                };
            })()"#,
        )
        .unwrap();
    assert_eq!(out["badReceiverThrew"], true);
    assert_eq!(out["iframeTtDistinct"], true);
    assert_eq!(out["dpSinks"], serde_json::json!(["Element onclick"]));
    assert_eq!(out["upperThrew"], false);
    assert_eq!(out["w1"], "abc");
    assert_eq!(out["w2"], "defghi");
    assert_eq!(out["outerErr"], "NoModificationAllowedError");
    assert_eq!(out["innerTextDirectThrew"], false);
    assert_eq!(out["setHtmlText"], "1+1");
    assert_eq!(out["imgBlocked"], true);
}

#[test]
fn phase10c_csp3_trailing_dot_source_file_query_and_blob_self() {
    use crate::security::{CspPolicyList, ViolationCtx};
    use url::Url;

    // 1. Trailing dot host-source
    let mut csp = CspPolicyList::default();
    csp.add_header_value("connect-src https://example.test.:8443");
    let doc = Url::parse("https://example.test:8443/").unwrap();
    let target = Url::parse("https://example.test.:8443/api").unwrap();
    assert!(csp.allows_connect(Some(&doc), &target));

    // 2. sourceFile strips ?query and clears invalid URLs
    let mut sf_csp = CspPolicyList::default();
    sf_csp.add_header_value("require-trusted-types-for 'script'");
    let ctx_q = ViolationCtx {
        doc_url: Some(&doc),
        doc_uri: doc.as_str(),
        referrer: "",
        source_file: "https://dummy.test/app.js?secret=1#frag",
        line: 3,
        col: 4,
    };
    sf_csp.record_tt_sink_violation(ctx_q, "eval", "x");
    let ctx_bad = ViolationCtx {
        doc_url: Some(&doc),
        doc_uri: doc.as_str(),
        referrer: "",
        source_file: "relative.js",
        line: 1,
        col: 1,
    };
    sf_csp.record_tt_sink_violation(ctx_bad, "eval", "y");
    let vs = sf_csp.take_violations();
    assert_eq!(vs[0].source_file, "https://dummy.test/app.js");
    assert_eq!(vs[1].source_file, "");

    // 3. Cross-origin frame-src strips blockedURI to origin
    let mut f_csp = CspPolicyList::default();
    f_csp.add_header_value("frame-src 'self'");
    let xo = Url::parse("https://other.test:8443/secret/path?x=1").unwrap();
    assert!(!f_csp.check_url_and_record(
        ViolationCtx::simple(Some(&doc), doc.as_str(), ""),
        "frame",
        &xo,
        None,
        false,
    ));
    let fvs = f_csp.take_violations();
    assert_eq!(fvs[0].blocked_uri, "https://other.test:8443");

    // 4. `blob:` worker `'self'` unwrapping + `violated_directive == effective_directive`
    let mut b_csp = CspPolicyList::default();
    b_csp.add_header_value("script-src 'self'");
    let blob_doc = Url::parse("blob:https://example.test:8443/uuid-1234").unwrap();
    let same_target = Url::parse("https://example.test:8443/ok.js").unwrap();
    let cross_target = Url::parse("https://evil.test/bad.js").unwrap();
    assert!(
        b_csp
            .check_policy_violations(Some(&blob_doc), "script-elem", &same_target)
            .is_empty()
    );
    let bvs = b_csp.check_policy_violations(Some(&blob_doc), "script-elem", &cross_target);
    assert_eq!(bvs.len(), 1);
    assert_eq!(bvs[0].effective_directive, "script-src-elem");
    assert_eq!(bvs[0].violated_directive, "script-src-elem");
}

#[test]
fn phase11c_csp3_prefetch_url_eval_hashes_subsumption_and_sri_policy() {
    use crate::security::{CspPolicyList, HashAlgo, ViolationCtx, sri_extra, subsumption};
    use base64::Engine as _;
    use base64::engine::general_purpose::{STANDARD, URL_SAFE};
    use url::Url;

    let doc = Url::parse("https://app.example/page.html").unwrap();
    let other = Url::parse("https://cdn.example/asset.xml").unwrap();
    let script_u = Url::parse("https://app.example/app.js").unwrap();

    // 1. Prefetch CSP3: allowed if no `default-src` or if ANY fetch directive allows;
    //    `prefetch-src` is ignored.
    let mut pf_no_def = CspPolicyList::default();
    pf_no_def.add_header_value("script-src 'none'");
    assert!(
        pf_no_def
            .check_prefetch_and_record(ViolationCtx::simple(Some(&doc), doc.as_str(), ""), &other)
    );

    let mut pf_any = CspPolicyList::default();
    pf_any.add_header_value("default-src 'none'; img-src https://cdn.example");
    assert!(
        pf_any
            .check_prefetch_and_record(ViolationCtx::simple(Some(&doc), doc.as_str(), ""), &other)
    );

    let mut pf_blk = CspPolicyList::default();
    pf_blk.add_header_value("default-src 'none'; prefetch-src https://cdn.example");
    assert!(
        !pf_blk
            .check_prefetch_and_record(ViolationCtx::simple(Some(&doc), doc.as_str(), ""), &other)
    );

    // 2. CSP3 `url-sha256` allow/block + `url_hash` & `eval_hash` on queued violations
    let url_b64url = URL_SAFE.encode(HashAlgo::Sha256.digest(script_u.as_str().as_bytes()));
    let url_b64std = STANDARD.encode(HashAlgo::Sha256.digest(script_u.as_str().as_bytes()));
    let mut uh_csp = CspPolicyList::default();
    uh_csp.add_header_value(&format!("script-src 'url-sha256-{url_b64url}'"));
    assert!(uh_csp.check_url_and_record(
        ViolationCtx::simple(Some(&doc), doc.as_str(), ""),
        "script",
        &script_u,
        None,
        false
    ));
    let blocked_u = Url::parse("https://evil.example/x.js").unwrap();
    let blocked_std = STANDARD.encode(HashAlgo::Sha256.digest(blocked_u.as_str().as_bytes()));
    assert!(!uh_csp.check_url_and_record(
        ViolationCtx::simple(Some(&doc), doc.as_str(), ""),
        "script",
        &blocked_u,
        None,
        false
    ));
    assert!(!uh_csp.check_eval_and_record(
        ViolationCtx::simple(Some(&doc), doc.as_str(), ""),
        false,
        false,
        "alert(1)"
    ));
    let vs = uh_csp.take_violations();
    assert_eq!(vs.len(), 2);
    assert_eq!(vs[0].url_hash, format!("url-sha256-{blocked_std}"));
    assert_eq!(vs[0].eval_hash, "");
    assert_eq!(vs[1].url_hash, "");
    assert_eq!(
        vs[1].eval_hash,
        format!(
            "eval-sha256-{}",
            STANDARD.encode(HashAlgo::Sha256.digest(b"alert(1)"))
        )
    );
    assert!(!url_b64std.is_empty());

    // 3. CSP3 `'strict-dynamic'` permits dynamically inserted inline scripts (`script-dynamic-inline`)
    let mut sd_csp = CspPolicyList::default();
    sd_csp.add_header_value("script-src 'nonce-abc' 'strict-dynamic'");
    assert!(!sd_csp.check_inline_and_record(
        ViolationCtx::simple(Some(&doc), doc.as_str(), ""),
        "script",
        "1+1",
        None
    ));
    assert!(sd_csp.check_inline_and_record(
        ViolationCtx::simple(Some(&doc), doc.as_str(), ""),
        "script-dynamic-inline",
        "1+1",
        None
    ));

    // 4. Embedded Enforcement subsumption + `Allow-CSP-From`
    let req = subsumption::validate_required_csp("script-src 'self'").unwrap();
    assert_eq!(req, "script-src 'self'");
    assert!(subsumption::validate_required_csp("report-uri /r").is_none());
    let allow_json = serde_json::json!({
        "requiredCsp": "script-src 'self'",
        "returnedCsp": "script-src 'none'",
        "allowCspFrom": "",
        "embedderOrigin": "https://app.example",
        "targetUrl": "https://other.example/frame.html"
    })
    .to_string();
    assert_eq!(
        subsumption::eval_embedded_enforcement_json(&allow_json),
        "ALLOW"
    );
    let block_json = serde_json::json!({
        "requiredCsp": "script-src 'self'",
        "returnedCsp": "script-src *",
        "allowCspFrom": "",
        "embedderOrigin": "https://app.example",
        "targetUrl": "https://other.example/frame.html"
    })
    .to_string();
    assert_eq!(
        subsumption::eval_embedded_enforcement_json(&block_json),
        "BLOCK"
    );
    let enforce_json = serde_json::json!({
        "requiredCsp": "script-src 'self'",
        "returnedCsp": "",
        "allowCspFrom": "https://app.example",
        "embedderOrigin": "https://app.example",
        "targetUrl": "https://other.example/frame.html"
    })
    .to_string();
    assert_eq!(
        subsumption::eval_embedded_enforcement_json(&enforce_json),
        "ENFORCE_REQUIRED"
    );

    // 5. `Integrity-Policy` & RFC 9421 `Accept-Signature`
    let (blocked, enf_eps, _, enf_v, _) = sri_extra::evaluate_integrity_policies(
        "blocked-destinations=(script), endpoints=(ep1)",
        "",
        "script",
        "https://cdn.example/a.js",
        true,
        false,
    );
    assert!(blocked);
    assert!(enf_v);
    assert_eq!(enf_eps, vec!["ep1".to_string()]);
    let asig = sri_extra::build_accept_signature_header(
        "ed25519-JrQLj5P/89iXES9+vFgrIy29clF9CC/oPPsw3c5D0bs=",
    );
    assert!(asig.contains("unencoded-digest"));
    assert!(asig.contains("JrQLj5P/89iXES9+vFgrIy29clF9CC/oPPsw3c5D0bs="));
}

#[tokio::test]
async fn track_a1_policy_container_iframe_meta_timer_js_url_and_filesystem() {
    // 1. Iframe initial about:blank Policy Container inheritance, dynamic <meta>
    //    local isolation, iframe setTimeout CSP enforcement, and multiline javascript: URLs.
    let mut rt = setup_csp_runtime(
        "<html><head></head><body><iframe id='f'></iframe></body></html>",
        "https://app.example/index.html",
        &["img-src 'none'; script-src 'unsafe-inline' 'self'"],
        &[],
        "",
        "",
    );
    rt.evaluate(
        r#"(() => {
            globalThis.__a1 = {
                topSpv: 0,
                iframeSpv: [],
                timerRan: false,
                jsUrlRan: false,
                fsUrl: '',
            };
            window.addEventListener('securitypolicyviolation', () => { globalThis.__a1.topSpv++; });
            const f = document.getElementById('f');
            const idoc = f.contentDocument;
            const iwin = f.contentWindow;
            iwin.addEventListener('securitypolicyviolation', e => {
                globalThis.__a1.iframeSpv.push(e.effectiveDirective);
            });
            // Inherited img-src 'none' on initial about:blank (must not leak to top window)
            const img = idoc.createElement('img');
            img.src = 'https://app.example/blocked.png';
            idoc.body.appendChild(img);

            // Dynamic <meta> CSP inside iframe <head> blocks iframe setTimeout locally
            const meta = idoc.createElement('meta');
            meta.setAttribute('http-equiv', 'Content-Security-Policy');
            meta.setAttribute('content', "script-src 'self'");
            idoc.head.appendChild(meta);
            iwin.setTimeout('top.__a1.timerRan = true;', 0);

            // Multiline javascript: URL (WHATWG URL strips literal \n/\r/\t before eval)
            const a = document.createElement('a');
            a.setAttribute('href', 'javascript:"ok\n"; globalThis.__a1.jsUrlRan = true; void 0');
            document.body.appendChild(a);
            a.click();

            // In-memory webkitRequestFileSystem produces filesystem: URL
            window.webkitRequestFileSystem(0, 1024, fs => {
                fs.root.getFile('hello.js', { create: true }, entry => {
                    globalThis.__a1.fsUrl = entry.toURL();
                });
            });
        })()"#,
    )
    .unwrap();
    rt.run_event_loop_until_idle(800).await;
    let out = rt.evaluate("globalThis.__a1").unwrap();
    assert_eq!(
        out["topSpv"], 0,
        "iframe CSP violations must not leak: {out}"
    );
    assert_eq!(
        out["timerRan"], false,
        "iframe setTimeout must honor iframe CSP: {out}"
    );
    assert_eq!(
        out["jsUrlRan"], true,
        "multiline javascript: URL must strip ASCII newlines: {out}"
    );
    let spvs: Vec<&str> = out["iframeSpv"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        spvs.contains(&"img-src"),
        "expected inherited img-src SPV inside iframe: {out}"
    );
    assert!(
        spvs.contains(&"script-src"),
        "expected dynamic meta script-src SPV for iframe setTimeout: {out}"
    );
    assert!(
        out["fsUrl"]
            .as_str()
            .is_some_and(|u| u.starts_with("filesystem:https://app.example/temporary/")),
        "expected real filesystem: URL: {out}"
    );
}

#[tokio::test]
async fn track_a1_tainted_script_doc_write_and_worker_sw_surface() {
    // 1. Tainted <script> closed via document.write must still run Trusted Types check.
    let mut rt = setup_csp_runtime(
        "<html><head></head><body></body></html>",
        "https://app.example/tt-slot.html",
        &["require-trusted-types-for 'script'"],
        &[],
        "",
        "",
    );
    let out = rt
        .evaluate(
            r#"(() => {
                let sinks = [];
                trustedTypes.createPolicy('default', {
                    createHTML: s => s,
                    createScript: (s, _, sink) => { sinks.push(sink); return s; },
                });
                const p = trustedTypes.createPolicy('p', { createHTML: s => s });
                document.write(p.createHTML('<script id="s1">'));
                const s1 = document.getElementById('s1');
                if (s1) s1.appendChild(document.createTextNode('globalThis.__taintedRan = 1;'));
                document.write(p.createHTML('</scr' + 'ipt>'));
                return { sinks, ran: !!globalThis.__taintedRan };
            })()"#,
        )
        .unwrap();
    let sinks: Vec<&str> = out["sinks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        sinks.iter().any(|s| s.contains("HTMLScriptElement")),
        "expected HTMLScriptElement TT sink check on tainted document.write script: {out}"
    );

    // 2. ServiceWorker TT enforcement (Function + importScripts) & Worker navigator.serviceWorker
    let _net_guard = AllowPrivateNetGuard::acquire();
    let (port, _) = spawn_test_server(|path| {
        match path {
        "/sw.js" => (
            200,
            vec![
                ("Content-Type", "application/javascript".into()),
                (
                    "Content-Security-Policy",
                    "require-trusted-types-for 'script'".into(),
                ),
            ],
            r#"let fnBlocked = false;
            let impBlocked = false;
            try { Function('return 1'); } catch (e) { fnBlocked = e instanceof EvalError; }
            try { importScripts('/dep.js'); } catch (e) { impBlocked = e instanceof TypeError; }
            self.__swRes = { fnBlocked, impBlocked };
            self.addEventListener('message', (e) => {
                if (e.source && e.source.postMessage) {
                    e.source.postMessage(self.__swRes);
                }
            });"#
                .into(),
        ),
        "/w.js" => (
            200,
            vec![("Content-Type", "application/javascript".into())],
            "postMessage({ hasSw: typeof navigator.serviceWorker === 'object' && typeof navigator.serviceWorker.register === 'function' });"
                .into(),
        ),
        _ => (404, vec![], "not found".into()),
    }
    });
    let mut rt2 = setup_runtime("<html><body></body></html>");
    rt2.set_url(&format!("http://127.0.0.1:{port}/index.html"));
    rt2.evaluate(
        r#"(() => {
            globalThis.__a1w = null;
            globalThis.__swTt = null;
            const w = new Worker('/w.js');
            w.onmessage = e => { globalThis.__a1w = e.data; };
            navigator.serviceWorker.addEventListener('message', (e) => {
                globalThis.__swTt = e.data;
            });
            navigator.serviceWorker.register('/sw.js').then((reg) => {
                const sw = reg.active || reg.installing || reg.waiting;
                if (sw) sw.postMessage('check');
            });
        })()"#,
    )
    .unwrap();
    rt2.run_event_loop_until_idle(2000).await;
    let wres = rt2.evaluate("globalThis.__a1w").unwrap();
    assert_eq!(
        wres["hasSw"], true,
        "Worker must expose navigator.serviceWorker: {wres}"
    );
    let sw_tt = rt2.evaluate("globalThis.__swTt").unwrap();
    assert_eq!(
        sw_tt["fnBlocked"], true,
        "ServiceWorker require-trusted-types-for 'script' must block Function(): {sw_tt}"
    );
    assert_eq!(
        sw_tt["impBlocked"], true,
        "ServiceWorker require-trusted-types-for 'script' must block importScripts(): {sw_tt}"
    );
}

#[tokio::test]
async fn csp_blocked_img_onerror_fallback_terminates_without_fork_bomb() {
    let html = r#"<!doctype html><html><body>
        <img id="loop-src" src="https://blocked.test/a.jpg"
             onerror="window.__srcErrs = (window.__srcErrs || 0) + 1; this.src = 'https://blocked.test/fallback.jpg';">
        <img id="loop-attr" src="https://blocked.test/b.jpg"
             onerror="window.__attrErrs = (window.__attrErrs || 0) + 1; this.setAttribute('src', 'https://blocked.test/fallback-attr.jpg');">
        <img id="loop-dyn" src="https://blocked.test/c.jpg"
             onerror="window.__dynErrs = (window.__dynErrs || 0) + 1; this.src = 'https://blocked.test/dyn-' + window.__dynErrs + '.jpg';">
        <img id="ok-data" src="https://blocked.test/d.jpg"
             onerror="window.__dataErrs = (window.__dataErrs || 0) + 1; this.src = 'data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7';"
             onload="window.__dataLoaded = true;">
    </body></html>"#;
    let mut rt = setup_csp_runtime(
        html,
        "https://app.example/page.html",
        &["img-src data:; script-src 'unsafe-inline'"],
        &[],
        "",
        "",
    );
    rt.boot_parser_subresources(false);
    rt.evaluate(
        r#"(() => {
            const img = document.createElement('img');
            img.onerror = function() {
                window.__jsErrs = (window.__jsErrs || 0) + 1;
                this.src = 'https://blocked.test/js-fallback.jpg';
            };
            document.body.appendChild(img);
            img.src = 'https://blocked.test/js-initial.jpg';
        })()"#,
    )
    .unwrap();
    rt.run_event_loop_until_idle(2000).await;
    let res = rt
        .evaluate(
            "({ srcErrs: window.__srcErrs || 0, attrErrs: window.__attrErrs || 0, dynErrs: window.__dynErrs || 0, jsErrs: window.__jsErrs || 0, dataErrs: window.__dataErrs || 0, dataLoaded: !!window.__dataLoaded })",
        )
        .unwrap();
    // Initial blocked src fires error #1, blocked fallback fires error #2, then
    // repeating the same blocked fallback inside `onerror` breaks the cycle.
    assert!(
        (1..=2).contains(&res["srcErrs"].as_u64().unwrap_or(99)),
        "expected bounded error count for img.src fallback loop: {res}"
    );
    assert!(
        (1..=2).contains(&res["attrErrs"].as_u64().unwrap_or(99)),
        "expected bounded error count for setAttribute('src') fallback loop: {res}"
    );
    assert!(
        (2..=6).contains(&res["dynErrs"].as_u64().unwrap_or(99)),
        "expected bounded error count for dynamic blocked fallback loop: {res}"
    );
    assert!(
        (1..=2).contains(&res["jsErrs"].as_u64().unwrap_or(99)),
        "expected bounded error count for JS-assigned img.src fallback loop: {res}"
    );
    assert_eq!(
        res["dataErrs"], 1,
        "initial blocked img should fire error once before loading data: fallback: {res}"
    );
    assert_eq!(
        res["dataLoaded"], true,
        "allowed data: URI fallback set inside onerror must still load: {res}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn battlefront3c_fetch_empty_formdata_and_blob_mime_serialization() {
    let mut rt = setup_runtime("<!DOCTYPE html><html><body></body></html>");
    rt.set_url("https://example.test/fetch-test.html");
    rt.evaluate(
        r#"(async () => {
            try {
                const resFd = new Response(new FormData());
                const resText = await resFd.text();
                const reqFd = new Request("https://example.test/post", {
                    method: "POST",
                    body: new FormData(),
                });
                const reqText = await reqFd.text();

                const resFd2 = new Response(new FormData());
                const parsedEmptyFd = await resFd2.formData();
                let emptyFdEntries = 0;
                for (const _ of parsedEmptyFd) emptyFdEntries++;

                let undefFdRejected = false;
                try {
                    await new Response(undefined, {
                        headers: [["Content-Type", 'multipart/form-data; boundary="boundary"']],
                    }).formData();
                } catch (e) {
                    undefFdRejected = e instanceof TypeError;
                }

                const uspBlob = await new Response(new URLSearchParams({ a: "1" })).blob();
                const fd = new FormData();
                fd.append("k", "v");
                const fdRes = new Response(fd);
                const fdCt = fdRes.headers.get("content-type");
                const fdBlob = await fdRes.blob();
                const mixedBlob = await new Response("hi", {
                    headers: { "Content-Type": "Text/PLAIN ; Charset=UTF-8" },
                }).blob();
                const directBlob = new Blob(["hi"], { type: "Text/PLAIN; charset=UTF-8" });

                window.__out = {
                    resTextLen: resText.length,
                    resBodyUsed: resFd.bodyUsed,
                    reqTextLen: reqText.length,
                    reqBodyUsed: reqFd.bodyUsed,
                    emptyFdEntries,
                    undefFdRejected,
                    uspBlobType: uspBlob.type,
                    fdCt,
                    fdBlobType: fdBlob.type,
                    mixedBlobType: mixedBlob.type,
                    directBlobType: directBlob.type,
                };
            } catch (e) {
                window.__out = { err: String(e) };
            }
        })()"#,
    )
    .unwrap();
    rt.run_event_loop_until_idle(2000).await;
    let out = rt.evaluate("window.__out").unwrap();
    assert_eq!(
        out["resTextLen"], 0,
        "empty FormData Response.text(): {out}"
    );
    assert_eq!(out["resBodyUsed"], true, "Response.bodyUsed: {out}");
    assert_eq!(out["reqTextLen"], 0, "empty FormData Request.text(): {out}");
    assert_eq!(out["reqBodyUsed"], true, "Request.bodyUsed: {out}");
    assert_eq!(out["emptyFdEntries"], 0, "empty FormData round-trip: {out}");
    assert_eq!(
        out["undefFdRejected"], true,
        "undefined body with multipart header must reject with TypeError: {out}"
    );
    assert_eq!(
        out["uspBlobType"], "application/x-www-form-urlencoded;charset=UTF-8",
        "URLSearchParams Blob MIME must preserve uppercase UTF-8 and omit post-semicolon space: {out}"
    );
    let fd_ct = out["fdCt"].as_str().unwrap_or("");
    let fd_blob_type = out["fdBlobType"].as_str().unwrap_or("");
    assert!(
        fd_blob_type.starts_with("multipart/form-data;boundary="),
        "FormData Blob MIME must serialize without space after semicolon: {out}"
    );
    let boundary = fd_ct.split("boundary=").nth(1).unwrap_or("");
    assert!(
        !boundary.is_empty() && fd_blob_type.ends_with(boundary),
        "FormData Blob MIME must preserve boundary case ({fd_ct} vs {fd_blob_type})"
    );
    assert_eq!(
        out["mixedBlobType"], "text/plain;charset=UTF-8",
        "Response.blob() MIME serialization: {out}"
    );
    assert_eq!(
        out["directBlobType"], "text/plain; charset=utf-8",
        "JS new Blob() must keep ASCII-lowercased type: {out}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn battlefront3c_csp_eval_hashes_and_override_unsafe_eval() {
    use base64::Engine as _;

    let short_src = "1 + 1";
    let long_src = "/* long eval payload exceeding forty characters */ 20 + 22";
    let short_hash = base64::engine::general_purpose::STANDARD
        .encode(crate::ops::crypto_boring::sha256(short_src.as_bytes()));
    let long_hash = base64::engine::general_purpose::STANDARD
        .encode(crate::ops::crypto_boring::sha256(long_src.as_bytes()));
    let blocked_src = "2 + 2";
    let blocked_hash = base64::engine::general_purpose::STANDARD
        .encode(crate::ops::crypto_boring::sha256(blocked_src.as_bytes()));

    // Policy includes BOTH `'unsafe-eval'` and `'eval-sha256-*'`: per CSP3
    // eval-hashes proposal, presence of any valid `'eval-sha*'` overrides
    // `'unsafe-eval'`, allowing only hashed payloads.
    let policy = format!(
        "script-src 'unsafe-eval' 'unsafe-inline' 'eval-sha256-{short_hash}' 'eval-sha256-{long_hash}' 'report-sample'"
    );
    let mut rt = setup_csp_runtime(
        "<!DOCTYPE html><html><body></body></html>",
        "https://example.test/eval-hash.html",
        &[&policy],
        &[],
        "",
        "",
    );
    rt.evaluate(&format!(
        r#"(() => {{
            window.__spvs = [];
            document.addEventListener("securitypolicyviolation", (e) => {{
                window.__spvs.push({{
                    violated: e.violatedDirective,
                    effective: e.effectiveDirective,
                    blockedURI: e.blockedURI,
                    evalHash: e.evalHash,
                    sample: e.sample,
                }});
            }});
            window.__shortVal = eval({short_src:?});
            window.__longVal = eval({long_src:?});
            let blockedThrew = false;
            try {{
                eval({blocked_src:?});
            }} catch (e) {{
                blockedThrew = e instanceof EvalError;
            }}
            window.__blockedThrew = blockedThrew;
        }})()"#
    ))
    .unwrap();
    rt.run_event_loop_until_idle(1000).await;
    let out = rt
        .evaluate("({ shortVal: window.__shortVal, longVal: window.__longVal, blockedThrew: window.__blockedThrew, spvs: window.__spvs })")
        .unwrap();
    assert_eq!(out["shortVal"], 2, "hashed short eval must run: {out}");
    assert_eq!(out["longVal"], 42, "hashed long eval must run: {out}");
    assert_eq!(
        out["blockedThrew"], true,
        "unhashed eval must throw EvalError even when 'unsafe-eval' is present: {out}"
    );
    let spvs = out["spvs"].as_array().unwrap();
    assert_eq!(spvs.len(), 1, "expected 1 SPV for blocked eval: {out}");
    assert_eq!(spvs[0]["blockedURI"], "eval");
    assert_eq!(spvs[0]["effective"], "script-src");
    assert_eq!(spvs[0]["evalHash"], format!("eval-sha256-{blocked_hash}"));
    assert_eq!(spvs[0]["sample"], blocked_src);
}

#[tokio::test(flavor = "current_thread")]
async fn battlefront3c_csp_strict_dynamic_url_sandbox_img_dedup_and_redirect_hash() {
    use base64::Engine as _;

    let _guard = AllowPrivateNetGuard::acquire();

    // Second port provides a genuine cross-origin target for redirect CSP testing.
    let (xo_port, _) = spawn_test_server(|path| {
        if path.starts_with("/xo.js") {
            (
                200,
                vec![("Content-Type", "application/javascript".to_string())],
                "window.__xoRan = true;".to_string(),
            )
        } else {
            (404, vec![], "not found".to_string())
        }
    });

    let (port, _) = spawn_test_server(move |path| {
        if path.starts_with("/ok.js") {
            (
                200,
                vec![("Content-Type", "application/javascript".to_string())],
                "window.__parserRan = (window.__parserRan || 0) + 1;".to_string(),
            )
        } else if path.starts_with("/dyn.js") {
            (
                200,
                vec![("Content-Type", "application/javascript".to_string())],
                "window.__dynRan = true;".to_string(),
            )
        } else if path.starts_with("/sdu-frame.html") {
            (
                200,
                vec![
                    ("Content-Type", "text/html".to_string()),
                    (
                        "Content-Security-Policy",
                        "script-src 'strict-dynamic-url' 'self' 'unsafe-inline'".to_string(),
                    ),
                ],
                r#"<!DOCTYPE html><html><body>
                    <script src="/ok.js"></script>
                    <script>window.__inlineRan = true;</script>
                </body></html>"#
                    .to_string(),
            )
        } else if path.starts_with("/sandbox-frame.html") {
            (
                200,
                vec![
                    ("Content-Type", "text/html".to_string()),
                    ("Content-Security-Policy", "sandbox".to_string()),
                ],
                "<!DOCTYPE html><html><body><script>window.__sbRan = true;</script></body></html>"
                    .to_string(),
            )
        } else if path.starts_with("/redir-frame.html") {
            (
                200,
                vec![
                    ("Content-Type", "text/html".to_string()),
                    (
                        "Content-Security-Policy",
                        "script-src 'self' 'nonce-rtest'".to_string(),
                    ),
                ],
                r#"<!DOCTYPE html><html><body>
                    <script nonce="rtest">
                        window.__redirSpvs = [];
                        window.addEventListener("securitypolicyviolation", (e) => {
                            window.__redirSpvs.push({
                                dir: e.effectiveDirective,
                                urlHash: e.urlHash,
                                blockedURI: e.blockedURI,
                            });
                        });
                    </script>
                    <script src="/redir-to-xo.js"></script>
                </body></html>"#
                    .to_string(),
            )
        } else if path.starts_with("/redir-to-xo.js") {
            (
                302,
                vec![("Location", format!("http://127.0.0.1:{xo_port}/xo.js"))],
                String::new(),
            )
        } else {
            (
                200,
                vec![("Content-Type", "text/html".to_string())],
                "<!DOCTYPE html><html><body>ok</body></html>".to_string(),
            )
        }
    });

    // 1. Parser-inserted <iframe src="/sandbox-frame.html"> on a parent page with NO CSP!
    let mut rt_sb = setup_runtime(&format!(
        r#"<!DOCTYPE html><html><body>
            <iframe id="sb" src="http://127.0.0.1:{port}/sandbox-frame.html"></iframe>
            <iframe id="sdu" src="http://127.0.0.1:{port}/sdu-frame.html"></iframe>
            <iframe id="redir" src="http://127.0.0.1:{port}/redir-frame.html"></iframe>
        </body></html>"#
    ));
    rt_sb.set_url(&format!("http://127.0.0.1:{port}/parent.html"));
    rt_sb.load_iframe_srcs(false);
    rt_sb.run_event_loop_until_idle(3000).await;

    let res = rt_sb
        .evaluate(
            r#"(() => {
                const sbW = document.getElementById("sb").contentWindow;
                const sduW = document.getElementById("sdu").contentWindow;
                const redirW = document.getElementById("redir").contentWindow;
                return {
                    sbScriptRan: !!(sbW && sbW.__sbRan),
                    sduParserRan: sduW && sduW.__parserRan || 0,
                    sduInlineRan: !!(sduW && sduW.__inlineRan),
                    redirXoRan: !!(redirW && redirW.__xoRan),
                    redirSpvs: (redirW && redirW.__redirSpvs) || [],
                };
            })()"#,
        )
        .unwrap();
    assert_eq!(
        res["sbScriptRan"], false,
        "CSP: sandbox header on parser iframe must block script execution even when parent has no CSP: {res}"
    );
    assert_eq!(
        res["sduParserRan"], 1,
        "'strict-dynamic-url' must NOT ignore 'self' for parser-inserted external scripts: {res}"
    );
    assert_eq!(
        res["sduInlineRan"], false,
        "'strict-dynamic-url' must still ignore 'unsafe-inline' for inline scripts: {res}"
    );
    assert_eq!(
        res["redirXoRan"], false,
        "redirected cross-origin script in iframe must be blocked by script-src 'self': {res}"
    );
    let expected_url_hash = format!(
        "url-sha256-{}",
        base64::engine::general_purpose::STANDARD
            .encode(crate::ops::crypto_boring::sha256(b"/redir-to-xo.js"))
    );
    let redir_spvs = res["redirSpvs"].as_array().unwrap();
    assert_eq!(redir_spvs.len(), 1, "expected 1 iframe redirect SPV: {res}");
    assert_eq!(
        redir_spvs[0]["urlHash"], expected_url_hash,
        "redirect SPV must carry urlHash of raw src attribute: {res}"
    );

    // 2. Single `img.onerror` dispatch when `img.src` is blocked by combined CSP and then appended.
    let mut rt_img = setup_csp_runtime(
        r#"<!DOCTYPE html><html><head>
            <meta http-equiv="Content-Security-Policy" content="img-src 'none'">
        </head><body></body></html>"#,
        &format!("http://127.0.0.1:{port}/combine.html"),
        &[
            "script-src 'self' 'unsafe-inline'; style-src 'self'",
            "img-src 'none'",
        ],
        &[],
        "",
        "",
    );
    rt_img
        .evaluate(&format!(
            r#"(() => {{
                window.__imgErrCount = 0;
                const img = document.createElement("img");
                img.src = "http://127.0.0.1:{port}/fail.png";
                img.onerror = () => {{ window.__imgErrCount++; }};
                document.body.appendChild(img);
            }})()"#
        ))
        .unwrap();
    rt_img.boot_parser_subresources(false);
    rt_img.run_event_loop_until_idle(2000).await;
    assert_eq!(
        rt_img.evaluate("window.__imgErrCount").unwrap().as_f64(),
        Some(1.0),
        "blocked JS-created img must fire onerror exactly once (no parser-boot duplicate)"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn battlefront3c_resource_timing_initiator_url_css_script_posttask_worker() {
    use base64::Engine as _;

    let _guard = AllowPrivateNetGuard::acquire();
    let png_1x1 = base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=")
        .unwrap();
    let png_body = String::from_utf8_lossy(&png_1x1).into_owned();

    let (port, _) = spawn_test_server(move |path| {
        if path.starts_with("/nested.css") {
            (
                200,
                vec![("Content-Type", "text/css".to_string())],
                r#"@import "imported.css";
ol { list-style-image: url('bullet.png'); }"#
                    .to_string(),
            )
        } else if path.starts_with("/imported.css") || path.starts_with("/empty.css") {
            (
                200,
                vec![("Content-Type", "text/css".to_string())],
                "body{}".to_string(),
            )
        } else if path.starts_with("/bullet.png")
            || path.starts_with("/ext.png")
            || path.starts_with("/pt.png")
        {
            (
                200,
                vec![("Content-Type", "image/png".to_string())],
                png_body.clone(),
            )
        } else if path.starts_with("/ext.js") {
            (
                200,
                vec![("Content-Type", "application/javascript".to_string())],
                r#"
                const link = document.createElement("link");
                link.rel = "stylesheet";
                link.href = "/empty.css?from=ext";
                document.head.appendChild(link);

                const img = document.createElement("img");
                img.src = "/ext.png?from=ext";
                document.body.appendChild(img);

                const sc = document.createElement("script");
                sc.src = "/leaf.js?from=ext";
                document.body.appendChild(sc);

                const ifr = document.createElement("iframe");
                ifr.src = "/green.html?from=ext";
                document.body.appendChild(ifr);
                "#
                .to_string(),
            )
        } else if path.starts_with("/posttask.js") {
            (
                200,
                vec![("Content-Type", "application/javascript".to_string())],
                r#"
                function loadInTask() {
                    const img = document.createElement("img");
                    img.src = "/pt.png?from=posttask";
                    document.body.appendChild(img);
                    const sc = document.createElement("script");
                    sc.src = "/leaf.js?from=posttask";
                    document.body.appendChild(sc);
                }
                scheduler.postTask(loadInTask);
                "#
                .to_string(),
            )
        } else if path.starts_with("/worker-start.js") {
            (
                200,
                vec![("Content-Type", "application/javascript".to_string())],
                r#"
                new Worker("/w.js?label=from-js");
                window.startWorkerFromTimer = function() {
                    new Worker("/w.js?label=from-timer");
                };
                "#
                .to_string(),
            )
        } else if path.starts_with("/leaf.js") || path.starts_with("/w.js") {
            (
                200,
                vec![("Content-Type", "application/javascript".to_string())],
                "self.__ok = 1;".to_string(),
            )
        } else {
            (
                200,
                vec![("Content-Type", "text/html".to_string())],
                "<!DOCTYPE html><html><body>green</body></html>".to_string(),
            )
        }
    });

    let base = format!("http://127.0.0.1:{port}");
    let doc_url = format!("{base}/page.html");
    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><head></head><body>
            <ol><li>X</li></ol>
        </body></html>"#,
    );
    rt.set_url(&doc_url);
    rt.evaluate(&format!(
        r#"(() => {{
            const dynCss = document.createElement("link");
            dynCss.rel = "stylesheet";
            dynCss.href = "{base}/nested.css";
            document.head.appendChild(dynCss);

            for (const u of ["{base}/ext.js", "{base}/posttask.js", "{base}/worker-start.js"]) {{
                const s = document.createElement("script");
                s.src = u;
                document.body.appendChild(s);
            }}
        }})()"#
    ))
    .unwrap();
    rt.run_event_loop_until_idle(3000).await;
    // Schedule external function via document-initiated setTimeout.
    rt.evaluate(
        "if (typeof startWorkerFromTimer === 'function') setTimeout(startWorkerFromTimer, 0);",
    )
    .unwrap();
    rt.run_event_loop_until_idle(3000).await;

    let map = rt
        .evaluate(
            r#"(() => {
                const out = {};
                for (const e of performance.getEntriesByType("resource")) {
                    out[e.name] = e.initiatorUrl;
                }
                return out;
            })()"#,
        )
        .unwrap();

    let ext_js = format!("{base}/ext.js");
    let pt_js = format!("{base}/posttask.js");
    let ws_js = format!("{base}/worker-start.js");
    let nested_css = format!("{base}/nested.css");

    assert_eq!(
        map[format!("{base}/empty.css?from=ext")],
        ext_js,
        "link from ext.js: {map}"
    );
    assert_eq!(
        map[format!("{base}/ext.png?from=ext")],
        ext_js,
        "img from ext.js: {map}"
    );
    assert_eq!(
        map[format!("{base}/leaf.js?from=ext")],
        ext_js,
        "script from ext.js: {map}"
    );
    assert_eq!(
        map[format!("{base}/green.html?from=ext")],
        ext_js,
        "iframe from ext.js: {map}"
    );

    assert_eq!(
        map[format!("{base}/pt.png?from=posttask")],
        pt_js,
        "img from postTask: {map}"
    );
    assert_eq!(
        map[format!("{base}/leaf.js?from=posttask")],
        pt_js,
        "script from postTask: {map}"
    );

    assert_eq!(
        map[format!("{base}/w.js?label=from-js")],
        ws_js,
        "Worker from external script: {map}"
    );
    assert_eq!(
        map[format!("{base}/w.js?label=from-timer")],
        doc_url,
        "Worker from document setTimeout(externalFn): {map}"
    );

    assert_eq!(
        map[format!("{base}/nested.css")],
        doc_url,
        "dynamic stylesheet itself from doc: {map}"
    );
    assert_eq!(
        map[format!("{base}/imported.css")],
        nested_css,
        "@import from dynamic stylesheet: {map}"
    );
    assert_eq!(
        map[format!("{base}/bullet.png")],
        nested_css,
        "list-style-image from dynamic stylesheet: {map}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn csp_dcl_sweep_blocks_parser_object_no_url_and_inline_style_attr_with_spv() {
    // Regression guard: `run_diting_init` eagerly hooks `_OPS.op_fetch_url` before
    // `set_dom(dom)` (while `global.document` is still `null`). The `DOMContentLoaded`
    // parser CSP sweep must still run on `document` DCL to enforce `object-src`
    // (no-url `<object>` / `<embed>`) and `style-src` inline `style="..."` attributes.

    // 1. `object-src 'none'` and empty `object-src;` on URL-less `<object>` and `<embed>`.
    for (policy, tag_html, label) in [
        (
            "object-src 'none'; script-src 'self' 'unsafe-inline';",
            r#"<object type="application/x-webkit-test-netscape"></object>"#,
            "object-none",
        ),
        (
            "object-src 'none'; script-src 'self' 'unsafe-inline';",
            r#"<embed type="text/html">"#,
            "embed-none",
        ),
        (
            "object-src; script-src 'self' 'unsafe-inline';",
            r#"<object type="text/html"></object>"#,
            "object-empty",
        ),
        (
            "object-src; script-src 'self' 'unsafe-inline';",
            r#"<embed type="text/html">"#,
            "embed-empty",
        ),
    ] {
        let html = format!("<!DOCTYPE html><html><head></head><body>{tag_html}</body></html>");
        let mut rt = setup_runtime(&html);
        rt.set_url("https://example.test/object-no-url.html");
        let mut csp = CspPolicyList::default();
        csp.add_meta_content(policy);
        rt.set_csp(csp);
        rt.evaluate(
            r#"(() => {
                window.__spvs = [];
                window.addEventListener('securitypolicyviolation', (e) => {
                    window.__spvs.push({
                        violatedDirective: e.violatedDirective,
                        effectiveDirective: e.effectiveDirective,
                    });
                });
                // Synthetic DCL directly on `window` must not consume the document DCL sweep.
                window.dispatchEvent(new Event('DOMContentLoaded'));
            })()"#,
        )
        .unwrap();
        rt.dispatch_lifecycle_event(
            crate::LifecycleTarget::Document,
            "DOMContentLoaded",
            true,
            false,
        );
        rt.run_event_loop_until_idle(1000).await;
        let out = rt.evaluate("window.__spvs").unwrap();
        let arr = out.as_array().expect("spv array");
        assert_eq!(arr.len(), 1, "{label}: expected 1 SPV, got {out}");
        assert_eq!(
            arr[0]["violatedDirective"], "object-src",
            "{label}: wrong violatedDirective: {out}"
        );
    }

    // 2. `style-src 'self'` inline `style="..."` attribute blocking + SPV + CSSOM/cloneNode.
    let style_html = r#"<!DOCTYPE html><html><head></head><body>
        <div id="node1">Node 1</div>
        <div id="content" style="margin-left: 2px">Lorem ipsum</div>
        <svg id="svg" style="background: rgb(238, 130, 238)"></svg>
    </body></html>"#;
    let mut rt_style = setup_runtime(style_html);
    rt_style.set_url("https://example.test/style-attr.html");
    let mut csp_style = CspPolicyList::default();
    csp_style.add_meta_content("script-src 'self' 'unsafe-inline'; style-src 'self';");
    rt_style.set_csp(csp_style);
    let styled_nids: Vec<u32> = rt_style
        .with_dom(|dom| {
            dom.descendants(dom.document())
                .into_iter()
                .filter(|&nid| {
                    dom.get_node(nid)
                        .is_some_and(|n| n.get_attribute("style").is_some())
                })
                .map(|nid| nid.raw())
                .collect()
        })
        .unwrap_or_default();
    rt_style.init_parser_style_positions(&[], &styled_nids);
    rt_style
        .evaluate(
            r#"(() => {
                window.__spvs = [];
                window.__dclMarginLeft = null;
                document.addEventListener('securitypolicyviolation', (e) => {
                    window.__spvs.push({
                        violatedDirective: e.violatedDirective,
                        blockedURI: e.blockedURI,
                        targetId: e.target && e.target.id || '',
                    });
                });
                // Page DCL listener must observe the style already stripped by the sweep.
                document.addEventListener('DOMContentLoaded', () => {
                    const el = document.getElementById('content');
                    window.__dclMarginLeft = getComputedStyle(el).getPropertyValue('margin-left');
                });
            })()"#,
        )
        .unwrap();
    rt_style.dispatch_lifecycle_event(
        crate::LifecycleTarget::Document,
        "DOMContentLoaded",
        true,
        false,
    );
    rt_style.run_event_loop_until_idle(1000).await;
    let style_out = rt_style
        .evaluate(
            r#"(() => {
                const content = document.getElementById('content');
                const svg = document.getElementById('svg');
                const node1 = document.getElementById('node1');
                node1.style.background = 'yellow';
                const node2 = node1.cloneNode(true);
                document.body.appendChild(node2);
                const cdpWinListeners = (globalThis.__diting_cdp && globalThis.__diting_cdp.getEventListeners)
                    ? globalThis.__diting_cdp.getEventListeners(window, false).length
                    : 0;
                return {
                    spvs: window.__spvs,
                    dclMarginLeft: window.__dclMarginLeft,
                    contentAttr: content.getAttribute('style'),
                    contentMarginLeft: getComputedStyle(content).getPropertyValue('margin-left'),
                    svgAttr: svg.getAttribute('style'),
                    node2Bg: node2.style.background,
                    cdpWinListeners,
                };
            })()"#,
        )
        .unwrap();
    assert_eq!(
        style_out["contentAttr"], "",
        "blocked div style cleared: {style_out}"
    );
    assert_ne!(
        style_out["dclMarginLeft"], "2px",
        "DCL listener must not see blocked 2px margin-left: {style_out}"
    );
    assert_ne!(
        style_out["contentMarginLeft"], "2px",
        "computed margin-left must not be 2px: {style_out}"
    );
    assert_eq!(
        style_out["svgAttr"], "",
        "blocked svg style cleared: {style_out}"
    );
    assert_eq!(
        style_out["node2Bg"], "yellow",
        "CSSOM-styled cloneNode must still be allowed: {style_out}"
    );
    assert_eq!(
        style_out["cdpWinListeners"], 0,
        "internal DCL listener must not leak via CDP getEventListeners: {style_out}"
    );
    let style_spvs = style_out["spvs"].as_array().expect("style spvs");
    assert_eq!(
        style_spvs.len(),
        2,
        "expected 2 style-src-attr SPVs: {style_out}"
    );
    assert_eq!(style_spvs[0]["violatedDirective"], "style-src-attr");
    assert_eq!(style_spvs[0]["blockedURI"], "inline");
    assert_eq!(style_spvs[1]["violatedDirective"], "style-src-attr");

    // 3. `unsafe-hashes` denied cases: missing `'unsafe-hashes'` and wrong hash.
    for (policy, label) in [
        (
            "img-src *; style-src 'sha256-S0VSqEOmzmyOifPfat2sJ7ELOgkldAEbaXlvi5iMqjc=';",
            "missing-unsafe-hashes",
        ),
        (
            "img-src *; style-src 'unsafe-hashes' 'sha256-UI8QfroYhb0WX073XBuM+RTPntpjZfkyFLsMw5vQfd0=';",
            "wrong-hash",
        ),
    ] {
        let mut rt_uh = setup_runtime(
            r#"<!DOCTYPE html><html><head></head><body><img id="test" style="background: green"></body></html>"#,
        );
        rt_uh.set_url("https://example.test/unsafe-hashes.html");
        let mut csp_uh = CspPolicyList::default();
        csp_uh.add_meta_content(policy);
        rt_uh.set_csp(csp_uh);
        rt_uh
            .evaluate(
                r#"(() => {
                    window.__spvs = [];
                    window.addEventListener('securitypolicyviolation', (e) => {
                        window.__spvs.push({
                            violatedDirective: e.violatedDirective,
                            blockedURI: e.blockedURI,
                        });
                    });
                })()"#,
            )
            .unwrap();
        rt_uh.dispatch_lifecycle_event(
            crate::LifecycleTarget::Document,
            "DOMContentLoaded",
            true,
            false,
        );
        rt_uh.run_event_loop_until_idle(1000).await;
        let uh_out = rt_uh
            .evaluate("({ spvs: window.__spvs, style: document.getElementById('test').getAttribute('style') })")
            .unwrap();
        assert_eq!(
            uh_out["style"], "",
            "{label}: style attr must be cleared: {uh_out}"
        );
        let spvs = uh_out["spvs"].as_array().expect("uh spvs");
        assert_eq!(spvs.len(), 1, "{label}: expected 1 SPV: {uh_out}");
        assert_eq!(
            spvs[0]["violatedDirective"], "style-src-attr",
            "{label}: {uh_out}"
        );
        assert_eq!(spvs[0]["blockedURI"], "inline", "{label}: {uh_out}");
    }
}
