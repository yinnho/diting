//! Round 3 Wave R negative regression tests (P1 security isolation,
//! concurrency, storage durability, and realm-state hygiene).

use std::sync::Arc;

use super::common::setup_runtime;
use crate::runtime::JsRuntime;
use crate::security::CspPolicyList;
use diting_webidl::shared_worker_registry::{SharedWorkerEntry, SharedWorkerLifecycle};
use diting_webidl::worker_bridge::{SharedOriginContext, ThreadedWorkerControl};

fn setup_csp_runtime(html: &str, url: &str, enforced: &[&str]) -> JsRuntime {
    let rt = setup_runtime(html);
    rt.set_url(url);
    let mut csp = CspPolicyList::default();
    for h in enforced {
        csp.add_header_value(h);
    }
    rt.set_csp(csp);
    rt
}

fn setup_runtime_with_origin_ctx(
    html: &str,
    url: &str,
    origin_ctx: SharedOriginContext,
) -> JsRuntime {
    let rt = JsRuntime::with_base_url_proxy_and_origin_ctx(url, None, origin_ctx);
    let dom = diting_dom::parse_html(html);
    rt.set_dom(dom);
    rt.set_url(url);
    rt
}

fn pump(rt: &mut JsRuntime, ms: u64) {
    let tokio_rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    tokio_rt.block_on(async {
        let _ = rt.run_event_loop_bounded(ms).await;
    });
}

#[test]
fn p1_1_public_fetch_sw_only_and_iframe_csp_flags_cannot_bypass_csp() {
    let mut rt = setup_csp_runtime(
        "<html><body></body></html>",
        "https://app.test/",
        &["connect-src 'none'; script-src 'none'; object-src 'none'"],
    );
    let _ = rt.evaluate(
        r#"(function() {
            window.__r1 = { fetchBlocked: false, iframeScriptBlocked: true, objBlocked: false };
            // (a) `__diting_sw_only: true` on user fetch init must NOT bypass `connect-src 'none'`.
            fetch('https://evil.test/steal', { __diting_sw_only: true }).then(
                () => { window.__r1.fetchBlocked = false; },
                () => { window.__r1.fetchBlocked = true; }
            );
            // (b) Forging `_ditingRestoredIframeCsp = {}` must NOT strip inherited CSP from local iframe.
            const ifr = document.createElement('iframe');
            try { ifr._ditingRestoredIframeCsp = {}; } catch (_) {}
            ifr.setAttribute('srcdoc', '<script>parent.__r1.iframeScriptBlocked = false;</script>');
            document.body.appendChild(ifr);
            // (c) Forging `_ditingObjCspRedirectChecked = true` must NOT spoof internal private flag.
            const obj = document.createElement('object');
            try { obj._ditingObjCspRedirectChecked = true; } catch (_) {}
            document.body.appendChild(obj);
            window.__r1.ownPropSeparate = obj._ditingObjCspRedirectChecked === true;
        })()"#,
    );
    pump(&mut rt, 150);
    let out = rt.evaluate("window.__r1").expect("eval");
    assert_eq!(out["fetchBlocked"], true, "out={out}");
    assert_eq!(out["iframeScriptBlocked"], true, "out={out}");
    assert_eq!(out["ownPropSeparate"], true, "out={out}");
}

#[test]
fn p1_4_opaque_partition_ids_do_not_collide_across_isolates() {
    // Two independent JsRuntime instances sharing one BrowserContext
    // (`SharedOriginContext`) hosting sandboxed (opaque-origin) iframes must
    // not collide on BroadcastChannel partition IDs.
    let origin_ctx = SharedOriginContext::new();
    let mut rt1 = setup_runtime_with_origin_ctx(
        "<html><body></body></html>",
        "https://a.test/",
        origin_ctx.clone(),
    );
    let mut rt2 =
        setup_runtime_with_origin_ctx("<html><body></body></html>", "https://b.test/", origin_ctx);

    let _ = rt1.evaluate(
        r#"(function() {
            window.__got = [];
            const f = document.createElement('iframe');
            f.setAttribute('sandbox', 'allow-scripts');
            f.setAttribute('srcdoc', `<script>
                const bc = new BroadcastChannel('chan');
                bc.onmessage = (e) => parent.postMessage('GOT:' + e.data, '*');
            </script>`);
            window.addEventListener('message', (e) => window.__got.push(String(e.data)));
            document.body.appendChild(f);
        })()"#,
    );
    let _ = rt2.evaluate(
        r#"(function() {
            const f = document.createElement('iframe');
            f.setAttribute('sandbox', 'allow-scripts');
            f.setAttribute('srcdoc', `<script>
                const bc = new BroadcastChannel('chan');
                bc.postMessage('from-rt2');
            </script>`);
            document.body.appendChild(f);
        })()"#,
    );
    pump(&mut rt2, 100);
    pump(&mut rt1, 100);
    let got = rt1.evaluate("window.__got").expect("eval");
    assert_eq!(
        got.as_array().map(Vec::len),
        Some(0),
        "opaque sandboxed iframes across isolates must not share BroadcastChannel partition: {got}"
    );
}

#[test]
fn p1_4_and_5_shared_worker_csp_enforced_before_live_reconnect() {
    let origin_ctx = SharedOriginContext::new();
    // Pre-populate a live SharedWorker entry on the same origin/url/name.
    let key = "http://insecure.test\u{0}http://insecure.test/sw.js\u{0}shared";
    let (cmd_tx, cmd_rx) = std::sync::mpsc::sync_channel(8);
    let (_evt_tx, evt_rx) = std::sync::mpsc::channel();
    let ctrl = Arc::new(ThreadedWorkerControl {
        wid: "w_live_1".to_string(),
        terminated: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        closing: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        worker_busy: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        pending_cmds: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        pending_out_events: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        inbound_bytes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        outbound_bytes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        cmd_tx,
        evt_rx: std::sync::Mutex::new(evt_rx),
        parent_staging: std::sync::Mutex::new(std::collections::VecDeque::new()),
        worker_waker: Arc::new(|| {}),
        terminate_fn: Arc::new(|| {}),
    });
    let lifecycle = Arc::new(SharedWorkerLifecycle::new(false));
    assert!(origin_ctx.shared_workers.insert(SharedWorkerEntry {
        key: key.to_string(),
        wid: "w_live_1".to_string(),
        worker_type: "classic".to_string(),
        credentials: "same-origin".to_string(),
        extended_lifetime: false,
        ctrl,
        lifecycle,
    }));

    // Document on the same origin with `worker-src 'none'`: MUST NOT send
    // ConnectPort to the already-live SharedWorker and must dispatch `error`.
    let mut rt_blocked = setup_runtime_with_origin_ctx(
        "<html><body></body></html>",
        "http://insecure.test/",
        origin_ctx.clone(),
    );
    let mut csp = CspPolicyList::default();
    csp.add_header_value("worker-src 'none'");
    rt_blocked.set_csp(csp);

    let _ = rt_blocked
        .evaluate(
            r#"(function() {
                window.__swError = false;
                window.__swThrew = false;
                try {
                    const sw = new SharedWorker('http://insecure.test/sw.js', 'shared');
                    sw.onerror = () => { window.__swError = true; };
                } catch (e) {
                    window.__swThrew = true;
                }
            })()"#,
        )
        .expect("eval");
    pump(&mut rt_blocked, 100);
    let out = rt_blocked
        .evaluate("({ err: window.__swError, threw: window.__swThrew })")
        .expect("eval");
    assert!(
        cmd_rx.try_recv().is_err(),
        "worker-src 'none' must NOT connect a port to an existing live SharedWorker"
    );
    assert!(
        out["err"] == true || out["threw"] == true,
        "worker-src 'none' must fail SharedWorker construction via error event or throw, got: {out}"
    );
    origin_ctx.shared_workers.terminate_all();
}

#[test]
fn p1_15_iframe_syntax_and_runtime_errors_restore_incumbent_window() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://top.test/");
    let out = rt
        .evaluate(
            r#"(function() {
                const f = document.createElement('iframe');
                f.setAttribute('srcdoc', '<script>var x = (((;</script><script>throw new Error("boom");</script>');
                document.body.appendChild(f);
                let evalErr = false;
                try { f.contentWindow.eval('throw new TypeError("eval-boom")'); } catch (e) { evalErr = true; }
                let fnErr = false;
                try { new f.contentWindow.Function('a', '(((syntax'); } catch (e) { fnErr = true; }
                window.__srcIsTop = false;
                window.addEventListener('message', (e) => {
                    window.__srcIsTop = (e.source === window);
                });
                window.postMessage('ping', '*');
                return { evalErr, fnErr };
            })()"#,
        )
        .expect("eval");
    pump(&mut rt, 100);
    assert_eq!(out["evalErr"], true, "out={out}");
    assert_eq!(out["fnErr"], true, "out={out}");
    let src_is_top = rt.evaluate("window.__srcIsTop").expect("eval");
    assert_eq!(
        src_is_top, true,
        "incumbent window must restore to top window after iframe script/eval/Function errors"
    );
}
