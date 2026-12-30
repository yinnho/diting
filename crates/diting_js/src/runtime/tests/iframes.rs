//! iframe 全家：srcdoc/realm/nid 域/视口独立/teardown
use super::super::*;
use super::common::setup_runtime;

// Frame-scoped eval (Wave B1): evaluates directly inside the iframe's real
// child `v8::Context` — sees top-level `let`/`var`/`function` declared in the
// frame, gets independent ES intrinsics, and never mutates the parent global
// across an awaited promise pump.
#[tokio::test(flavor = "current_thread")]
async fn test_evaluate_frame_nid_scopes_to_iframe_and_restores() {
    let mut rt = setup_runtime(r#"<html><body><div id="main-marker"></div></body></html>"#);
    rt.evaluate(
        r#"globalThis.__probeIframe = document.createElement('iframe');
           __probeIframe.id = 'f';
           __probeIframe.setAttribute('srcdoc', '<script>let frameSecret = 41; function bump(n){ return frameSecret + n; }</script>');
           document.body.appendChild(__probeIframe);"#,
    )
    .unwrap();
    rt.resolve_promises_until(|_| false, 50).await;
    let nid = rt
        .with_dom(|dom| dom.query_selector_all("#f").unwrap()[0].index() as u32)
        .unwrap();

    // Sync path: runs inside the child v8::Context with child lexical bindings,
    // document/window/self/frames/location, and independent Object intrinsic.
    let outcome = rt
        .evaluate_remote_outcome(
            "document === parent.__probeIframe.contentDocument && self === window && frames === window && window === globalThis && location === parent.__probeIframe.contentWindow.location && bump(1) === 42 && Object !== parent.Object && typeof __probeIframe === 'undefined'",
            true,
            false,
            DEFAULT_AWAIT_BUDGET_MS,
            Some(nid),
            EvalInput::Forgiving,
        )
        .await
        .unwrap();
    assert!(
        outcome.exception.is_none(),
        "sync exc: {:?}",
        outcome.exception
    );
    assert_eq!(outcome.info.value, Some(serde_json::json!(true)));

    // Awaited path: executes inside child context without mutating parent globals.
    let outcome = rt
        .evaluate_remote_outcome(
            "Promise.resolve(document === parent.__probeIframe.contentDocument && location === parent.__probeIframe.contentWindow.location && parent.document.getElementById('main-marker') !== null)",
            true,
            true,
            DEFAULT_AWAIT_BUDGET_MS,
            Some(nid),
            EvalInput::Forgiving,
        )
        .await
        .unwrap();
    assert_eq!(outcome.info.value, Some(serde_json::json!(true)));

    // Parent realm was never mutated and no frame stash slots exist.
    let restored = rt
        .evaluate(
            "document.getElementById('main-marker') !== null && !('__diting_frame_saved' in globalThis) && !('__diting_frame_location' in globalThis)",
        )
        .unwrap();
    assert_eq!(restored, serde_json::json!(true));
}

#[tokio::test(flavor = "current_thread")]
async fn wave_b1_iframe_edge_cases_all_seven_fixes() {
    let mut rt = setup_runtime(r#"<html><body><div id="host"></div></body></html>"#);
    rt.evaluate(
        r#"(() => {
            window.__f1 = document.createElement('iframe');
            window.__f1.setAttribute('srcdoc', '<script>window.name = "inner";</script>');
            document.body.appendChild(window.__f1);

            window.__f2 = document.createElement('iframe');
            document.body.appendChild(window.__f2);

            window.__f3 = document.createElement('iframe');
            window.__f3.setAttribute('srcdoc', '<script>var errStack = (new Error("boom")).stack || "";</script>');
            document.body.appendChild(window.__f3);

            const host = document.getElementById('host');
            window.__sr = host.attachShadow({ mode: 'open' });
            window.__sr.innerHTML = '<iframe id="shf" srcdoc="<script>var x = 1;</script>"></iframe>';

            window.__sb = document.createElement('iframe');
            window.__sb.setAttribute('sandbox', 'allow-scripts');
            window.__sb.setAttribute('srcdoc', '<script>var secret = 1;</script>');
            document.body.appendChild(window.__sb);
        })()"#,
    )
    .unwrap();
    rt.resolve_promises_until(|_| false, 100).await;

    let out = rt
        .evaluate_privileged(
            r#"JSON.stringify((() => { try {
                const f1 = window.__f1;
                const f2 = window.__f2;
                const f3 = window.__f3;
                const sr = window.__sr;
                const sb = window.__sb;

                // 1. window.name bidirectional sync between child context and contentWindow
                const nameAfterChild = f1.contentWindow.name;
                f1.contentWindow.name = 'outer';
                const nameFromChild = f1.contentWindow.eval('window.name');
                const nameFromParent = f1.contentWindow.name;

                // 2. about:blank contentWindow.location = url navigates instead of shadowing with string
                f2.contentWindow.location = 'about:blank#moved';
                const locType = typeof f2.contentWindow.location;
                const locHref = f2.contentWindow.location && f2.contentWindow.location.href;

                // 3. ScriptOrigin populated on child iframe scripts
                const hasOriginInStack = f3.contentWindow.eval('errStack').includes('about:srcdoc');

                // 4. ShadowRoot innerHTML / host removal + window.close() dispose child contexts
                const shf = sr.querySelector('#shf');
                const shReady = shf && shf.contentWindow && shf.contentWindow.eval('x') === 1;
                sr.innerHTML = '';
                const shPruned = globalThis.__diting_cdp.iframeHandles(shf).win === null;

                // 5. WindowProxy defineProperty / deleteProperty / cross-origin Symbol + xo_loc traps
                const defineDefaultOk = (() => {
                    Object.defineProperty(f1.contentWindow, 'customProp', { value: 42 });
                    return f1.contentWindow.customProp === 42;
                })();
                const defineNonConfigRejected = !Reflect.defineProperty(
                    f1.contentWindow,
                    'nonConfigProp',
                    { value: 99, configurable: false },
                ) && !('nonConfigProp' in f1.contentWindow);
                const deleteDocRejected = !Reflect.deleteProperty(f1.contentWindow, 'document')
                    && !Reflect.deleteProperty(f1.contentWindow, '_url')
                    && f1.contentWindow.document !== undefined;

                // Cross-origin sandboxed iframe: Symbol access returns undefined, xo_loc traps work
                const xoWin = sb.contentWindow;
                const xoSymbolOk = xoWin[Symbol.toStringTag] === undefined
                    && Object.getOwnPropertyDescriptor(xoWin, Symbol.toStringTag) === undefined;
                const xoLoc = xoWin.location;
                const xoLocProtoNull = Object.getPrototypeOf(xoLoc) === null;
                const xoLocHasHref = ('href' in xoLoc) && ('replace' in xoLoc) && !('origin' in xoLoc);
                const xoLocKeys = Object.getOwnPropertyNames(xoLoc).sort().join(',');
                let xoLocDefThrew = false;
                try { Object.defineProperty(xoLoc, 'x', { value: 1 }); } catch (e) { xoLocDefThrew = e.name === 'SecurityError'; }

                // 6. Spec details: child bound methods not constructable, window non-writable/non-configurable, getComputedStyle 2nd arg
                let newSetTimeoutThrew = false;
                try { f1.contentWindow.eval('new setTimeout()'); } catch (e) { newSetTimeoutThrew = (e instanceof f1.contentWindow.TypeError) && e.name === 'TypeError'; }
                const winDesc = f1.contentWindow.eval('Object.getOwnPropertyDescriptor(globalThis, "window")');
                const winLocked = winDesc && winDesc.writable === false && winDesc.configurable === false;
                const gcsPseudoOk = typeof f1.contentWindow.getComputedStyle(f1.contentDocument.body, '::before') === 'object';

                // window.close() marks closed and disposes child context
                f2.contentWindow.close();
                const closedFlag = f2.contentWindow.closed === true;

                return {
                    nameAfterChild, nameFromChild, nameFromParent,
                    locType, locHref, hasOriginInStack,
                    shReady, shPruned,
                    defineDefaultOk, defineNonConfigRejected, deleteDocRejected,
                    xoSymbolOk, xoLocProtoNull, xoLocHasHref, xoLocKeys, xoLocDefThrew,
                    newSetTimeoutThrew, winLocked, gcsPseudoOk, closedFlag,
                };
            } catch (e) { return { err: String(e), stack: String(e && e.stack) }; } })())"#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(out.as_str().unwrap()).unwrap();
    assert_eq!(v["nameAfterChild"], "inner", "v={v}");
    assert_eq!(v["nameFromChild"], "outer", "v={v}");
    assert_eq!(v["nameFromParent"], "outer", "v={v}");
    assert_eq!(v["locType"], "object", "v={v}");
    assert!(
        v["locHref"].as_str().unwrap_or("").contains("#moved"),
        "expected location navigation, got v={v}"
    );
    assert_eq!(v["hasOriginInStack"], true, "v={v}");
    assert_eq!(v["shReady"], true, "v={v}");
    assert_eq!(v["shPruned"], true, "v={v}");
    assert_eq!(v["defineDefaultOk"], true, "v={v}");
    assert_eq!(v["defineNonConfigRejected"], true, "v={v}");
    assert_eq!(v["deleteDocRejected"], true, "v={v}");
    assert_eq!(v["xoSymbolOk"], true, "v={v}");
    assert_eq!(v["xoLocProtoNull"], true, "v={v}");
    assert_eq!(v["xoLocHasHref"], true, "v={v}");
    assert_eq!(v["xoLocKeys"], "href,replace", "v={v}");
    assert_eq!(v["xoLocDefThrew"], true, "v={v}");
    assert_eq!(v["newSetTimeoutThrew"], true, "v={v}");
    assert_eq!(v["winLocked"], true, "v={v}");
    assert_eq!(v["gcsPseudoOk"], true, "v={v}");
    assert_eq!(v["closedFlag"], true, "v={v}");
}

#[tokio::test(flavor = "current_thread")]
async fn test_evaluate_frame_nid_unknown_iframe_errors() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let err = rt
        .evaluate_remote_outcome(
            "1 + 1",
            true,
            false,
            DEFAULT_AWAIT_BUDGET_MS,
            Some(999_999),
            EvalInput::Forgiving,
        )
        .await
        .unwrap_err();
    assert!(err.contains("content not ready"), "got: {err}");
}

/// #255 / obscura#1197 negative evidence: tearing down a realm that
/// still holds RETAINED DETACHED iframes must not crash. Their engine
/// keeps borrowed native context annexes per frame and crashed in
/// finalizers during isolate teardown under GC stress; ours is
/// single-realm (frame windows are plain JS objects inside the main
/// isolate), so this pins the structural immunity: eval into live
/// frames, detach them while JS still references them, allocate to
/// pressure the GC, then drop the runtime — repeatedly.
/// #256 / moli#1328: script must not run in a retired frame. Chrome
/// discards a detached iframe's browsing context (its execution context
/// is gone; the XHR spec additionally gates open() on a fully-active
/// document), so frame eval into a detached iframe errors instead of
/// silently executing — in particular, no network can be initiated
/// from the retired frame.
#[tokio::test(flavor = "current_thread")]
async fn frame_eval_into_detached_iframe_is_refused_and_fires_nothing() {
    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = captured.clone();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for _ in 0..1 {
            let (mut stream, _) = match listener.accept() {
                Ok(s) => s,
                Err(_) => break,
            };
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap();
            seen.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&buf[..n]).to_string());
            let body = b"{}";
            let resp = format!(
                "HTTP/1.1 200 OK\r\naccess-control-allow-origin: *\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
            stream.flush().unwrap();
        }
    });
    let mut rt =
        setup_runtime(r#"<html><body><div id="host"><iframe id="f"></iframe></div></body></html>"#);
    let nid = rt
        .with_dom(|dom| dom.query_selector_all("#f").unwrap()[0].index() as u32)
        .unwrap();

    // Attached: the frame answers.
    let ok = rt
        .evaluate_remote_outcome(
            "1 + 1",
            true,
            false,
            DEFAULT_AWAIT_BUDGET_MS,
            Some(nid),
            EvalInput::Forgiving,
        )
        .await
        .unwrap();
    assert_eq!(ok.info.value, Some(serde_json::json!(2)));

    // Detached (element detached but still JS-reachable — the retained
    // retired-frame shape): refused, before any script runs.
    rt.evaluate("document.getElementById('host').innerHTML = '';")
        .unwrap();
    let err = rt
        .evaluate_remote_outcome(
            &format!("fetch('http://127.0.0.1:{port}/retired').then(() => 'fired')",),
            true,
            true,
            DEFAULT_AWAIT_BUDGET_MS,
            Some(nid),
            EvalInput::Forgiving,
        )
        .await
        .unwrap_err();
    assert!(err.contains("content not ready"), "got: {err}");
    assert!(
        captured.lock().unwrap().is_empty(),
        "no request may leave a retired frame"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn teardown_with_retained_detached_iframes_does_not_crash() {
    for _round in 0..8 {
        let mut rt = setup_runtime(
            r#"<html><body><div id="host">
                    <iframe></iframe><iframe></iframe><iframe></iframe>
                </div></body></html>"#,
        );
        let nids = rt
            .with_dom(|dom| {
                dom.query_selector_all("iframe")
                    .unwrap()
                    .iter()
                    .map(|e| e.index() as u32)
                    .collect::<Vec<_>>()
            })
            .unwrap();
        rt.evaluate(
            "globalThis.__kept = Array.from(document.querySelectorAll('iframe')); \
                 globalThis.__mainDoc = document; \
                 __kept.push(...Array.from({length: 5000}, (_, i) => ({ i })));",
        )
        .unwrap();
        for &nid in &nids {
            let outcome = rt
                .evaluate_remote_outcome(
                    "document !== globalThis.__mainDoc ? 'swapped' : 'same'",
                    true,
                    false,
                    DEFAULT_AWAIT_BUDGET_MS,
                    Some(nid),
                    EvalInput::Forgiving,
                )
                .await
                .unwrap();
            assert_eq!(outcome.info.value, Some(serde_json::json!("swapped")));
        }
        rt.evaluate("document.getElementById('host').innerHTML = '';")
            .unwrap();
        // The detached frames stay reachable through __kept past this
        // point — the exact "retained detached frames" shape — and the
        // next loop iteration's setup drops the runtime.
    }
}

// obscura #976: elements of a sync-created iframe document are an
// orphan Rust DOM subtree the main-document layout run never covers, so
// gBCR answered all zeros. The sub-run measures in the IFRAME'S OWN
// viewport (300x150 — the box the fabricated window publishes), so a
// body with its UA 8px margin puts the first div at (8,8), like Chrome.
#[test]
#[cfg(feature = "screenshot")]
fn test_sync_iframe_document_elements_have_layout_rects() {
    let mut rt = setup_runtime(r#"<html><body></body></html>"#);
    let out = rt
            .evaluate(
                r#"JSON.stringify((function() {
                    const f = document.createElement('iframe');
                    document.body.appendChild(f);
                    const doc = f.contentDocument;
                    doc.body.innerHTML = '<style>body{margin:8px}div{width:100px;height:20px}</style><div id=a></div><div id=b></div>';
                    const a = doc.getElementById('a');
                    const b = doc.getElementById('b');
                    const ra = a.getBoundingClientRect();
                    const rb = b.getBoundingClientRect();
                    const before = {
                        ax: ra.x, ay: ra.y, aw: ra.width, ah: ra.height, ab: ra.bottom,
                        bx: rb.x, by: rb.y,
                        rects: a.getClientRects().length,
                        ow: a.offsetWidth, oh: a.offsetHeight,
                    };
                    // A style write inside the iframe doc must re-measure.
                    a.style.width = '60px';
                    return { before: before, aw2: a.getBoundingClientRect().width };
                })())"#,
            )
            .unwrap();
    let v: serde_json::Value = serde_json::from_str(out.as_str().unwrap()).unwrap();
    let b = &v["before"];
    assert_eq!(
        b["ax"],
        serde_json::json!(8),
        "body UA margin 8px, in the iframe's own viewport"
    );
    assert_eq!(b["ay"], serde_json::json!(8));
    assert_eq!(b["aw"], serde_json::json!(100));
    assert_eq!(b["ah"], serde_json::json!(20));
    assert_eq!(b["ab"], serde_json::json!(28), "bottom = y + height");
    assert_eq!(b["bx"], serde_json::json!(8));
    assert_eq!(
        b["by"],
        serde_json::json!(28),
        "second block stacks below the first"
    );
    assert_eq!(b["rects"], serde_json::json!(1));
    assert_eq!(
        b["ow"],
        serde_json::json!(100),
        "offsetWidth rides the same sub-run"
    );
    assert_eq!(b["oh"], serde_json::json!(20));
    assert_eq!(
        v["aw2"],
        serde_json::json!(60),
        "a style write inside the iframe doc must invalidate the sub-run cache"
    );
}

// The two coordinate worlds must not bleed into each other: the iframe
// doc's own html/body span the IFRAME's 300x150 default box, while
// host-page elements keep measuring against the host viewport.
#[test]
#[cfg(feature = "screenshot")]
fn test_iframe_document_viewport_is_independent() {
    let mut rt = setup_runtime(
        r#"<html><head><style>body{margin:0}#main{width:400px;height:50px}</style></head><body><div id="main"></div></body></html>"#,
    );
    let out = rt
        .evaluate(
            r#"JSON.stringify((function() {
                    const f = document.createElement('iframe');
                    document.body.appendChild(f);
                    const doc = f.contentDocument;
                    doc.body.innerHTML = '<p>hi</p>';
                    const rRoot = doc.documentElement.getBoundingClientRect();
                    const rBody = doc.body.getBoundingClientRect();
                    doc.body.style.margin = '0';
                    const rBodyZero = doc.body.getBoundingClientRect();
                    const main = document.getElementById('main').getBoundingClientRect();
                    return {
                        rootW: rRoot.width, rootH: rRoot.height,
                        bodyW: rBody.width, bodyH: rBody.height,
                        bodyZeroW: rBodyZero.width,
                        mainW: main.width, mainH: main.height,
                    };
                })())"#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(out.as_str().unwrap()).unwrap();
    assert_eq!(
        v["rootW"],
        serde_json::json!(300),
        "iframe html spans the 300x150 default box"
    );
    // Standard mode: `<html>` height wraps its content rather than stretching
    // to the 150px viewport height (CSSOM View / WPT cssom-view).
    assert!(
        v["rootH"].as_f64().unwrap_or(0.0) > 0.0 && v["rootH"].as_f64().unwrap_or(999.0) < 150.0,
        "iframe html height tracks its content in standard mode: {v}"
    );
    assert_eq!(
        v["bodyW"],
        serde_json::json!(284),
        "iframe body lays out inside the 300px iframe width minus 16px UA margin"
    );
    assert!(
        v["bodyH"].as_f64().unwrap_or(0.0) > 0.0 && v["bodyH"].as_f64().unwrap_or(999.0) < 150.0,
        "iframe body height tracks its content, not host viewport: {v}"
    );
    assert_eq!(
        v["bodyZeroW"],
        serde_json::json!(300),
        "iframe body with margin:0 fills the 300px iframe viewport"
    );
    assert_eq!(
        v["mainW"],
        serde_json::json!(400),
        "host-page geometry unchanged"
    );
    assert_eq!(v["mainH"], serde_json::json!(50));
}

#[test]
fn test_iframe_document_event_listeners() {
    // Upstream 2e3f5d8: addEventListener/removeEventListener/dispatchEvent
    // on an iframe document used to be no-ops.
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
        .evaluate(
            r#"
            const iframe = document.createElement('iframe');
            document.body.appendChild(iframe);
            const doc = iframe.contentDocument;
            let calls = 0;
            const listener = () => calls++;
            doc.addEventListener('probe', listener);
            doc.dispatchEvent(new Event('probe'));
            const afterRegister = calls;
            doc.addEventListener('probe', listener);
            doc.addEventListener('probe', listener);
            doc.dispatchEvent(new Event('probe'));
            const afterDuplicate = calls;
            doc.removeEventListener('probe', listener);
            doc.dispatchEvent(new Event('probe'));
            const afterRemove = calls;
            doc.addEventListener('cancelme', e => e.preventDefault());
            const cancelReturn = doc.dispatchEvent(new Event('cancelme', { cancelable: true }));
            const plainReturn = doc.dispatchEvent(new Event('nolisteners'));
            return [!!doc, afterRegister, afterDuplicate, afterRemove, cancelReturn, plainReturn];
        "#,
        )
        .unwrap();
    assert_eq!(result, serde_json::json!([true, 1, 2, 2, false, true]));
}

#[tokio::test(flavor = "current_thread")]
async fn test_iframe_load_reaches_onload_and_addeventlistener() {
    // Upstream 2e3f5d8: iframe load used to call el.onload() directly,
    // bypassing addEventListener('load') listeners.
    let mut rt = setup_runtime("<html><body></body></html>");
    let script = r#"async () => {
            return await new Promise(resolve => {
                const iframe = document.createElement('iframe');
                const events = [];
                // Append first: the initial about:blank load fires inside the
                // append (Chrome), before these handlers exist.
                document.body.appendChild(iframe);
                iframe.onload = () => {
                    events.push('property');
                    Promise.resolve().then(() => resolve(events));
                };
                iframe.addEventListener('load', () => events.push('listener'));
                // Unroutable port: fetch rejects, the catch path still fires load.
                iframe.src = 'http://127.0.0.1:1/';
            });
        }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!(["property", "listener"])
    );
}

/// #121: an iframe that enters the document with its src already set as
/// an ATTRIBUTE (how React and most framework DOM writers build one)
/// must start its navigation at insertion — the IDL `iframe.src = …`
/// setter was the only load path, so the tmall sucai-selector iframe
/// sat registered (window[N]) with its document never fetched: a
/// 900x600 frame with an empty body.
#[allow(clippy::await_holding_lock)] // the env guard must span the await — that's the serialization
#[tokio::test(flavor = "current_thread")]
async fn test_iframe_with_src_attribute_loads_on_insertion() {
    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };

    let frame_body = "<html><body>frame-MARKER-42</body></html>";
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let resp = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            frame_body.len(),
            frame_body
        );
        stream.write_all(resp.as_bytes()).unwrap();
        stream.flush().unwrap();
    });

    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url(&format!("http://127.0.0.1:{}/page", port));
    let script = format!(
        r#"async () => {{
            const f = document.createElement('iframe');
            // Attribute only — never touches the src property, exactly like
            // a framework DOM writer.
            f.setAttribute('src', 'http://127.0.0.1:{port}/frame.html');
            let loaded = 'no';
            const loadDone = new Promise(resolve => {{
                const t = setTimeout(() => resolve('timeout'), 3000);
                f.addEventListener('load', () => {{
                    loaded = 'yes';
                    clearTimeout(t);
                    resolve('loaded');
                }}, {{ once: true }});
            }});
            document.body.appendChild(f);
            await loadDone;
            const doc = f.contentDocument;
            return {{
                loaded,
                bodyText: doc && doc.body ? (doc.body.textContent || '').trim() : 'no-doc',
            }};
        }}"#
    );
    let result = rt
        .call_function_on_remote(&script, None, &[], true, true)
        .await
        .unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") };

    let v = result.value.unwrap();
    assert_eq!(
        v["loaded"],
        serde_json::json!("yes"),
        "frame load event must fire: {v}"
    );
    assert_eq!(
        v["bodyText"],
        serde_json::json!("frame-MARKER-42"),
        "frame document must be fetched and parsed: {v}"
    );
}

/// #268: iframe srcdoc — the child document comes from the attribute
/// (about:srcdoc, inherits the parent's origin, wins over src), its
/// inline scripts RUN (a document load, not innerHTML), and the load
/// event fires only after the scripts finished (obscura #1265).
#[tokio::test(flavor = "current_thread")]
async fn test_iframe_srcdoc_document_scripts_and_load() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://example.com/page");
    let script = r##"async () => {
            const f = document.createElement('iframe');
            f.setAttribute('srcdoc', '<head><title>t-42</title><script>window.__srcdocRan = document.querySelector("#srcdoc-el") ? "dom-ready" : "no-dom";<\/script></head><body><div id="srcdoc-el">SRCDOC-BODY-42</div><script>self.__srcdocWinIsSelf = (self === window);<\/script></body>');
            // srcdoc present must win over src (never fetched).
            f.setAttribute('src', 'http://127.0.0.1:1/never-fetched');
            const events = [];
            f.addEventListener('load', () => events.push('load:' + (f.contentWindow.__srcdocRan || 'missed')));
            document.body.appendChild(f);
            await new Promise(r => setTimeout(r, 50));
            const doc = f.contentDocument;
            const win = f.contentWindow;
            return {
                events,
                url: doc ? doc.URL : 'no-doc',
                title: doc ? doc.title : 'no-doc',
                bodyText: doc && doc.body ? (doc.body.textContent || '').trim() : 'no-body',
                scriptRan: win ? win.__srcdocRan : 'no-win',
                winIsSelf: win ? String(win.__srcdocWinIsSelf) : 'no-win',
                docReachable: doc !== null && doc !== undefined,
                locHref: win ? win.location.href : 'no-win',
                locProtocol: win ? win.location.protocol : 'no-win',
                originInherited: win ? String(win.location.origin === location.origin) : 'no-win',
            };
        }"##;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    assert_eq!(
        v["events"],
        serde_json::json!(["load:dom-ready"]),
        "load must fire after the scripts ran: {v}"
    );
    assert_eq!(
        v["url"],
        serde_json::json!("about:srcdoc"),
        "srcdoc browsing context URL: {v}"
    );
    assert_eq!(
        v["title"],
        serde_json::json!("t-42"),
        "head content (title) must survive parsing: {v}"
    );
    // Chrome truth: textContent includes <script> bodies, so assert the
    // marker is present rather than exact equality.
    assert!(
        v["bodyText"]
            .as_str()
            .unwrap_or("")
            .contains("SRCDOC-BODY-42"),
        "srcdoc body must parse: {v}"
    );
    assert_eq!(
        v["scriptRan"],
        serde_json::json!("dom-ready"),
        "inline scripts in srcdoc must run against the frame document: {v}"
    );
    assert_eq!(
        v["winIsSelf"],
        serde_json::json!("true"),
        "self === window inside the frame: {v}"
    );
    assert_eq!(
        v["docReachable"],
        serde_json::json!(true),
        "srcdoc contentDocument is same-origin, never null: {v}"
    );
    assert_eq!(
        v["locHref"],
        serde_json::json!("about:srcdoc"),
        "frame location.href: {v}"
    );
    assert_eq!(
        v["locProtocol"],
        serde_json::json!("about:"),
        "frame location.protocol: {v}"
    );
    assert_eq!(
        v["originInherited"],
        serde_json::json!("true"),
        "about:srcdoc inherits the parent origin: {v}"
    );
}

/// #268 second path: `iframe.srcdoc = …` (IDL property, connected
/// element) navigates the frame to the inline document. `srcdoc` is a
/// NON-nullable DOMString: `= null` writes the string 'null' (measured in
/// real Chrome 145, htmlreflect-truth IFrame.srcdoc set.null; the earlier
/// "null removes the attribute" reading of it as nullable was wrong) and
/// removing the attribute is what reflects as ''.
#[tokio::test(flavor = "current_thread")]
async fn test_iframe_srcdoc_property_setter_navigates() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let script = r##"async () => {
            const f = document.createElement('iframe');
            document.body.appendChild(f);
            f.srcdoc = '<body><div id="p">P-42</div><script>window.__p = 7;<\/script></body>';
            await new Promise(r => setTimeout(r, 30));
            const first = {
                body: f.contentDocument ? (f.contentDocument.body.textContent || '').trim() : 'no-doc',
                ran: f.contentWindow ? f.contentWindow.__p : 'no-win',
                reflected: f.srcdoc.indexOf('P-42') !== -1,
            };
            f.srcdoc = null;
            const nullAttr = f.getAttribute('srcdoc');
            const nullRead = f.srcdoc;
            f.removeAttribute('srcdoc');
            return { first, nullAttr, nullRead, reflectedEmpty: f.srcdoc === '' };
        }"##;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    assert!(
        v["first"]["body"].as_str().unwrap_or("").contains("P-42"),
        "srcdoc property setter must navigate: {v}"
    );
    assert_eq!(
        v["first"]["ran"],
        serde_json::json!(7),
        "srcdoc scripts must run via the property path too: {v}"
    );
    assert_eq!(
        v["first"]["reflected"],
        serde_json::json!(true),
        "srcdoc getter reflects the attribute: {v}"
    );
    assert_eq!(
        v["nullAttr"],
        serde_json::json!("null"),
        "srcdoc = null writes the string 'null' (DOMString): {v}"
    );
    assert_eq!(
        v["nullRead"],
        serde_json::json!("null"),
        "srcdoc reads back 'null': {v}"
    );
    assert_eq!(
        v["reflectedEmpty"],
        serde_json::json!(true),
        "absent srcdoc reflects as '': {v}"
    );
}

/// #48 fourth face (2026-10-18 sweep): named access onto an iframe splits
/// by WHICH key matched — Chrome 158 truth (namedaccess probe capture):
/// the NAME path yields the nested browsing context's WindowProxy, while
/// the ID path returns the element itself, even when the frame carries
/// both attributes. window.frames === window, so frames['n'] lands on the
/// same object, and the winKeys invisibility contract holds for it too.
#[test]
fn window_named_access_iframe_yields_content_window() {
    let mut rt = setup_runtime(
        "<html><body><iframe id=\"ifr\" name=\"fr\" src=\"about:blank\"></iframe></body></html>",
    );
    let out = rt
        .evaluate(
            r#"
        (function () { try {
        const el = document.querySelector('iframe[name=fr]');
        const w = el.contentWindow;
        globalThis.__out = JSON.stringify([
            window.fr === w,
            window.ifr === el,                   // id path stays the element (Chrome 158 truth)
            window.fr === el,                    // the element itself must NOT leak through the name path
            String(window.fr).slice(0, 7) === '[object',
            window.frames !== undefined && window.frames['fr'] === window.fr,
            Object.getOwnPropertyNames(window).includes('fr'),
            Object.getOwnPropertyNames(Object.getPrototypeOf(window)).includes('fr'),
        ]);
        return globalThis.__out;
        } catch (e) { return 'ERR ' + e.name + ': ' + e.message; } })()
    "#,
        )
        .unwrap();
    let s = out.as_str().unwrap();
    assert!(
        !s.starts_with("ERR"),
        "iframe named access probe threw: {}",
        s
    );
    let v: serde_json::Value = serde_json::from_str(s).unwrap();
    assert_eq!(
        v,
        serde_json::json!([true, true, false, true, true, false, false]),
        "iframe named access: name path exposes the content window; the id path stays the element (Chrome 158 truth)"
    );
}

/// 2026-10-18 sweep follow-up (moli ba5cd6f): a browsing context only exists
/// while the iframe is connected — never-connected AND removed elements read
/// null from both contentWindow and contentDocument. The lazy synthetic
/// `_IframeWindow`/`_IframeDoc` pair used to leak for disconnected elements.
#[test]
fn disconnected_iframes_have_no_browsing_context() {
    let mut rt = setup_runtime("<html><body><p>x</p></body></html>");
    let out = rt
        .evaluate(
            r#"
        (function () { try {
        const f = document.createElement('iframe');
        const before = [f.contentWindow === null, f.contentDocument === null];
        document.body.appendChild(f);
        const connected = [!!f.contentWindow, !!f.contentDocument];
        f.remove();
        const after = [f.contentWindow === null, f.contentDocument === null];
        globalThis.__out = JSON.stringify([before, connected, after]);
        return globalThis.__out;
        } catch (e) { return 'ERR ' + e.name + ': ' + e.message; } })()
    "#,
        )
        .unwrap();
    let s = out.as_str().unwrap();
    assert!(
        !s.starts_with("ERR"),
        "disconnected iframe probe threw: {}",
        s
    );
    let v: serde_json::Value = serde_json::from_str(s).unwrap();
    assert_eq!(
        v,
        serde_json::json!([[true, true], [true, true], [true, true]]),
        "iframe browsing context exists only while connected — null before insertion and after removal"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_blank_and_shadow_iframes_fire_load() {
    // #282: an iframe with nothing to navigate to loads its initial
    // about:blank synchronously on insertion; iframes in a connected
    // host's shadow tree load too.
    let mut rt = setup_runtime("<html><body><div id=\"host\"></div></body></html>");
    let v = rt
            .evaluate(
                "(() => { const r = {};
                  const a = document.createElement('iframe'); a.onload = () => { r.before = (r.before || 0) + 1; };
                  document.body.append(a);
                  const b = document.createElement('iframe'); document.body.append(b);
                  b.addEventListener('load', () => { r.after = true; });
                  const c = document.createElement('div'); document.body.append(c);
                  c.innerHTML = '<iframe id=q></iframe>'; r.inner = !!c.firstChild.contentWindow;
                  const d = document.createElement('iframe'); d.src = 'about:blank'; d.onload = () => { r.explicit = true; };
                  document.body.append(d);
                  const box = document.createElement('div'); document.body.append(box); box.append(a);
                  const sr = host.attachShadow({ mode: 'open' });
                  const s = document.createElement('iframe'); s.srcdoc = '<p>x</p>'; s.onload = () => { globalThis.__shadowSrcdocLoaded = true; };
                  sr.append(s);
                  const t = document.createElement('iframe'); t.onload = () => { r.shadowBlank = true; }; sr.append(t);
                  return r; })()",
            )
            .unwrap();
    assert_eq!(
        v["before"], 2,
        "heard on insertion and again when moved to a new parent"
    );
    assert!(
        v["after"].is_null(),
        "listener added after the synchronous load hears nothing"
    );
    assert_eq!(
        v["explicit"], true,
        "src=about:blank is the same initial load"
    );
    assert_eq!(v["inner"], true);
    assert_eq!(
        v["shadowBlank"], true,
        "blank iframe in a shadow tree loads on insertion"
    );
    let _ = rt.run_event_loop_bounded(200).await;
    // The srcdoc frame in the shadow tree loads on a later turn.
    assert_eq!(
        rt.evaluate("globalThis.__shadowSrcdocLoaded === true")
            .unwrap(),
        true
    );
}

/// JS-PLATFORM-ARCH M3 B2c: the iframe realm legs ride the NATIVE EventTarget
/// core. The frame document IS a Document (chain → Document.prototype →
/// Node.prototype → EventTarget.prototype) and the frame window IS a Window
/// (chain → Window.prototype → EventTarget.prototype — the link the old
/// bootstrap-side setPrototypeOf never made, it died in a TDZ catch at load).
/// Frame-content propagation: an event dispatched inside the frame reaches the
/// frame's document and window listeners (the frame analog of the document →
/// window edge) and stops there — it never leaks into the host document.
#[tokio::test(flavor = "current_thread")]
async fn test_iframe_realm_dispatch_rides_native_core() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://example.com/page");
    let script = r##"async () => {
        const f = document.createElement('iframe');
        f.setAttribute('srcdoc', '<body><div id="in-frame">x</div></body>');
        document.body.appendChild(f);
        await new Promise(r => setTimeout(r, 30));
        const doc = f.contentDocument, win = f.contentWindow;
        const shape = {
            docIsDoc: doc instanceof win.Document && !(doc instanceof Document),
            docIsNode: doc instanceof win.Node && !(doc instanceof Node),
            winIsWin: win instanceof win.Window && !(win instanceof Window),
            winIsET: win instanceof win.EventTarget && !(win instanceof EventTarget),
            addIsNative: win.addEventListener === EventTarget.prototype.addEventListener
                && doc.addEventListener === EventTarget.prototype.addEventListener,
            docOldStoreGone: !Object.prototype.hasOwnProperty.call(doc, '_listeners'),
        };
        // Frame-content propagation: bubbling from an element inside the
        // frame reaches the frame doc, the frame window, frame on* handlers
        // — and does NOT reach the host document or main window.
        const order = [];
        const el = doc.getElementById('in-frame');
        el.addEventListener('tick', () => order.push('el'));
        doc.addEventListener('tick', () => order.push('doc'));
        win.addEventListener('tick', () => order.push('win'));
        doc.onclick = () => order.push('doc-onclick');
        el.dispatchEvent(new Event('tick', { bubbles: true }));
        doc.dispatchEvent(new Event('click'));
        const hostHeard = [];
        document.addEventListener('tick', () => hostHeard.push('host-doc'));
        window.addEventListener('tick', () => hostHeard.push('host-win'));
        el.dispatchEvent(new Event('tick', { bubbles: true }));
        // Dedup + remove on the frame faces (native store semantics).
        let n = 0; const bump = () => n++;
        doc.addEventListener('zz', bump); doc.addEventListener('zz', bump);
        doc.dispatchEvent(new Event('zz'));
        doc.removeEventListener('zz', bump); doc.dispatchEvent(new Event('zz'));
        return { shape, order, hostHeard, n };
    }"##;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    assert_eq!(
        v["shape"],
        serde_json::json!({
            "docIsDoc": true, "docIsNode": true, "winIsWin": true, "winIsET": true,
            "addIsNative": true, "docOldStoreGone": true,
        }),
        "frame faces must chain to the native core: {v}"
    );
    assert_eq!(
        v["order"],
        serde_json::json!(["el", "doc", "win", "doc-onclick", "el", "doc", "win"]),
        "frame propagation order (tick dispatched twice; the second run must not reach the host): {v}"
    );
    assert_eq!(
        v["hostHeard"],
        serde_json::json!([]),
        "frame events must not leak into the host document/window: {v}"
    );
    assert_eq!(
        v["n"], 1,
        "native dedup/remove semantics on the frame doc: {v}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_iframe_does_not_inherit_parent_author_globals() {
    let mut rt = setup_runtime("<html><body><div id='app'>parent</div></body></html>");
    rt.set_url("https://example.com/docs/");
    let script = r##"async () => {
        window.webpackChunk = ['parent'];
        window.customAuthorGlobal = 42;
        const f = document.createElement('iframe');
        f.setAttribute(
            'srcdoc',
            '<body><div id="app">child</div><script>(self.webpackChunk = self.webpackChunk || []).push("child");</script></body>'
        );
        document.body.appendChild(f);
        await new Promise(r => setTimeout(r, 40));
        const w = f.contentWindow;
        return {
            parentChunks: window.webpackChunk,
            childChunks: w.webpackChunk,
            leakedCustom: 'customAuthorGlobal' in w,
            hasBuiltinSetTimeout: typeof w.setTimeout === 'function',
            hasBuiltinPostMessage: typeof w.postMessage === 'function',
            hasBuiltinOnclick: 'onclick' in w,
        };
    }"##;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    assert_eq!(v["parentChunks"], serde_json::json!(["parent"]));
    assert_eq!(v["childChunks"], serde_json::json!(["child"]));
    assert_eq!(v["leakedCustom"], serde_json::json!(false));
    assert_eq!(v["hasBuiltinSetTimeout"], serde_json::json!(true));
    assert_eq!(v["hasBuiltinPostMessage"], serde_json::json!(true));
    assert_eq!(v["hasBuiltinOnclick"], serde_json::json!(true));
}

#[tokio::test(flavor = "current_thread")]
async fn test_iframe_history_isolated_from_parent() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://example.com/page#parent");
    let script = r##"async () => {
        history.replaceState({ from: 'parent' }, '', '#parent');
        const f = document.createElement('iframe');
        f.setAttribute(
            'srcdoc',
            '<body><script>history.replaceState({ from: "child" }, "", "#child-route");</script></body>'
        );
        document.body.appendChild(f);
        await new Promise(r => setTimeout(r, 40));
        return {
            parentHash: location.hash,
            parentState: history.state,
            childState: f.contentWindow.history.state,
            childDiffHistory: f.contentWindow.history !== window.history,
        };
    }"##;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    assert_eq!(v["parentHash"], serde_json::json!("#parent"));
    assert_eq!(v["parentState"], serde_json::json!({"from": "parent"}));
    assert_eq!(v["childState"], serde_json::json!({"from": "child"}));
    assert_eq!(v["childDiffHistory"], serde_json::json!(true));
}

#[tokio::test(flavor = "current_thread")]
async fn test_iframe_window_eval_survives_snapshot_restore() {
    let mut rt = setup_runtime(r#"<html><body><div id="top-only">top</div></body></html>"#);
    let script = r##"async () => {
        const f = document.createElement('iframe');
        f.setAttribute('srcdoc', '<body><div id="child-only">9yx</div></body>');
        document.body.appendChild(f);
        await new Promise(r => setTimeout(r, 40));
        const w = f.contentWindow;
        return {
            evalText: w.eval("document.getElementById('child-only').textContent"),
            evalWinEq: w.eval("window === self && top === window.parent && document.getElementById('top-only') === null"),
            nonStringPassthrough: w.eval(42),
        };
    }"##;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    assert_eq!(v["evalText"], serde_json::json!("9yx"));
    assert_eq!(v["evalWinEq"], serde_json::json!(true));
    assert_eq!(v["nonStringPassthrough"], serde_json::json!(42));
}

#[tokio::test(flavor = "current_thread")]
async fn test_nested_iframe_dynamic_append_without_mutation_observer() {
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    let script = r##"async () => {
        const errs = [];
        window.addEventListener('error', e => errs.push(e.message || String(e)));
        const f = document.createElement('iframe');
        f.setAttribute(
            'srcdoc',
            "<body><script>var g = document.createElement('iframe'); g.setAttribute('srcdoc', '<body><div id=\"leaf\">child-leaf-42</div></body>'); document.body.appendChild(g);</script></body>"
        );
        document.getElementById('slot').appendChild(f);
        await new Promise(r => setTimeout(r, 80));
        return {
            topLen: window.frames.length,
            childLen: window.frames[0].frames.length,
            leafText: window.frames[0].frames[0].document.getElementById('leaf').textContent,
        };
    }"##;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    assert_eq!(v["topLen"], serde_json::json!(1));
    assert_eq!(v["childLen"], serde_json::json!(1));
    assert_eq!(v["leafText"], serde_json::json!("child-leaf-42"));
}

#[tokio::test(flavor = "current_thread")]
async fn test_iframe_script_current_script_base_uri_and_inflight_balance() {
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    rt.set_url("https://parent.example.com/root/index.html");
    let script = r##"async () => {
        const f = document.createElement('iframe');
        f.setAttribute('srcdoc', '<p>superseded</p><script>window.__old = 1;</script>');
        document.getElementById('slot').appendChild(f);
        // Immediately supersede srcdoc to verify inflight guard never leaks.
        f.setAttribute(
            'srcdoc',
            '<head><base href="https://cdn.example.com/v2/"></head>' +
            '<body>' +
            '<script data-tag="classic-1" src=""></script>' +
            '<script data-tag="inline-1">' +
            '  window.__csTag = document.currentScript && document.currentScript.getAttribute("data-tag");' +
            '  window.__baseUri = document.baseURI;' +
            '  var a = document.createElement("a"); a.setAttribute("href", "chunk.js");' +
            '  window.__resolvedHref = a.href;' +
            '</script>' +
            '<script type="module">' +
            '  window.__modCs = document.currentScript;' +
            '</script>' +
            '</body>'
        );
        await new Promise(r => setTimeout(r, 60));
        return {
            csTag: f.contentWindow.__csTag,
            baseUri: f.contentWindow.__baseUri,
            resolvedHref: f.contentWindow.__resolvedHref,
            modCsIsNull: f.contentWindow.__modCs === null,
            afterCsIsNull: f.contentDocument.currentScript === null,
        };
    }"##;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    assert!(!rt.has_pending_iframe_loads(), "no inflight iframes left");
    assert_eq!(v["csTag"], serde_json::json!("inline-1"));
    assert_eq!(
        v["baseUri"],
        serde_json::json!("https://cdn.example.com/v2/")
    );
    assert_eq!(
        v["resolvedHref"],
        serde_json::json!("https://cdn.example.com/v2/chunk.js")
    );
    assert_eq!(v["modCsIsNull"], serde_json::json!(true));
    assert_eq!(v["afterCsIsNull"], serde_json::json!(true));
}

#[tokio::test(flavor = "current_thread")]
async fn test_iframe_cross_script_bare_globals_strict_mode_and_mutation_observer() {
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    let script = r##"async () => {
        const errs = [];
        window.addEventListener('error', e => errs.push(e.message || String(e)));
        const f = document.createElement('iframe');
        f.setAttribute(
            'srcdoc',
            '<body>' +
            '<script>' +
            '  window.ytcfg = { base: 42 };' +
            '  (function() { this.writeEmbed = function(n) { return ytcfg.base + n; }; }).call(this);' +
            '  addEventListener("frame-ping", function() { window.__pinged = (window.__pinged || 0) + 1; });' +
            '</script>' +
            '<script>' +
            '  "use strict";' +
            '  window.__strictActive = (function() { return this === undefined; })();' +
            '  window.__sum = writeEmbed(8);' +
            '  dispatchEvent(new Event("frame-ping"));' +
            '</script>' +
            '</body>'
        );
        document.getElementById('slot').appendChild(f);
        await new Promise(r => setTimeout(r, 50));

        const doc = f.contentDocument;
        const win = f.contentWindow;
        let moCount = 0;
        const mo = new MutationObserver(records => { moCount += records.length; });
        mo.observe(doc, { childList: true, subtree: true });
        const span = doc.createElement('span');
        span.textContent = 'mutated';
        doc.body.appendChild(span);
        await new Promise(r => queueMicrotask(r));

        let refErr = false;
        try {
            win.eval('undeclaredFrameSymbol_xyz');
        } catch (e) {
            refErr = e && e.name === 'ReferenceError';
        }

        return {
            errs,
            scriptCount: doc.querySelectorAll('script').length,
            strictActive: win.__strictActive,
            sum: win.__sum,
            pinged: win.__pinged,
            evalStrictSum: win.eval('"use strict"; writeEmbed(10)'),
            nonCfgGlobals: win.eval('undefined === void 0 && Number.isNaN(NaN) && Infinity > 0'),
            hostClean: typeof window.ytcfg === 'undefined' && typeof window.writeEmbed === 'undefined',
            moCount,
            refErr,
        };
    }"##;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    assert_eq!(v["errs"], serde_json::json!([]), "{v}");
    assert_eq!(v["scriptCount"], serde_json::json!(2), "{v}");
    assert_eq!(v["strictActive"], serde_json::json!(true), "{v}");
    assert_eq!(v["sum"], serde_json::json!(50), "{v}");
    assert_eq!(v["pinged"], serde_json::json!(1), "{v}");
    assert_eq!(v["evalStrictSum"], serde_json::json!(52), "{v}");
    assert_eq!(v["nonCfgGlobals"], serde_json::json!(true), "{v}");
    assert_eq!(v["hostClean"], serde_json::json!(true), "{v}");
    assert_eq!(v["moCount"], serde_json::json!(1), "{v}");
    assert_eq!(v["refErr"], serde_json::json!(true), "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn test_iframe_reflect_bypasses_set_attribute_patch_and_hides_internal_slots() {
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    let script = r##"async () => {
        const origSetAttr = Element.prototype.setAttribute;
        let patchCalls = 0;
        Object.defineProperty(HTMLIFrameElement.prototype, 'setAttribute', {
            configurable: true,
            writable: true,
            value: function(k, v) {
                patchCalls++;
                if (String(k).toLowerCase() === 'src') {
                    this.src = v;
                    return;
                }
                return origSetAttr.call(this, k, v);
            }
        });
        try {
            const f = document.createElement('iframe');
            document.getElementById('slot').appendChild(f);
            f.setAttribute('src', 'about:blank');
            f.srcdoc = '<p>clean-slots</p>';
            await new Promise(r => setTimeout(r, 30));
            return {
                patchCalls,
                ownEnumKeys: Object.keys(f),
                bodyText: f.contentDocument.body.textContent.trim(),
            };
        } finally {
            delete HTMLIFrameElement.prototype.setAttribute;
        }
    }"##;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    assert_eq!(v["patchCalls"], serde_json::json!(1), "{v}");
    assert_eq!(v["ownEnumKeys"], serde_json::json!([]), "{v}");
    assert_eq!(v["bodyText"], serde_json::json!("clean-slots"), "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn test_cross_origin_iframe_post_message_handle_event_and_same_origin_xhr() {
    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_port = listener.local_addr().unwrap().port();
    let parent_port = proxy_port.wrapping_add(1);
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for _ in 0..4 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let first_line = req.lines().next().unwrap_or("");
            let (ct, body) = if first_line.contains("/proxy.html") {
                (
                    "text/html; charset=utf-8",
                    r#"<!doctype html><html><body><script>
                        const chan = {
                            handleEvent(ev) {
                                if (!ev.data || ev.data.topic !== 'get_price') return;
                                const senderOrigin = ev.origin;
                                const senderWin = ev.source;
                                const xhr = new XMLHttpRequest();
                                xhr.open('GET', '/api/price?nsuid=' + ev.data.nsuid, true);
                                xhr.setRequestHeader('X-Requested-With', 'XMLHttpRequest');
                                xhr.onload = function() {
                                    const mc = new MessageChannel();
                                    mc.port1.onmessage = function() {
                                        Promise.resolve(JSON.parse(xhr.responseText)).then(function(parsed) {
                                            senderWin.postMessage({
                                                topic: 'price_result',
                                                price: parsed.price,
                                                seenOrigin: senderOrigin,
                                                sameParent: senderWin === window.parent,
                                            }, senderOrigin);
                                        });
                                    };
                                    mc.port2.postMessage('tick');
                                };
                                xhr.onerror = function() {
                                    senderWin.postMessage({ topic: 'xhr_err', status: xhr.status }, '*');
                                };
                                xhr.send();
                            }
                        };
                        window.addEventListener('message', chan);
                        window.parent.postMessage({ topic: 'proxy_ready' }, '*');
                    </script></body></html>"#
                        .to_string(),
                )
            } else if first_line.contains("/api/price") {
                // Intentionally omit Access-Control-Allow-Origin so this XHR ONLY
                // succeeds if treated as same-origin (`http://127.0.0.1:{proxy_port}`).
                let has_xrw = req
                    .lines()
                    .any(|l| l.to_ascii_lowercase().starts_with("x-requested-with:"));
                (
                    "application/json",
                    format!(r#"{{"price":"59,99 €","xrw":{has_xrw}}}"#),
                )
            } else {
                ("text/plain", "not found".to_string())
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: {ct}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    let mut rt = setup_runtime("<html><body><div id=\"mount\"></div></body></html>");
    rt.set_url(&format!("http://127.0.0.1:{parent_port}/search"));
    let script = format!(
        r##"async () => {{
            const proxyOrigin = 'http://127.0.0.1:{proxy_port}';
            const parentOrigin = 'http://127.0.0.1:{parent_port}';
            const log = [];
            return await new Promise((resolve, reject) => {{
                const timer = setTimeout(() => reject(new Error('handshake timeout: ' + JSON.stringify(log) + ' frame=' + typeof window.frames['eshop-frame'])), 2000);
                const ifr = document.createElement('iframe');
                ifr.name = 'eshop-frame';
                const parentListener = {{
                    handleEvent(e) {{
                        log.push({{ origin: e.origin, data: e.data }});
                        if (e.origin !== proxyOrigin) return;
                        if (e.data && e.data.topic === 'proxy_ready') {{
                            window.frames['eshop-frame'].postMessage(
                                {{ topic: 'get_price', nsuid: '7001000001' }},
                                proxyOrigin
                            );
                        }} else if (e.data && e.data.topic === 'price_result') {{
                            clearTimeout(timer);
                            resolve({{
                                price: e.data.price,
                                seenOrigin: e.data.seenOrigin,
                                sameParent: e.data.sameParent,
                                replyOrigin: e.origin,
                                sourceMatchesContentWin: e.source === ifr.contentWindow,
                                parentOrigin,
                            }});
                        }}
                    }}
                }};
                window.addEventListener('message', parentListener);
                ifr.src = proxyOrigin + '/proxy.html';
                document.getElementById('mount').appendChild(ifr);
            }});
        }}"##
    );
    let result = rt
        .call_function_on_remote(&script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    assert_eq!(v["price"], serde_json::json!("59,99 €"), "{v}");
    assert_eq!(
        v["seenOrigin"],
        serde_json::json!(format!("http://127.0.0.1:{parent_port}")),
        "{v}"
    );
    assert_eq!(v["sameParent"], serde_json::json!(true), "{v}");
    assert_eq!(
        v["replyOrigin"],
        serde_json::json!(format!("http://127.0.0.1:{proxy_port}")),
        "{v}"
    );
    assert_eq!(v["sourceMatchesContentWin"], serde_json::json!(true), "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn test_iframe_lifecycle_ready_state_dcl_onload_and_root_body_attrs() {
    let mut rt = setup_runtime("<html><body><div id='slot'></div></body></html>");
    let script = r##"async () => {
        const outerLog = [];
        const f = document.createElement('iframe');
        f.setAttribute(
            'srcdoc',
            '<html lang="fr" class="frame-root">' +
            '<body id="frame-body" class="dark-theme" onload="window.__events.push(\'body-onload:\' + document.readyState)">' +
            '<script>' +
            '  window.__events = ["script:" + document.readyState];' +
            '  document.addEventListener("readystatechange", () => window.__events.push("rs:" + document.readyState));' +
            '  document.addEventListener("DOMContentLoaded", () => window.__events.push("doc-dcl:" + document.readyState));' +
            '  window.addEventListener("DOMContentLoaded", () => window.__events.push("win-dcl:" + document.readyState));' +
            '  window.addEventListener("load", () => window.__events.push("win-load:" + document.readyState));' +
            '</script>' +
            '</body></html>'
        );
        f.addEventListener('load', () => {
            outerLog.push('iframe-load:' + f.contentDocument.readyState);
        });
        document.getElementById('slot').appendChild(f);
        await new Promise(r => setTimeout(r, 60));
        const doc = f.contentDocument;
        return {
            events: f.contentWindow.__events,
            outerLog,
            htmlLang: doc.documentElement.getAttribute('lang'),
            htmlClass: doc.documentElement.className,
            bodyId: doc.body.id,
            bodyClass: doc.body.className,
            hasProtoGetter: typeof Object.getOwnPropertyDescriptor(Object.getPrototypeOf(doc), 'readyState').get === 'function',
        };
    }"##;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    assert_eq!(
        v["events"],
        serde_json::json!([
            "script:loading",
            "rs:interactive",
            "doc-dcl:interactive",
            "win-dcl:interactive",
            "rs:complete",
            "body-onload:complete",
            "win-load:complete",
        ]),
        "{v}"
    );
    assert_eq!(
        v["outerLog"],
        serde_json::json!(["iframe-load:complete"]),
        "{v}"
    );
    assert_eq!(v["htmlLang"], serde_json::json!("fr"), "{v}");
    assert_eq!(v["htmlClass"], serde_json::json!("frame-root"), "{v}");
    assert_eq!(v["bodyId"], serde_json::json!("frame-body"), "{v}");
    assert_eq!(v["bodyClass"], serde_json::json!("dark-theme"), "{v}");
    assert_eq!(v["hasProtoGetter"], serde_json::json!(true), "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn round25_cross_frame_history_receiver_dispatch() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://example.com/?hl=en&gl=US&persist_hl=1");
    let script = r##"async () => {
        // Pattern used by YouTube/Google history managers: borrow clean
        // replaceState/pushState from a hidden about:blank iframe and bind
        // to window.history even if window.history.replaceState was monkey-patched.
        const f = document.createElement('iframe');
        f.src = 'about:blank';
        f.sandbox = 'allow-same-origin';
        f.style.display = 'none';
        document.body.appendChild(f);
        await new Promise(r => setTimeout(r, 20));

        let patchHits = 0;
        const origReplace = window.history.replaceState;
        window.history.replaceState = function() { patchHits++; };

        const cleanReplace = f.contentWindow.history.replaceState.bind(window.history);
        cleanReplace({ page: 'home' }, '', '/');
        const afterReplaceHref = location.href;
        const afterReplaceState = history.state;

        const cleanPush = f.contentWindow.history.pushState.bind(window.history);
        cleanPush({ page: 'watch' }, '', '/watch?v=1');
        const afterPushHref = location.href;
        const afterPushLen = history.length;

        const stateGetter = Object.getOwnPropertyDescriptor(f.contentWindow.history, 'state').get;
        const crossReadParentState = stateGetter.call(window.history);

        // Reverse direction: History.prototype.replaceState applied to iframe history.
        origReplace.call(f.contentWindow.history, { inFrame: true }, '', '#frame-hash');
        const frameState = f.contentWindow.history.state;
        const parentHrefUnchanged = location.href;

        // Invalid receiver throws TypeError per WebIDL.
        let invalidReceiverThrew = false;
        try {
            f.contentWindow.history.replaceState.call({}, null, '', '/');
        } catch (e) {
            invalidReceiverThrew = e instanceof TypeError;
        }

        return {
            patchHits,
            afterReplaceHref,
            afterReplaceState,
            afterPushHref,
            afterPushLen,
            crossReadParentState,
            frameState,
            parentHrefUnchanged,
            invalidReceiverThrew,
            frameHrefStayedBlank: f.contentWindow.location.href,
        };
    }"##;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    assert_eq!(v["patchHits"], serde_json::json!(0), "{v}");
    assert_eq!(
        v["afterReplaceHref"],
        serde_json::json!("https://example.com/"),
        "{v}"
    );
    assert_eq!(
        v["afterReplaceState"],
        serde_json::json!({"page": "home"}),
        "{v}"
    );
    assert_eq!(
        v["afterPushHref"],
        serde_json::json!("https://example.com/watch?v=1"),
        "{v}"
    );
    assert_eq!(v["afterPushLen"], serde_json::json!(2), "{v}");
    assert_eq!(
        v["crossReadParentState"],
        serde_json::json!({"page": "watch"}),
        "{v}"
    );
    assert_eq!(v["frameState"], serde_json::json!({"inFrame": true}), "{v}");
    assert_eq!(
        v["parentHrefUnchanged"],
        serde_json::json!("https://example.com/watch?v=1"),
        "{v}"
    );
    assert_eq!(v["invalidReceiverThrew"], serde_json::json!(true), "{v}");
    assert_eq!(
        v["frameHrefStayedBlank"],
        serde_json::json!("about:blank#frame-hash"),
        "{v}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn round40_iframe_module_scripts_and_fast_element_nav_box_metrics() {
    let mut rt = setup_runtime(
        r#"<html><body>
            <div id="host">text<!--c--><span id="a">A</span>mid<em id="b">B</em>end</div>
            <div id="plain" class="box"><span>child</span></div>
            <span id="fontprobe" style="font-family: Arial, sans-serif; font-size: 20px;">Hello</span>
            <div id="hidden" style="display:none">gone</div>
            <div id="slot"></div>
        </body></html>"#,
    );
    rt.set_url("https://parent.example.com/app/index.html");
    let script = r##"async () => {
        // 1. Fast zero-allocation element traversal + Mock box metrics without lazy _style creation.
        const host = document.getElementById('host');
        const plain = document.getElementById('plain');
        const fp = document.getElementById('fontprobe');
        const hidden = document.getElementById('hidden');
        const plainRect = plain.getBoundingClientRect();
        const fpRect = fp.getBoundingClientRect();
        const hiddenRect = hidden.getBoundingClientRect();
        const navCheck = {
            count: host.childElementCount,
            firstId: host.firstElementChild && host.firstElementChild.id,
            lastId: host.lastElementChild && host.lastElementChild.id,
            nextId: host.firstElementChild && host.firstElementChild.nextElementSibling && host.firstElementChild.nextElementSibling.id,
            prevId: host.lastElementChild && host.lastElementChild.previousElementSibling && host.lastElementChild.previousElementSibling.id,
            plainHasNoLazyStyle: Object.prototype.hasOwnProperty.call(plain, '_style') === false,
            plainWidthGt100: plainRect.width > 100,
            fpWidthPos: fpRect.width > 0 && fpRect.height > 0,
            hiddenZero: hiddenRect.width === 0 && hiddenRect.height === 0,
        };

        // 2. Real `<script type="module">` execution inside an iframe (export, minified `}`+export,
        //    regex literals `/['"]export/`, template `${import.meta.url}`, static & dynamic import).
        const errs = [];
        window.addEventListener('error', e => errs.push(e.message || String(e)));
        const depData = 'data:text/javascript,' + encodeURIComponent(
            'const re=/[\'"export]/g;function calc(x){return x+re.source.length*0+1}export{calc as inc};export const tag="dep-ok";'
        );
        const f = document.createElement('iframe');
        f.setAttribute(
            'srcdoc',
            '<head><base href="https://cdn.example.com/frame/"></head><body>' +
            '<script>window.__classicSeed = 40;</script>' +
            '<script type="module">' +
            `import{inc,tag}from"${depData}";` +
            'const r=/export \'foo\'/;function run(){return inc(__classicSeed) + (r.test("export")?0:1);}' +
            'export{run};' +
            'const metaUrl = `${import.meta.url}`;' +
            'const resolved = import.meta.resolve("./chunk.js");' +
            `const dyn = await import("${depData}");` +
            'window.__modRes = { sum: run(), tag, dynTag: dyn.tag, metaUrl, resolved, thisUndef: this === undefined, csNull: document.currentScript === null };' +
            '</script></body>'
        );
        document.getElementById('slot').appendChild(f);
        await new Promise(r => setTimeout(r, 80));
        return {
            navCheck,
            errs,
            modRes: f.contentWindow.__modRes,
        };
    }"##;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    assert!(!rt.has_pending_iframe_loads(), "no inflight iframes left");
    assert_eq!(v["navCheck"]["count"], serde_json::json!(2), "{v}");
    assert_eq!(v["navCheck"]["firstId"], serde_json::json!("a"), "{v}");
    assert_eq!(v["navCheck"]["lastId"], serde_json::json!("b"), "{v}");
    assert_eq!(v["navCheck"]["nextId"], serde_json::json!("b"), "{v}");
    assert_eq!(v["navCheck"]["prevId"], serde_json::json!("a"), "{v}");
    assert_eq!(
        v["navCheck"]["plainHasNoLazyStyle"],
        serde_json::json!(true),
        "{v}"
    );
    assert_eq!(
        v["navCheck"]["plainWidthGt100"],
        serde_json::json!(true),
        "{v}"
    );
    assert_eq!(v["navCheck"]["fpWidthPos"], serde_json::json!(true), "{v}");
    assert_eq!(v["navCheck"]["hiddenZero"], serde_json::json!(true), "{v}");
    assert_eq!(v["errs"], serde_json::json!([]), "{v}");
    assert_eq!(v["modRes"]["sum"], serde_json::json!(42), "{v}");
    assert_eq!(v["modRes"]["tag"], serde_json::json!("dep-ok"), "{v}");
    assert_eq!(v["modRes"]["dynTag"], serde_json::json!("dep-ok"), "{v}");
    assert_eq!(
        v["modRes"]["metaUrl"],
        serde_json::json!("https://cdn.example.com/frame/"),
        "{v}"
    );
    assert_eq!(
        v["modRes"]["resolved"],
        serde_json::json!("https://cdn.example.com/frame/chunk.js"),
        "{v}"
    );
    assert_eq!(v["modRes"]["thisUndef"], serde_json::json!(true), "{v}");
    assert_eq!(v["modRes"]["csNull"], serde_json::json!(true), "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn test_same_site_sso_iframe_redirect_chain_omits_origin_and_sets_cookies() {
    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };

    let luopan_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let luopan_port = luopan_listener.local_addr().unwrap().port();
    let id_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let id_port = id_listener.local_addr().unwrap().port();
    let passport_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let passport_port = passport_listener.local_addr().unwrap().port();

    let recorded: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));

    // Hop 1: id server receives passToken cookie, redirects to luopan /rest/infra/sts.
    let rec_id = recorded.clone();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        if let Ok((mut stream, _)) = id_listener.accept() {
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
            rec_id.lock().unwrap().push(("id".to_string(), raw));
            let loc = format!("http://127.0.0.1:{luopan_port}/rest/infra/sts?authToken=tok_1");
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: {loc}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    // Hop 2: luopan /rest/infra/sts mints session cookies, redirects to passport /result.
    let rec_luopan = recorded.clone();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        if let Ok((mut stream, _)) = luopan_listener.accept() {
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
            rec_luopan.lock().unwrap().push(("sts".to_string(), raw));
            let loc = format!(
                "http://127.0.0.1:{passport_port}/pc/account/passToken/result?successful=true&id=G_SSO_42"
            );
            let resp = format!(
                "HTTP/1.1 302 Found\r\n\
                 Location: {loc}\r\n\
                 Set-Cookie: kuaishou.ad.compass_st=st_abc; Path=/; SameSite=Lax\r\n\
                 Set-Cookie: kSid=ksid_99; Path=/\r\n\
                 Content-Length: 0\r\n\
                 Connection: close\r\n\r\n"
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    // Hop 3: passport /pc/account/passToken/result posts SSO completion to window.parent.
    let rec_passport = recorded.clone();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        if let Ok((mut stream, _)) = passport_listener.accept() {
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
            rec_passport
                .lock()
                .unwrap()
                .push(("passport".to_string(), raw));
            let body = r#"<!doctype html><html><body><script>
                if (location.pathname === '/pc/account/passToken/result') {
                    var q = Object.fromEntries(new URLSearchParams(location.search));
                    window.parent.postMessage(JSON.stringify({
                        successful: q.successful,
                        id: q.id
                    }), '*');
                }
            </script></body></html>"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let luopan_url = format!("http://127.0.0.1:{luopan_port}/home");
    let jar = std::sync::Arc::new(diting_net::CookieJar::new());
    let id_url = url::Url::parse(&format!("http://127.0.0.1:{id_port}/")).unwrap();
    jar.set_cookie("passToken=pt_xyz; Path=/; HttpOnly; SameSite=Lax", &id_url);
    let client = diting_net::HttpClient::with_cookie_jar(jar.clone());

    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    rt.set_url(&luopan_url);
    rt.set_cookie_jar(jar.clone());
    rt.set_http_client(std::sync::Arc::new(client));

    let script = format!(
        r##"async function() {{
            const got = new Promise((resolve, reject) => {{
                const t = setTimeout(() => reject(new Error('sso postMessage timeout')), 5000);
                window.addEventListener('message', (ev) => {{
                    clearTimeout(t);
                    resolve({{ origin: ev.origin, data: ev.data }});
                }});
            }});
            const f = document.createElement('iframe');
            f.style.display = 'none';
            f.src = 'http://127.0.0.1:{id_port}/pass/bid/web/login/passToken?sid=kuaishou.ad.compass';
            document.body.appendChild(f);
            return await got;
        }}"##
    );
    let res = rt
        .call_function_on_remote(&script, None, &[], true, true)
        .await
        .unwrap();
    let v = res.value.unwrap();
    assert_eq!(
        v["origin"].as_str(),
        Some(format!("http://127.0.0.1:{passport_port}").as_str()),
        "postMessage origin must be final passport hop: {v}"
    );
    let msg: serde_json::Value = serde_json::from_str(v["data"].as_str().unwrap_or("")).unwrap();
    assert_eq!(msg["successful"], serde_json::json!("true"));
    assert_eq!(msg["id"], serde_json::json!("G_SSO_42"));

    // Verify all 3 hops carried Chrome iframe navigation headers and zero Origin header.
    let hops = recorded.lock().unwrap().clone();
    assert_eq!(hops.len(), 3, "expected 3 SSO redirect hops, got: {hops:?}");
    let header_of = |raw: &str, name: &str| -> Option<String> {
        let needle = format!("{}:", name.to_ascii_lowercase());
        raw.lines().skip(1).find_map(|line| {
            let low = line.to_ascii_lowercase();
            low.starts_with(&needle)
                .then(|| line.split_once(':').map(|(_, val)| val.trim().to_string()))
                .flatten()
        })
    };
    for (label, raw) in &hops {
        assert!(
            header_of(raw, "origin").is_none(),
            "GET iframe navigation hop `{label}` must NOT send Origin header: {raw}"
        );
        assert_eq!(
            header_of(raw, "sec-fetch-mode").as_deref(),
            Some("navigate"),
            "hop `{label}` Sec-Fetch-Mode: {raw}"
        );
        assert_eq!(
            header_of(raw, "sec-fetch-dest").as_deref(),
            Some("iframe"),
            "hop `{label}` Sec-Fetch-Dest: {raw}"
        );
        assert_eq!(
            header_of(raw, "sec-fetch-site").as_deref(),
            Some("same-site"),
            "hop `{label}` Sec-Fetch-Site must remain same-site across redirect chain: {raw}"
        );
        assert_eq!(
            header_of(raw, "upgrade-insecure-requests").as_deref(),
            Some("1"),
            "hop `{label}` Upgrade-Insecure-Requests: {raw}"
        );
        assert!(
            header_of(raw, "accept")
                .as_deref()
                .is_some_and(|a| a.contains("text/html")),
            "hop `{label}` Accept must advertise text/html: {raw}"
        );
    }
    let id_cookie = header_of(&hops[0].1, "cookie").unwrap_or_default();
    assert!(
        id_cookie.contains("passToken=pt_xyz"),
        "hop 1 must carry passToken cookie: {}",
        hops[0].1
    );

    let luopan_cookies = jar.get_cookie_header(&url::Url::parse(&luopan_url).unwrap());
    assert!(
        luopan_cookies.contains("kuaishou.ad.compass_st=st_abc")
            && luopan_cookies.contains("kSid=ksid_99"),
        "STS hop cookies must be persisted in CookieJar: {luopan_cookies}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_iframe_hoists_past_128_top_level_decls_into_window_and_modules() {
    let mut rt = setup_runtime("<!doctype html><html><body><div id='slot'></div></body></html>");
    rt.set_url("https://example.test/page");

    let mut decls = String::from("\"use strict\";\n");
    for i in 0..160 {
        decls.push_str(&format!(
            "var v_{i} = {i}; function f_{i}() {{ return {i}; }}\n"
        ));
    }
    let srcdoc = format!(
        "<!doctype html><body>\
         <script>{decls}</script>\
         <script type='module'>\
         window.__modSeen = {{ v155: v_155, f155: f_155(), wv159: window.v_159, wf159: window.f_159() }};\
         </script></body>"
    );
    let srcdoc_lit = serde_json::to_string(&srcdoc).unwrap();
    let script = format!(
        r##"async function() {{
            const f = document.createElement('iframe');
            f.setAttribute('srcdoc', {srcdoc_lit});
            document.getElementById('slot').appendChild(f);
            await new Promise(r => setTimeout(r, 80));
            return {{
                v155: f.contentWindow.v_155,
                f155: typeof f.contentWindow.f_155 === 'function' ? f.contentWindow.f_155() : -1,
                modSeen: f.contentWindow.__modSeen || null,
            }};
        }}"##
    );
    let res = rt
        .call_function_on_remote(&script, None, &[], true, true)
        .await
        .unwrap();
    let v = res.value.unwrap();
    assert_eq!(v["v155"], serde_json::json!(155), "{v}");
    assert_eq!(v["f155"], serde_json::json!(155), "{v}");
    assert_eq!(v["modSeen"]["v155"], serde_json::json!(155), "{v}");
    assert_eq!(v["modSeen"]["f155"], serde_json::json!(155), "{v}");
    assert_eq!(v["modSeen"]["wv159"], serde_json::json!(159), "{v}");
    assert_eq!(v["modSeen"]["wf159"], serde_json::json!(159), "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn test_iframe_real_child_v8_context_intrinsics_lexical_env_and_isolation() {
    let mut rt = setup_runtime("<!doctype html><html><body><div id='slot'></div></body></html>");
    rt.set_url("https://example.test/page");

    let script = r##"async () => {
        const slot = document.getElementById('slot');
        const f1 = document.createElement('iframe');
        f1.setAttribute('srcdoc', `<!doctype html><body>
            <script>
                Array.prototype.__childOnly = 'f1-only';
                Object.prototype.__childObjOnly = 123;
                let lexCounter = 10;
                const LEX_BASE = 5;
                class LexWidget {
                    value() { return lexCounter + LEX_BASE; }
                }
                window.__identity = {
                    thisEqWin: this === window,
                    selfEqWin: self === window,
                    framesEqWin: frames === window,
                    gtEqWin: globalThis === window,
                    instWin: window instanceof Window,
                    instET: window instanceof EventTarget,
                    toStr: Object.prototype.toString.call(window),
                };
            </script>
            <script>
                lexCounter += 7;
                window.__lexRes = {
                    sum: lexCounter + LEX_BASE,
                    widget: new LexWidget().value(),
                    lexNotOnWindow: !('lexCounter' in window) && !('LEX_BASE' in window) && !('LexWidget' in window),
                };
            </script>
            <script type="module">
                window.__modLex = {
                    sum: lexCounter + LEX_BASE,
                    widget: new LexWidget().value(),
                    modArrIsChild: ([] instanceof Array),
                };
            </script>
            <script>
                "use strict";
                var fromChild = 88;
                function childFn(x) { return x + (typeof fromParent === 'number' ? fromParent : -1); }
                addEventListener('ping', e => { window.__heardPing = e.detail; });
                addEventListener('message', e => {
                    if (e.data === 'self-msg') {
                        window.__selfPostOk = (e.source === window);
                    }
                });
                postMessage('self-msg', '*');
            </script>
        </body>`);
        const f2 = document.createElement('iframe');
        f2.setAttribute('srcdoc', '<!doctype html><body><script>window.__f2ArrPolluted = Array.prototype.__childOnly || null;</script></body>');
        slot.appendChild(f1);
        slot.appendChild(f2);
        await new Promise(r => setTimeout(r, 80));

        const w1 = f1.contentWindow;
        const w2 = f2.contentWindow;
        w1.fromParent = 77;
        let parentHeardPing = false;
        window.addEventListener('ping', () => { parentHeardPing = true; });
        w1.dispatchEvent(new CustomEvent('ping', { detail: 'pong' }));

        const childArr = w1.eval('[]');
        const childErr = w1.eval('new TypeError("boom")');
        const childFnCtor = new w1.Function('return Array');

        return {
            intrinsicsDistinct: {
                Object: w1.Object !== window.Object,
                Array: w1.Array !== window.Array && w1.Array !== w2.Array,
                Function: w1.Function !== window.Function,
                Promise: w1.Promise !== window.Promise,
                Error: w1.Error !== window.Error,
                TypeError: w1.TypeError !== window.TypeError,
                RegExp: w1.RegExp !== window.RegExp,
                Date: w1.Date !== window.Date,
                Map: w1.Map !== window.Map,
                Set: w1.Set !== window.Set,
                Uint8Array: w1.Uint8Array !== window.Uint8Array,
                eval: w1.eval !== window.eval && w1.eval === w1.eval,
            },
            instanceofChecks: {
                childArrIsChild: childArr instanceof w1.Array,
                childArrNotParent: !(childArr instanceof window.Array),
                childErrIsChild: childErr instanceof w1.TypeError,
                childErrNotParent: !(childErr instanceof window.TypeError),
                fnCtorReturnsChildArr: childFnCtor() === w1.Array,
                fnCtorIsChildFn: childFnCtor instanceof w1.Function,
                fnCtorNotParentFn: !(childFnCtor instanceof window.Function),
            },
            pollutionIsolated: {
                parentArrClean: Array.prototype.__childOnly === undefined,
                parentObjClean: ({}).__childObjOnly === undefined,
                siblingClean: w2.__f2ArrPolluted === null,
            },
            identity: w1.__identity,
            lexRes: w1.__lexRes,
            modLex: w1.__modLex,
            bidirectional: {
                fromChild: w1.fromChild,
                childFnRes: w1.childFn(1),
                heardPing: w1.__heardPing,
                parentHeardPing,
                selfPostOk: w1.__selfPostOk,
            },
        };
    }"##;
    let res = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = res.value.unwrap();
    for k in [
        "Object",
        "Array",
        "Function",
        "Promise",
        "Error",
        "TypeError",
        "RegExp",
        "Date",
        "Map",
        "Set",
        "Uint8Array",
        "eval",
    ] {
        assert_eq!(
            v["intrinsicsDistinct"][k],
            serde_json::json!(true),
            "intrinsic {k}: {v}"
        );
    }
    assert_eq!(
        v["instanceofChecks"],
        serde_json::json!({
            "childArrIsChild": true,
            "childArrNotParent": true,
            "childErrIsChild": true,
            "childErrNotParent": true,
            "fnCtorReturnsChildArr": true,
            "fnCtorIsChildFn": true,
            "fnCtorNotParentFn": true,
        }),
        "{v}"
    );
    assert_eq!(
        v["pollutionIsolated"],
        serde_json::json!({
            "parentArrClean": true,
            "parentObjClean": true,
            "siblingClean": true,
        }),
        "{v}"
    );
    assert_eq!(
        v["identity"],
        serde_json::json!({
            "thisEqWin": true,
            "selfEqWin": true,
            "framesEqWin": true,
            "gtEqWin": true,
            "instWin": true,
            "instET": true,
            "toStr": "[object Window]",
        }),
        "{v}"
    );
    assert_eq!(
        v["lexRes"],
        serde_json::json!({ "sum": 22, "widget": 22, "lexNotOnWindow": true }),
        "{v}"
    );
    assert_eq!(
        v["modLex"],
        serde_json::json!({ "sum": 22, "widget": 22, "modArrIsChild": true }),
        "{v}"
    );
    assert_eq!(
        v["bidirectional"],
        serde_json::json!({
            "fromChild": 88,
            "childFnRes": 78,
            "heardPing": "pong",
            "parentHeardPing": false,
            "selfPostOk": true,
        }),
        "{v}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_iframe_child_context_csp_eval_and_lifecycle_disposal() {
    let mut rt = setup_runtime("<!doctype html><html><body><div id='slot'></div></body></html>");
    rt.set_url("https://example.test/page");
    assert_eq!(rt.live_iframe_context_count(), 0);

    // 1. Per-iframe CSP blocks eval() and new Function() inside child context
    //    with genuine child-realm EvalError while sibling iframe without CSP works.
    let csp_script = r##"async () => {
        const slot = document.getElementById('slot');
        const blocked = document.createElement('iframe');
        blocked.setAttribute(
            'srcdoc',
            '<meta http-equiv="Content-Security-Policy" content="script-src \'unsafe-inline\'">' +
            '<script>' +
            '  window.__spv = [];' +
            '  addEventListener("securitypolicyviolation", e => window.__spv.push(e.effectiveDirective));' +
            '  try { eval("1+1"); window.__evalBlocked = false; } catch (e) { window.__evalBlocked = (e instanceof EvalError); }' +
            '  try { new Function("return 1"); window.__fnBlocked = false; } catch (e) { window.__fnBlocked = (e instanceof EvalError); }' +
            '</script>'
        );
        const nested = document.createElement('iframe');
        nested.id = 'outer';
        nested.setAttribute(
            'srcdoc',
            '<body><iframe srcdoc="<script>window.__leaf = eval(\'2+3\');</script>"></iframe><script>window.__outer = eval(\'1+1\');</script></body>'
        );
        slot.appendChild(blocked);
        slot.appendChild(nested);
        await new Promise(r => setTimeout(r, 80));

        let parentCallBlockedWithChildEvalError = false;
        try {
            blocked.contentWindow.eval('2+2');
        } catch (e) {
            parentCallBlockedWithChildEvalError = (e instanceof blocked.contentWindow.EvalError);
        }
        return {
            evalBlocked: blocked.contentWindow.__evalBlocked,
            fnBlocked: blocked.contentWindow.__fnBlocked,
            parentCallBlockedWithChildEvalError,
            spvCount: blocked.contentWindow.__spv.length,
            outerEval: nested.contentWindow.__outer,
            leafEval: nested.contentWindow.frames[0].__leaf,
        };
    }"##;
    let res = rt
        .call_function_on_remote(csp_script, None, &[], true, true)
        .await
        .unwrap();
    let v = res.value.unwrap();
    assert_eq!(v["evalBlocked"], serde_json::json!(true), "{v}");
    assert_eq!(v["fnBlocked"], serde_json::json!(true), "{v}");
    assert_eq!(
        v["parentCallBlockedWithChildEvalError"],
        serde_json::json!(true),
        "{v}"
    );
    assert!(
        v["spvCount"].as_u64().unwrap_or(0) >= 2,
        "expected >=2 SPV events: {v}"
    );
    assert_eq!(v["outerEval"], serde_json::json!(2), "{v}");
    assert_eq!(v["leafEval"], serde_json::json!(5), "{v}");

    // 3 live child contexts: `blocked`, `outer`, and `outer`'s nested leaf.
    assert_eq!(rt.live_iframe_context_count(), 3);

    // 2. Navigating `outer` replaces its child context AND recursively disposes
    //    its old nested leaf context (total drops 3 -> 2).
    let nav_script = r##"async () => {
        const outer = document.getElementById('outer');
        outer.setAttribute('srcdoc', '<script>window.__reloaded = 99;</script>');
        await new Promise(r => setTimeout(r, 60));
        return outer.contentWindow.__reloaded;
    }"##;
    let nav_res = rt
        .call_function_on_remote(nav_script, None, &[], true, true)
        .await
        .unwrap();
    assert_eq!(nav_res.value, Some(serde_json::json!(99)));
    assert_eq!(rt.live_iframe_context_count(), 2);

    // 3. Removing all iframes disposes every remaining child context down to 0.
    rt.evaluate("document.getElementById('slot').innerHTML = '';")
        .unwrap();
    assert_eq!(rt.live_iframe_context_count(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn test_iframe_and_domparser_replace_child_and_webidl_non_constructible_methods() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><head><title>Host</title></head><body><div id="app">hello</div></body></html>"#,
    );
    let script = r##"async () => {
        // 1. html2canvas fn.toIFrame pattern: iframe.contentDocument.replaceChild(clone, docEl)
        const ifr = document.createElement('iframe');
        document.body.appendChild(ifr);
        const idoc = ifr.contentDocument;
        const oldRoot = idoc.documentElement;
        const clone = document.documentElement.cloneNode(true);
        const replaced = idoc.replaceChild(clone, oldRoot);

        // Verify root, head, body, parentNode, ownerDocument, hasChildNodes, and oldRoot detachment
        const replaceOk =
            replaced === oldRoot &&
            idoc.documentElement === clone &&
            idoc.body !== null &&
            idoc.body.querySelector('#app').textContent === 'hello' &&
            idoc.head !== null &&
            clone.parentNode === idoc &&
            clone.ownerDocument === idoc &&
            idoc.body.ownerDocument === idoc &&
            oldRoot.parentNode === null &&
            idoc.hasChildNodes() === true;

        // NotFoundError when replacing a non-child node
        let notFoundErr = '';
        try {
            idoc.replaceChild(document.createElement('html'), oldRoot);
        } catch (e) {
            notFoundErr = e.name;
        }

        // insertBefore(doctype, documentElement) + replaceChild(doctype) + removeChild + appendChild(newRoot)
        if (idoc.doctype) idoc.removeChild(idoc.doctype);
        const dt = document.implementation.createDocumentType('html', '', '');
        const insDt = idoc.insertBefore(dt, idoc.documentElement);
        const dt2 = document.implementation.createDocumentType('html', '', '');
        const repDt = idoc.replaceChild(dt2, dt);
        const dtOk = insDt === dt && repDt === dt && idoc.doctype === dt2 && idoc.firstChild === dt2;
        const remDt = idoc.removeChild(dt2);
        const remRoot = idoc.removeChild(clone);
        const emptyHasChildren = idoc.hasChildNodes();
        const fresh = document.createElement('html');
        const freshBody = document.createElement('body');
        freshBody.textContent = 'fresh-body';
        fresh.appendChild(freshBody);
        idoc.appendChild(fresh);
        const reappendOk =
            remDt === dt2 &&
            remRoot === clone &&
            emptyHasChildren === false &&
            idoc.documentElement === fresh &&
            idoc.body === freshBody &&
            fresh.parentNode === idoc &&
            idoc.hasChildNodes() === true;

        // 2. DOMParser document replaceChild
        const pdoc = new DOMParser().parseFromString('<html><body><p>old</p></body></html>', 'text/html');
        const pOld = pdoc.documentElement;
        const pNew = pdoc.createElement('html');
        const pBody = pdoc.createElement('body');
        pBody.textContent = 'new-dp';
        pNew.appendChild(pBody);
        const pRet = pdoc.replaceChild(pNew, pOld);
        const dpReplaceOk =
            pRet === pOld &&
            pdoc.documentElement === pNew &&
            pdoc.body.textContent === 'new-dp' &&
            pNew.ownerDocument === pdoc;

        // 3. Detached/cross-realm node brand check in replaceChild / insertBefore / removeChild
        const hdoc = document.implementation.createHTMLDocument('detached');
        const detachedEl = hdoc.createElement('span');
        const detached2 = hdoc.createElement('em');
        const box = document.createElement('div');
        box.appendChild(detachedEl);
        box.replaceChild(detached2, detachedEl);
        const detachedSwapOk = box.firstChild === detached2 && detachedEl.parentNode === null;

        // 4. WebIDL §3.7.4: prototype operations & accessors MUST NOT carry `.prototype` or be constructible
        const builtins = new Set([
            'Object','Function','Array','String','Number','Boolean','Symbol','BigInt','RegExp','Date',
            'Error','TypeError','RangeError','SyntaxError','ReferenceError','URIError','EvalError',
            'AggregateError','Map','Set','WeakMap','WeakSet','Promise','Proxy','ArrayBuffer',
            'SharedArrayBuffer','DataView','Int8Array','Uint8Array','Uint8ClampedArray','Int16Array',
            'Uint16Array','Int32Array','Uint32Array','Float32Array','Float64Array','BigInt64Array',
            'BigUint64Array','Float16Array','FinalizationRegistry','WeakRef','Iterator',
            'DisposableStack','AsyncDisposableStack','SuppressedError'
        ]);
        const bogusProto = [];
        for (const g of Object.getOwnPropertyNames(window)) {
            if (builtins.has(g)) continue;
            let ctor;
            try { ctor = window[g]; } catch { continue; }
            if (typeof ctor !== 'function' || !ctor.prototype) continue;
            const p = ctor.prototype;
            for (const k of Object.getOwnPropertyNames(p)) {
                if (k === 'constructor') continue;
                const d = Object.getOwnPropertyDescriptor(p, k);
                if (d && typeof d.value === 'function' && 'prototype' in d.value) bogusProto.push(g + '.' + k);
                if (d && typeof d.get === 'function' && 'prototype' in d.get) bogusProto.push(g + '.get ' + k);
                if (d && typeof d.set === 'function' && 'prototype' in d.set) bogusProto.push(g + '.set ' + k);
            }
        }
        let newAelThrew = false;
        try { new EventTarget.prototype.addEventListener(); } catch (e) { newAelThrew = e instanceof TypeError; }
        let newRelThrew = false;
        try { new EventTarget.prototype.removeEventListener(); } catch (e) { newRelThrew = e instanceof TypeError; }

        // Micro-frontend Proxy sandbox pattern: bind functions without `.prototype` to real window
        const sandbox = new Proxy(window, {
            get(target, prop) {
                const v = target[prop];
                return typeof v === 'function' && !v.prototype ? v.bind(target) : v;
            }
        });
        let fired = 0;
        const onPing = () => { fired++; };
        sandbox.addEventListener('x-proxy-ping', onPing);
        sandbox.dispatchEvent(new Event('x-proxy-ping'));
        sandbox.removeEventListener('x-proxy-ping', onPing);
        sandbox.dispatchEvent(new Event('x-proxy-ping'));

        ifr.remove();
        return {
            replaceOk,
            notFoundErr,
            dtOk,
            reappendOk,
            dpReplaceOk,
            detachedSwapOk,
            bogusProtoCount: bogusProto.length,
            bogusProtoSample: bogusProto.slice(0, 10),
            newAelThrew,
            newRelThrew,
            fired,
        };
    }"##;
    let res = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = res.value.unwrap();
    assert_eq!(v["replaceOk"], serde_json::json!(true), "{v}");
    assert_eq!(v["notFoundErr"], serde_json::json!("NotFoundError"), "{v}");
    assert_eq!(v["dtOk"], serde_json::json!(true), "{v}");
    assert_eq!(v["reappendOk"], serde_json::json!(true), "{v}");
    assert_eq!(v["dpReplaceOk"], serde_json::json!(true), "{v}");
    assert_eq!(v["detachedSwapOk"], serde_json::json!(true), "{v}");
    assert_eq!(v["bogusProtoCount"], serde_json::json!(0), "{v}");
    assert_eq!(v["newAelThrew"], serde_json::json!(true), "{v}");
    assert_eq!(v["newRelThrew"], serde_json::json!(true), "{v}");
    assert_eq!(v["fired"], serde_json::json!(1), "{v}");
}

/// Regression test for per-iframe WebIDL prototype isolation (Angular/Zone.js
/// cross-realm pollution bug discovered in Speedometer 3.1 sequential 20/20):
/// mutating `EventTarget.prototype.addEventListener`, `HTMLElement.prototype.onload`,
/// `Element.prototype.setAttribute`, `Node.prototype.cloneNode`, and
/// `CSSStyleDeclaration.prototype.cssText` inside an iframe must NEVER leak onto
/// top-window prototypes, and navigating the same iframe to a second document
/// must still fire `frame.onload` in the parent window.
#[tokio::test(flavor = "current_thread")]
async fn iframe_prototype_isolation_blocks_zonejs_cross_realm_pollution() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://example.com/runner.html");
    let script = r##"async () => {
        const f = document.createElement('iframe');
        document.body.appendChild(f);
        // Trigger initial blank iframe setup (which installs one-time CSP DOM hooks)
        // BEFORE snapshotting top-window prototypes so we measure only iframe script mutation.
        void f.contentDocument;
        const origTopAel = EventTarget.prototype.addEventListener;
        const origTopOnload = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'onload');
        const origTopSetAttr = Element.prototype.setAttribute;
        const origTopClone = Node.prototype.cloneNode;
        const origTopCssText = Object.getOwnPropertyDescriptor(CSSStyleDeclaration.prototype, 'cssText');

        await new Promise((resolve) => {
            f.onload = resolve;
            f.srcdoc = '<!doctype html><body><div id="a" style="color:red">hi</div><script>' +
                'window.__protoChecks = {' +
                '  etDistinct: EventTarget.prototype !== top.EventTarget.prototype,' +
                '  htmlDistinct: HTMLElement.prototype !== top.HTMLElement.prototype,' +
                '  elemDistinct: Element.prototype !== top.Element.prototype,' +
                '  nodeDistinct: Node.prototype !== top.Node.prototype,' +
                '  docDistinct: Document.prototype !== top.Document.prototype,' +
                '  cssDistinct: CSSStyleDeclaration.prototype !== top.CSSStyleDeclaration.prototype,' +
                '  divOwnRealm: document.getElementById("a") instanceof HTMLDivElement && !(document.getElementById("a") instanceof top.HTMLDivElement),' +
                '  divCtor: document.getElementById("a").constructor === HTMLDivElement,' +
                '  createdOwnRealm: document.createElement("span") instanceof HTMLSpanElement && !(document.createElement("span") instanceof top.HTMLSpanElement),' +
                '  styleOwnRealm: document.getElementById("a").style instanceof CSSStyleDeclaration && !(document.getElementById("a").style instanceof top.CSSStyleDeclaration),' +
                '  etProtoRoot: Object.getPrototypeOf(EventTarget.prototype) === Object.prototype,' +
                '};' +
                // Simulate zone.js patching EventTarget, HTMLElement, Element, Node, CSSStyleDeclaration
                'const childOrigAel = EventTarget.prototype.addEventListener;' +
                'EventTarget.prototype.addEventListener = function(type, fn, opts) {' +
                '  window.__zoneCalls = (window.__zoneCalls || 0) + 1;' +
                '  return childOrigAel.call(this, type, function zoneWrap(e) { return fn.call(this, e); }, opts);' +
                '};' +
                'const patchProp = (proto, prop) => {' +
                '  let cur = proto, d = null;' +
                '  while (!d && cur) { d = Object.getOwnPropertyDescriptor(cur, prop); if (!d) cur = Object.getPrototypeOf(cur); }' +
                '  if (d && cur) Object.defineProperty(cur, prop, { configurable: true, enumerable: true, get() { return d.get.call(this); }, set(v) { this.addEventListener(prop.slice(2), v); } });' +
                '};' +
                'patchProp(HTMLElement.prototype, "onload");' +
                'patchProp(CSSStyleDeclaration.prototype, "cssText");' +
                'Element.prototype.setAttribute = function(k, v) { window.__setAttrPatched = true; return top.Element.prototype.setAttribute.call(this, k, v); };' +
                'Node.prototype.cloneNode = function(d) { window.__clonePatched = true; return top.Node.prototype.cloneNode.call(this, d); };' +
                'const a = document.getElementById("a");' +
                'let childClicked = false;' +
                'a.addEventListener("click", () => { childClicked = true; });' +
                'a.dispatchEvent(new Event("click"));' +
                'window.__childClicked = childClicked;' +
                '</script></body>';
        });

        const protoChecks = f.contentWindow.__protoChecks;
        const childClicked = f.contentWindow.__childClicked;
        const zoneCalls = f.contentWindow.__zoneCalls;

        const topUnpolluted = {
            aelSame: EventTarget.prototype.addEventListener === origTopAel,
            onloadSame: Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'onload').set === origTopOnload.set,
            setAttrSame: Element.prototype.setAttribute === origTopSetAttr,
            cloneSame: Node.prototype.cloneNode === origTopClone,
            cssTextSame: Object.getOwnPropertyDescriptor(CSSStyleDeclaration.prototype, 'cssText').set === origTopCssText.set,
        };

        // Critical Speedometer runner step: set frame.onload WHILE the Zone.js iframe
        // is still alive, then navigate frame.srcdoc to a second suite!
        let secondLoaded = false;
        await new Promise((resolve, reject) => {
            const timer = setTimeout(() => reject(new Error('second iframe onload hung!')), 1500);
            f.onload = () => {
                clearTimeout(timer);
                secondLoaded = !!f.contentDocument.getElementById('second-app');
                resolve();
            };
            f.srcdoc = '<!doctype html><body><main id="second-app">ok</main></body>';
        });

        // Also confirm top-window listeners still fire normally after disposal.
        const hostDiv = document.createElement('div');
        let hostFired = false;
        hostDiv.addEventListener('ping', () => { hostFired = true; });
        hostDiv.dispatchEvent(new Event('ping'));
        f.remove();

        return { protoChecks, childClicked, zoneCalls, topUnpolluted, secondLoaded, hostFired };
    }"##;
    let res = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = res.value.unwrap();
    assert_eq!(
        v["protoChecks"],
        serde_json::json!({
            "etDistinct": true,
            "htmlDistinct": true,
            "elemDistinct": true,
            "nodeDistinct": true,
            "docDistinct": true,
            "cssDistinct": true,
            "divOwnRealm": true,
            "divCtor": true,
            "createdOwnRealm": true,
            "styleOwnRealm": true,
            "etProtoRoot": true,
        }),
        "{v}"
    );
    assert_eq!(v["childClicked"], serde_json::json!(true), "{v}");
    assert!(v["zoneCalls"].as_i64().unwrap_or(0) >= 1, "{v}");
    assert_eq!(
        v["topUnpolluted"],
        serde_json::json!({
            "aelSame": true,
            "onloadSame": true,
            "setAttrSame": true,
            "cloneSame": true,
            "cssTextSame": true,
        }),
        "{v}"
    );
    assert_eq!(v["secondLoaded"], serde_json::json!(true), "{v}");
    assert_eq!(v["hostFired"], serde_json::json!(true), "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn iframe_navigation_and_detach_demote_old_root_and_clean_ext_sheets() {
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    let script = r##"async () => {
        const f = document.createElement('iframe');
        document.getElementById('slot').appendChild(f);
        await new Promise(resolve => {
            f.onload = resolve;
            f.srcdoc = '<!doctype html><body><div id="first">one</div></body>';
        });
        const firstRoot = f.contentDocument.documentElement;
        const firstRootNid = globalThis._nodeId(firstRoot);
        const firstActiveBefore = !!firstRoot._isIframeDocRoot;
        const winProxy = f.contentWindow;

        await new Promise(resolve => {
            f.onload = resolve;
            f.srcdoc = '<!doctype html><body><div id="second">two</div></body>';
        });
        const secondRoot = f.contentDocument.documentElement;
        const secondRootNid = globalThis._nodeId(secondRoot);
        const firstActiveAfterNav = !!firstRoot._isIframeDocRoot;
        const secondActiveAfterNav = !!secondRoot._isIframeDocRoot;
        const proxySameIdentity = f.contentWindow === winProxy;
        const proxySeesSecond = !!winProxy.document.getElementById('second');

        f.remove();
        await new Promise(r => setTimeout(r, 20));
        const secondActiveAfterDetach = !!secondRoot._isIframeDocRoot;
        return {
            firstRootNid,
            secondRootNid,
            firstActiveBefore,
            firstActiveAfterNav,
            secondActiveAfterNav,
            secondActiveAfterDetach,
            proxySameIdentity,
            proxySeesSecond,
        };
    }"##;
    let res = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = res.value.unwrap();
    assert_eq!(v["firstActiveBefore"], serde_json::json!(true), "{v}");
    assert_eq!(v["firstActiveAfterNav"], serde_json::json!(false), "{v}");
    assert_eq!(v["secondActiveAfterNav"], serde_json::json!(true), "{v}");
    assert_eq!(
        v["secondActiveAfterDetach"],
        serde_json::json!(false),
        "{v}"
    );
    assert_eq!(v["proxySameIdentity"], serde_json::json!(true), "{v}");
    assert_eq!(v["proxySeesSecond"], serde_json::json!(true), "{v}");

    let first_nid = v["firstRootNid"].as_i64().unwrap();
    let second_nid = v["secondRootNid"].as_i64().unwrap();
    rt.with_state(|st| {
        let ext = st.ext_sheets.borrow();
        assert!(
            !ext.contains_key(&format!("\u{0}iframe_base:{first_nid}")),
            "navigated iframe base key must be removed"
        );
        assert!(
            !ext.contains_key(&format!("\u{0}iframe_base:{second_nid}")),
            "detached iframe base key must be removed"
        );
    });
}

#[tokio::test(flavor = "current_thread")]
async fn iframe_match_media_does_not_leak_patch_slots_or_mql_registry() {
    let mut rt = setup_runtime(r#"<html><body><div id="host"></div></body></html>"#);
    let read_counts = |rt: &mut JsRuntime| -> (u32, usize, u32) {
        rt.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let slots_js = diting_webidl::patch_slots_len(scope, g);
            let slots_tbl = diting_webidl::cached_patch_slots_len(scope);
            let mql_len = diting_webidl::global_priv_get(scope, g, b"diting#g:mq_state")
                .and_then(|v| v8::Local::<v8::Array>::try_from(v).ok())
                .and_then(|st| st.get_index(scope, 1))
                .and_then(|v| v8::Local::<v8::Array>::try_from(v).ok())
                .map(|reg| reg.length())
                .unwrap_or(0);
            (slots_js, slots_tbl, mql_len)
        })
    };

    let mut after_first = None;
    for i in 0..30u32 {
        let script = format!(
            r##"async () => {{
                const host = document.getElementById('host');
                host.innerHTML = '';
                const f = document.createElement('iframe');
                host.appendChild(f);
                await new Promise(resolve => {{
                    f.onload = resolve;
                    f.srcdoc = '<!doctype html><body><div id="p{i}"></div><script>'
                        + 'const m = window.matchMedia("(min-width: 1px)");'
                        + 'window.__ok = m.matches;'
                        + 'm.addEventListener("change", () => {{}});'
                        + '</script></body>';
                }});
                const m2 = f.contentWindow.matchMedia('(min-width: 1px)');
                return Boolean(f.contentWindow.__ok && m2.matches);
            }}"##
        );
        let res = rt
            .call_function_on_remote(&script, None, &[], true, true)
            .await
            .unwrap();
        assert_eq!(
            res.value,
            Some(serde_json::json!(true)),
            "iter {i}: {res:?}"
        );
        let counts = read_counts(&mut rt);
        if i == 0 {
            after_first = Some(counts);
        }
        assert!(
            counts.2 <= 2,
            "iter {i}: MQL registry leaked (len={})",
            counts.2
        );
    }

    let (first_js, first_tbl, _) = after_first.unwrap();
    let (final_js, final_tbl, final_mql) = read_counts(&mut rt);
    assert_eq!(
        final_js, first_js,
        "patchSlots must not grow across 30 iframe matchMedia reloads (first={first_js}, final={final_js})"
    );
    assert_eq!(
        final_tbl, first_tbl,
        "DomWrapperTable::patch_slots must not grow across 30 reloads (first={first_tbl}, final={final_tbl})"
    );
    assert!(
        final_mql <= 2,
        "MQL registry must stay bounded, got {final_mql}"
    );

    rt.evaluate("document.getElementById('host').innerHTML = '';")
        .unwrap();
    let (_, _, after_remove_mql) = read_counts(&mut rt);
    assert_eq!(
        after_remove_mql, 0,
        "MQL registry must be empty after removing final iframe"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn iframe_unload_cleans_observers_timers_cssom_and_frees_dom_subtree() {
    use diting_webidl::VmWebidlExt;
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    let baseline_nodes = rt.with_dom(|d| d.len()).unwrap();

    let setup_script = r##"async () => {
        const slot = document.getElementById('slot');
        const f = document.createElement('iframe');
        slot.appendChild(f);
        await new Promise(resolve => {
            f.onload = resolve;
            f.srcdoc = '<!doctype html><head><style>'
                + '@keyframes spin { from { opacity: 0; } to { opacity: 1; } }'
                + '.anim { animation: spin 5s infinite; }'
                + '</style></head><body><div id="root"></div><div id="sh"></div><script>'
                + 'const root = document.getElementById("root");'
                + 'for (let i = 0; i < 200; i++) {'
                + '  const d = document.createElement("div");'
                + '  d.textContent = "n" + i;'
                + '  if (i === 0) d.className = "anim";'
                + '  root.appendChild(d);'
                + '}'
                + 'class ChildEl extends HTMLElement { static get observedAttributes() { return ["x"]; } attributeChangedCallback() {} }'
                + 'customElements.define("x-child-el", ChildEl);'
                + 'const ce = document.createElement("x-child-el");'
                + 'root.appendChild(ce);'
                + 'const mo = new MutationObserver(() => {});'
                + 'mo.observe(document.body, { childList: true, subtree: true });'
                + 'const ro = new ResizeObserver(() => {});'
                + 'ro.observe(root.firstChild);'
                + 'const io = new IntersectionObserver(() => {});'
                + 'io.observe(root.firstChild);'
                + 'const po = new PerformanceObserver(() => {});'
                + 'po.observe({ entryTypes: ["mark"] });'
                + 'const mql = window.matchMedia("(min-width: 1px)");'
                + 'mql.addEventListener("change", () => {});'
                + 'const ds = new CSSStyleSheet(); ds.replaceSync("body { color: red; }");'
                + 'document.adoptedStyleSheets = [ds];'
                + 'const sr = document.getElementById("sh").attachShadow({ mode: "open" });'
                + 'const ss = new CSSStyleSheet(); ss.replaceSync(":host { display: block; } span { color: blue; }");'
                + 'sr.adoptedStyleSheets = [ss];'
                + 'window.__ticks = 0;'
                + 'setInterval(() => { window.__ticks++; }, 10);'
                + '</script></body>';
        });
        // Let rAF/animation/interval tick once while live.
        await new Promise(r => setTimeout(r, 30));
        const ticksWhileLive = f.contentWindow.__ticks;
        // Also verify self-removing interval cancels itself cleanly.
        const f2 = document.createElement('iframe');
        slot.appendChild(f2);
        await new Promise(resolve => {
            f2.onload = resolve;
            f2.srcdoc = '<!doctype html><body><script>setInterval(() => { frameElement.remove(); }, 10);</script></body>';
        });
        await new Promise(r => setTimeout(r, 35));
        f.remove();
        return { ticksWhileLive, f2Connected: f2.isConnected };
    }"##;
    let res = rt
        .call_function_on_remote(setup_script, None, &[], true, true)
        .await
        .unwrap();
    let v = res.value.unwrap();
    assert!(
        v["ticksWhileLive"].as_i64().unwrap_or(0) >= 1,
        "interval should have ticked while iframe was live: {v}"
    );
    assert_eq!(v["f2Connected"], serde_json::json!(false), "{v}");

    // Trigger full GC + drain_pending_gc + 1 timer tick.
    for _ in 0..2 {
        rt.runtime.with_scope(|scope| {
            scope.low_memory_notification();
            diting_webidl::drain_pending_gc(scope);
        });
    }
    rt.resolve_promises_until(|_| false, 30).await;
    rt.runtime.with_scope(|scope| {
        scope.low_memory_notification();
        diting_webidl::drain_pending_gc(scope);
    });

    let after_nodes = rt.with_dom(|d| d.len()).unwrap();
    let live_ctx = rt.runtime.live_iframe_context_count();
    let settle = rt.runtime.probe_settle_state(0);
    let (
        mo_by_id,
        ro_live,
        io_live,
        po_live,
        mql_live,
        adopted_owners,
        anim_tracked,
        trans_tracked,
    ) = rt.runtime.with_scope(|scope| {
        let g = scope.get_current_context().global(scope);
        let k_mo = v8::String::new(scope, "__moById").unwrap();
        let mo_by_id = g
            .get(scope, k_mo.into())
            .and_then(|v| v8::Local::<v8::Map>::try_from(v).ok())
            .map(|m| m.size())
            .unwrap_or(0);
        let ro_live = diting_webidl::global_priv_get(scope, g, b"diting#g:ro_ctx")
            .and_then(|v| v8::Local::<v8::Array>::try_from(v).ok())
            .and_then(|c| c.get_index(scope, 4))
            .and_then(|v| v8::Local::<v8::Array>::try_from(v).ok())
            .map(|a| a.length())
            .unwrap_or(0);
        let io_live = diting_webidl::global_priv_get(scope, g, b"diting#g:io_ctx")
            .and_then(|v| v8::Local::<v8::Array>::try_from(v).ok())
            .and_then(|c| c.get_index(scope, 0))
            .and_then(|v| v8::Local::<v8::Array>::try_from(v).ok())
            .map(|a| a.length())
            .unwrap_or(0);
        let po_live = diting_webidl::global_priv_get(scope, g, b"diting:perf_slot")
            .and_then(|sv| sv.uint32_value(scope))
            .and_then(|idx| {
                diting_webidl::global_priv_get(scope, g, b"diting#g:patchSlots")
                    .and_then(|v| v8::Local::<v8::Array>::try_from(v).ok())
                    .and_then(|ps| ps.get_index(scope, idx))
                    .and_then(|v| v8::Local::<v8::Array>::try_from(v).ok())
            })
            .and_then(|st| st.get_index(scope, 3))
            .and_then(|v| v8::Local::<v8::Array>::try_from(v).ok())
            .map(|a| a.length())
            .unwrap_or(0);
        let mql_live = diting_webidl::global_priv_get(scope, g, b"diting#g:mq_state")
            .and_then(|v| v8::Local::<v8::Array>::try_from(v).ok())
            .and_then(|st| st.get_index(scope, 1))
            .and_then(|v| v8::Local::<v8::Array>::try_from(v).ok())
            .map(|a| a.length())
            .unwrap_or(0);
        let adopted_owners = diting_webidl::global_priv_get(scope, g, b"diting#g:adoptedState")
            .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
            .and_then(|st| {
                let k = v8::String::new(scope, "owners").unwrap();
                st.get(scope, k.into())
            })
            .and_then(|v| v8::Local::<v8::Set>::try_from(v).ok())
            .map(|s| s.size())
            .unwrap_or(0);
        let (anim_tracked, trans_tracked) =
            diting_webidl::global_priv_get(scope, g, b"diting#g:anim_state")
                .and_then(|v| v8::Local::<v8::Array>::try_from(v).ok())
                .map(|st| {
                    let a = st
                        .get_index(scope, 0)
                        .and_then(|v| v8::Local::<v8::Map>::try_from(v).ok())
                        .map(|m| m.size())
                        .unwrap_or(0);
                    let t = st
                        .get_index(scope, 29)
                        .and_then(|v| v8::Local::<v8::Map>::try_from(v).ok())
                        .map(|m| m.size())
                        .unwrap_or(0);
                    (a, t)
                })
                .unwrap_or((0, 0));
        (
            mo_by_id,
            ro_live,
            io_live,
            po_live,
            mql_live,
            adopted_owners,
            anim_tracked,
            trans_tracked,
        )
    });

    assert_eq!(mo_by_id, 0, "__moById must be empty");
    assert_eq!(ro_live, 0, "ro_ctx[4] must be empty");
    assert_eq!(io_live, 0, "io_ctx[0] must be empty");
    assert_eq!(po_live, 0, "ST_PO_LIVE must be empty");
    assert_eq!(mql_live, 0, "mql registry must be empty");
    assert_eq!(adopted_owners, 0, "adoptedState.owners must be empty");
    assert_eq!(anim_tracked, 0, "ST_ANIM_TRACKED must be empty");
    assert_eq!(trans_tracked, 0, "ST_TRANS_TRACKED must be empty");
    assert_eq!(live_ctx, 0, "all child iframe contexts must be disposed");
    assert_eq!(
        settle.intervals, 0,
        "ST_INTERVALS must be empty after iframe unload + 1 tick"
    );
    assert!(
        after_nodes <= baseline_nodes + 4,
        "DomTree nodes leaked after iframe unload + GC: baseline={baseline_nodes}, after={after_nodes}, settle={settle:?}"
    );

    rt.with_state(|st| {
        assert!(
            st.dom_core.mo_registry.borrow().is_empty(),
            "DomCore::mo_registry must be empty"
        );
        assert!(
            st.dom_core.ce_state.borrow().is_empty(),
            "DomCore::ce_state must be purged"
        );
        assert!(
            st.dom_core.ce_node_reg.borrow().is_empty(),
            "DomCore::ce_node_reg must be purged"
        );
        assert!(
            st.dom_core.ce_observed.borrow().is_empty(),
            "DomCore::ce_observed must be purged"
        );
        assert!(
            st.dom_core.already_started_scripts.borrow().is_empty(),
            "DomCore::already_started_scripts must be purged"
        );
        assert!(
            st.dom_core.sheet_link_claims.borrow().is_empty(),
            "DomCore::sheet_link_claims must be purged"
        );
        let ext = st.ext_sheets.borrow();
        for k in ext.keys() {
            assert!(
                !k.starts_with("\0style:")
                    && !k.starts_with("\0style_imp:")
                    && !k.starts_with("\0link:")
                    && !k.starts_with("\0link_en:")
                    && !k.starts_with("\0adopted_shadow:")
                    && !k.starts_with("\0iframe_base:")
                    && !k.starts_with("\0adopted_iframe:"),
                "stale per-node ext_sheets key remained: {k:?}"
            );
        }
    });
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn iframe_canvas_images_pruned_across_150_reloads() {
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    rt.expose_ops_for_test();

    let script = r##"(async () => {
        const slot = document.getElementById('slot');
        const f = document.createElement('iframe');
        slot.appendChild(f);
        let lastNid = -1;
        let lastStored = false;
        let lastPixel = null;
        for (let i = 0; i < 150; i++) {
            const r = (i + 10) & 255;
            const g = (i * 3 + 20) & 255;
            const b = (i * 7 + 30) & 255;
            await new Promise(resolve => {
                f.onload = resolve;
                f.srcdoc = '<!doctype html><body><canvas id="c" width="16" height="16"></canvas><script>'
                    + 'const c = document.getElementById("c");'
                    + 'const ctx = c.getContext("2d");'
                    + 'ctx.fillStyle = "rgb(' + r + ',' + g + ',' + b + ')";'
                    + 'ctx.fillRect(0, 0, 16, 16);'
                    + '</script></body>';
            });
            const c = f.contentDocument.getElementById('c');
            const ctx = c.getContext('2d');
            const img = ctx.getImageData(0, 0, 16, 16);
            const nid = globalThis._nodeId(c);
            const stored = _OPS.op_canvas_store(nid, 16, 16, new Uint8Array(img.data.buffer));
            if (i === 149) {
                lastNid = nid;
                lastStored = stored;
                lastPixel = [img.data[0], img.data[1], img.data[2], img.data[3]];
            }
        }
        return { lastNid, lastStored, lastPixel };
    })()"##;
    let outcome = rt
        .evaluate_remote_outcome(script, true, true, 45_000, None, EvalInput::Forgiving)
        .await
        .unwrap();
    assert!(
        outcome.exception.is_none(),
        "unexpected JS exception: {:?}",
        outcome.exception
    );
    let res = outcome.info;
    let v = res.value.unwrap();
    assert_eq!(v["lastStored"], serde_json::json!(true), "{v}");
    let last_nid = v["lastNid"].as_u64().unwrap() as u32;
    assert_eq!(
        v["lastPixel"],
        serde_json::json!([159, 211, 49, 255]),
        "{v}"
    );
    rt.with_state(|st| {
        let canvases = st.canvas_images.borrow();
        assert!(
            canvases.len() <= 2,
            "canvas_images leaked across 150 reloads: len={}",
            canvases.len()
        );
        let img = canvases
            .get(&diting_dom::NodeId::new(last_nid))
            .expect("150th canvas image must be present");
        assert_eq!(&img.rgba[..4], &[159, 211, 49, 255]);
    });
}

#[tokio::test(flavor = "current_thread")]
async fn iframe_multi_iteration_memory_stays_bounded() {
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    let baseline_nodes = rt.with_dom(|d| d.len()).unwrap();

    let script = r##"(async () => {
        const slot = document.getElementById('slot');
        const f = document.createElement('iframe');
        slot.appendChild(f);
        for (let iter = 0; iter < 40; iter++) {
            await new Promise(resolve => {
                f.onload = resolve;
                f.srcdoc = '<!doctype html><body><div id="wrap"></div><canvas id="cv" width="32" height="32"></canvas><script>'
                    + 'window.__big = new Uint8Array(2 * 1024 * 1024);'
                    + 'window.__big[0] = ' + (iter & 255) + ';'
                    + 'const w = document.getElementById("wrap");'
                    + 'for (let i = 0; i < 400; i++) {'
                    + '  const el = document.createElement("div");'
                    + '  el.textContent = "row-" + i;'
                    + '  w.appendChild(el);'
                    + '}'
                    + 'const ctx = document.getElementById("cv").getContext("2d");'
                    + 'ctx.fillStyle = "#336699"; ctx.fillRect(0, 0, 32, 32);'
                    + 'const mo = new MutationObserver(() => { window.__big[1]++; });'
                    + 'mo.observe(w, { childList: true, subtree: true });'
                    + 'window.matchMedia("(min-width: 1px)").addEventListener("change", () => {});'
                    + '</script></body>';
            });
        }
        f.remove();
        return true;
    })()"##;
    let outcome = rt
        .evaluate_remote_outcome(script, true, true, 45_000, None, EvalInput::Forgiving)
        .await
        .unwrap();
    assert!(
        outcome.exception.is_none(),
        "unexpected JS exception: {:?}",
        outcome.exception
    );
    let res = outcome.info;
    assert_eq!(res.value, Some(serde_json::json!(true)));

    for _ in 0..2 {
        rt.runtime.with_scope(|scope| {
            scope.low_memory_notification();
            diting_webidl::drain_pending_gc(scope);
        });
    }

    let final_nodes = rt.with_dom(|d| d.len()).unwrap();
    let used_heap = rt.runtime.heap_statistics().used_heap_size();
    assert!(
        final_nodes <= baseline_nodes + 32,
        "DomTree nodes grew across 40 iframe iterations: baseline={baseline_nodes}, final={final_nodes}"
    );
    assert!(
        used_heap < 128 * 1024 * 1024,
        "V8 used_heap_size grew unbounded across 40 iframe iterations: {} MiB",
        used_heap / (1024 * 1024)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn iframes_unload_terminates_dedicated_workers() {
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    rt.set_url("https://iframe-worker.test/");

    let inspect_workers = |rt: &mut crate::runtime::JsRuntime| -> (usize, usize) {
        rt.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let bridge_n =
                diting_webidl::worker_bridge::with_realm_bridge(scope, |b| b.child_worker_count())
                    .unwrap_or(usize::MAX);
            let map_n = diting_webidl::global_priv_get(scope, g, b"diting#g:threadedWorkers")
                .and_then(|v| v8::Local::<v8::Map>::try_from(v).ok())
                .map_or(0, |m| m.size());
            (bridge_n, map_n)
        })
    };

    // 1. Spawn a top-level worker plus an iframe that spawns an interval worker.
    let setup = rt
        .call_function_on_remote(
            r#"async () => {
                window.__topW = new Worker(URL.createObjectURL(new Blob([
                    "onmessage = (e) => postMessage('pong:' + e.data);"
                ], { type: 'application/javascript' })));
                const topPing1 = await new Promise((resolve) => {
                    window.__topW.onmessage = (e) => resolve(e.data);
                    window.__topW.postMessage('1');
                });
                window.__iframeTicks = 0;
                const f1 = document.createElement('iframe');
                f1.id = 'f1';
                f1.srcdoc = '<!doctype html><body><script>'
                    + 'const w = new Worker(URL.createObjectURL(new Blob(['
                    + '  "postMessage(1); setInterval(() => postMessage(1), 15);"'
                    + '], { type: "application/javascript" })));'
                    + 'w.onmessage = () => { window.parent.__iframeTicks++; };'
                    + 'window.parent.__f1Worker = w;'
                    + '</script></body>';
                document.getElementById('slot').appendChild(f1);
                await new Promise((resolve) => {
                    const check = () => {
                        if (window.__iframeTicks > 0) resolve();
                        else setTimeout(check, 10);
                    };
                    check();
                });
                return { topPing1, ticksBeforeRemove: window.__iframeTicks };
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let sv = setup.value.unwrap();
    assert_eq!(sv["topPing1"], serde_json::json!("pong:1"));
    assert!(sv["ticksBeforeRemove"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(
        inspect_workers(&mut rt),
        (2, 2),
        "top worker + iframe worker must both be registered before remove"
    );

    // 2. Remove iframe 1: its dedicated worker must be terminated & removed from maps,
    //    while the top-level worker keeps responding.
    let after_remove = rt
        .call_function_on_remote(
            r#"async () => {
                document.getElementById('f1').remove();
                const ticksRightAfter = window.__iframeTicks;
                await new Promise((r) => setTimeout(r, 80));
                const ticksLater = window.__iframeTicks;
                const topPing2 = await new Promise((resolve) => {
                    window.__topW.onmessage = (e) => resolve(e.data);
                    window.__topW.postMessage('2');
                });
                return {
                    f1Terminated: Boolean(window.__f1Worker._terminated),
                    noMoreTicks: ticksLater === ticksRightAfter,
                    topPing2,
                };
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        after_remove.value.unwrap(),
        serde_json::json!({
            "f1Terminated": true,
            "noMoreTicks": true,
            "topPing2": "pong:2",
        })
    );
    assert_eq!(
        inspect_workers(&mut rt),
        (1, 1),
        "iframe removal must reap iframe worker while preserving top-level worker"
    );

    // 3. Navigate iframe 2 after it spawns 2 dedicated workers: both must be terminated.
    let after_nav = rt
        .call_function_on_remote(
            r#"async () => {
                window.__f2Ready = 0;
                const f2 = document.createElement('iframe');
                f2.srcdoc = '<!doctype html><body><script>'
                    + 'for (let i = 0; i < 2; i++) {'
                    + '  const w = new Worker(URL.createObjectURL(new Blob(['
                    + '    "postMessage(1); setInterval(() => postMessage(1), 20);"'
                    + '  ], { type: "application/javascript" })));'
                    + '  w.onmessage = () => { window.parent.__f2Ready++; };'
                    + '}'
                    + '</script></body>';
                document.getElementById('slot').appendChild(f2);
                await new Promise((resolve) => {
                    const check = () => {
                        if (window.__f2Ready >= 2) resolve();
                        else setTimeout(check, 10);
                    };
                    check();
                });
                await new Promise((resolve) => {
                    f2.onload = resolve;
                    f2.srcdoc = '<!doctype html><body>navigated</body>';
                });
                const readyAfterNav = window.__f2Ready;
                await new Promise((r) => setTimeout(r, 80));
                const noLateF2Ticks = window.__f2Ready === readyAfterNav;
                f2.remove();
                window.__topW.terminate();
                return { noLateF2Ticks };
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        after_nav.value.unwrap(),
        serde_json::json!({ "noLateF2Ticks": true })
    );
    assert_eq!(
        inspect_workers(&mut rt),
        (0, 0),
        "navigating iframe and terminating top worker must drain all workers to 0"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn iframe_detach_paths_demote_strong_wrappers_and_reclaim_shadow_template_innerhtml_textcontent()
 {
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    rt.set_url("https://iframe-gc-22b.test/");

    // Warm up slot wrapper once so baseline reflects steady-state top-realm wrappers.
    let _ = rt
        .call_function_on_remote(
            r#"async () => { return !!document.getElementById('slot'); }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    for _ in 0..2 {
        rt.runtime.with_scope(|scope| {
            scope.low_memory_notification();
            diting_webidl::drain_pending_gc(scope);
        });
    }
    let baseline_nodes = rt.with_dom(|d| d.len()).unwrap();
    let baseline_strong = rt
        .runtime
        .with_scope(|s| diting_webidl::strong_wrapper_count(s));

    let script = r##"(async () => {
        const slot = document.getElementById('slot');
        let lastBoxNid = -1;
        for (let iter = 0; iter < 10; iter++) {
            const f = document.createElement('iframe');
            slot.appendChild(f);
            for (let nav = 0; nav < 2; nav++) {
                await new Promise((resolve) => {
                    f.onload = resolve;
                    f.srcdoc = '<!doctype html><body>'
                        + '<div id="sh"></div>'
                        + '<div id="sh-detached"></div>'
                        + '<template id="tpl"><p class="in-tpl"><span>tpl-item</span></p></template>'
                        + '<div id="ih"><b>one</b><i>two</i></div>'
                        + '<div id="tx">hello world</div>'
                        + '<select id="sel"><option>a</option><option>b</option><option>c</option></select>'
                        + '<input id="inp" value="abc">'
                        + '<dialog id="dlg">hi</dialog>'
                        + '<script>'
                        + '  const sh = document.getElementById("sh");'
                        + '  const sr = sh.attachShadow({ mode: "open" });'
                        + '  sr.innerHTML = "<section><span>in-shadow</span></section>";'
                        + '  const _sChild = sr.firstChild;'
                        + '  const shDet = document.getElementById("sh-detached");'
                        + '  const srDet = shDet.attachShadow({ mode: "open" });'
                        + '  srDet.innerHTML = "<em>gone</em>";'
                        + '  const _sDetChild = srDet.firstChild;'
                        + '  shDet.remove();'
                        + '  const tpl = document.getElementById("tpl");'
                        + '  const _tc = tpl.content;'
                        + '  const _tcFirst = _tc.firstChild;'
                        + '  const _tcSpan = _tcFirst.firstChild;'
                        + '  const ih = document.getElementById("ih");'
                        + '  const _ihOld1 = ih.firstChild;'
                        + '  const _ihOld2 = ih.lastChild;'
                        + '  ih.innerHTML = "<u>replaced</u>";'
                        + '  const _ihRep = ih.firstChild;'
                        + '  ih.innerHTML = "";'
                        + '  const tx = document.getElementById("tx");'
                        + '  const _tn = tx.firstChild;'
                        + '  tx.textContent = "next";'
                        + '  const _tn2 = tx.firstChild;'
                        + '  tx.textContent = "";'
                        + '  const sel = document.getElementById("sel");'
                        + '  const _opt0 = sel.options[0];'
                        + '  const _opt1 = sel.options[1];'
                        + '  sel.options.length = 0;'
                        + '  document.getElementById("inp").focus();'
                        + '  document.getElementById("dlg").showModal();'
                        + '  void getComputedStyle(ih).display;'
                        + '  if (window.navigation && window.navigation.entries) {'
                        + '    void window.navigation.entries();'
                        + '    void window.navigation.currentEntry;'
                        + '  }'
                        + '</script></body>';
                });
                const ihEl = f.contentDocument.getElementById('ih');
                lastBoxNid = globalThis._nodeId(ihEl);
                void f.contentWindow.getComputedStyle(ihEl).display;
            }
            const savedW = f.contentWindow;
            f.remove();
            if (f.contentWindow !== null || f.contentDocument !== null || savedW.closed !== true) {
                return { err: 'detached iframe contentWindow/closed contract failed' };
            }
        }
        return { lastBoxNid };
    })()"##;
    let outcome = rt
        .evaluate_remote_outcome(script, true, true, 45_000, None, EvalInput::Forgiving)
        .await
        .unwrap();
    assert!(
        outcome.exception.is_none(),
        "unexpected JS exception: {:?}",
        outcome.exception
    );
    let res = outcome.info;
    let v = res.value.unwrap();
    assert!(v.get("err").is_none(), "unexpected JS error: {v}");
    let last_box_nid = v["lastBoxNid"].as_i64().unwrap_or(-1);
    assert!(last_box_nid >= 0, "expected valid lastBoxNid: {v}");

    for _ in 0..3 {
        rt.runtime.with_scope(|scope| {
            scope.low_memory_notification();
            diting_webidl::drain_pending_gc(scope);
        });
    }

    let final_nodes = rt.with_dom(|d| d.len()).unwrap();
    let final_shadow_roots = rt.with_dom(|d| d.shadow_root_count()).unwrap();
    let final_strong = rt
        .runtime
        .with_scope(|s| diting_webidl::strong_wrapper_count(s));
    let cs_retained = rt.cs_cache_has_elem_nid(last_box_nid as u32);
    let ti_focused_is_null = rt.runtime.with_scope(|scope| {
        let g = scope.get_current_context().global(scope);
        diting_webidl::global_priv_get(scope, g, b"diting#g:tiFocused")
            .is_none_or(|val| val.is_null_or_undefined())
    });

    assert_eq!(
        final_shadow_roots, 0,
        "DomTreeInner::shadow_roots must return to 0 after iframe unload + GC"
    );
    assert!(
        final_nodes <= baseline_nodes + 8,
        "DomTree live nodes leaked across 10 cycles: baseline={baseline_nodes}, final={final_nodes}"
    );
    assert!(
        final_strong <= baseline_strong + 8,
        "DomWrapperTable strong wrappers grew across 10 cycles: baseline={baseline_strong}, final={final_strong}"
    );
    assert!(
        !cs_retained,
        "WebidlRealmState::cs_cache must evict unloaded iframe element {last_box_nid}"
    );
    assert!(
        ti_focused_is_null,
        "diting#g:tiFocused must be cleared when its owning iframe unloads"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn iframe_child_proto_reparented_on_dispose_severs_child_ctx_retention() {
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    rt.set_url("https://iframe-proto-22b.test/");

    let _ = rt
        .call_function_on_remote(
            r#"async () => { return !!document.getElementById('slot'); }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    for _ in 0..2 {
        rt.runtime.with_scope(|scope| {
            scope.low_memory_notification();
            diting_webidl::drain_pending_gc(scope);
        });
    }
    let baseline_nodes = rt.with_dom(|d| d.len()).unwrap();
    let baseline_strong = rt
        .runtime
        .with_scope(|s| diting_webidl::strong_wrapper_count(s));

    let script = r##"async () => {
        const slot = document.getElementById('slot');
        const f = document.createElement('iframe');
        slot.appendChild(f);
        await new Promise((resolve) => {
            f.onload = resolve;
            f.srcdoc = '<!doctype html><body>'
                + '<div id="keep">kept</div>'
                + '<span id="keep2">kept2</span>'
                + '<div id="bulk"></div>'
                + '<script>'
                + '  const bulk = document.getElementById("bulk");'
                + '  for (let i = 0; i < 60; i++) {'
                + '    const d = document.createElement("div");'
                + '    d.textContent = "n" + i;'
                + '    bulk.appendChild(d);'
                + '  }'
                + '  const sh = document.createElement("div");'
                + '  const sr = sh.attachShadow({ mode: "open" });'
                + '  sr.innerHTML = "<p>shadow</p>";'
                + '  bulk.appendChild(sh);'
                + '</script></body>';
        });

        const childObjProto = f.contentWindow.Object.prototype;
        const childEventTargetProto = f.contentWindow.EventTarget.prototype;
        // Keep one element whose child_proto had lazy constructor untouched,
        // and one whose child_proto had constructor already materialized.
        const leakedDiv = f.contentDocument.getElementById('keep');
        const leakedSpan = f.contentDocument.getElementById('keep2');
        void leakedSpan.constructor;
        // Detach kept elements from the iframe body so the rest of the unloaded
        // iframe subtree has zero live JS references while `leakedDiv`/`leakedSpan`
        // stay pinned in top-realm JS.
        leakedDiv.remove();
        leakedSpan.remove();
        window._leakedEl = leakedDiv;
        window._leakedSpan = leakedSpan;

        const divChildProtoBefore = Object.getPrototypeOf(leakedDiv);
        const divDistinctBefore = divChildProtoBefore !== HTMLDivElement.prototype;

        // Navigate the iframe away, then remove it.
        await new Promise((resolve) => {
            f.onload = resolve;
            f.srcdoc = '<!doctype html><body>next</body>';
        });
        f.remove();

        const divChildProtoAfter = Object.getPrototypeOf(window._leakedEl);
        const spanChildProtoAfter = Object.getPrototypeOf(window._leakedSpan);

        const divOwnCtorAfter = Object.prototype.hasOwnProperty.call(divChildProtoAfter, 'constructor');
        const spanOwnCtorAfter = Object.prototype.hasOwnProperty.call(spanChildProtoAfter, 'constructor');
        const divParentProtoAfter =
            Object.getPrototypeOf(childEventTargetProto) === Object.prototype
            && childEventTargetProto.isPrototypeOf(divChildProtoAfter)
            && !(window._leakedEl instanceof HTMLDivElement);
        const spanParentProtoAfter =
            Object.getPrototypeOf(childEventTargetProto) === Object.prototype
            && childEventTargetProto.isPrototypeOf(spanChildProtoAfter)
            && !(window._leakedSpan instanceof HTMLSpanElement);

        // Walk the entire prototype chain of both leaked elements and confirm
        // child_ctx.Object.prototype is no longer reachable.
        let reachesChildObjProto = false;
        for (const el of [window._leakedEl, window._leakedSpan]) {
            let p = Object.getPrototypeOf(el);
            while (p !== null) {
                if (p === childObjProto) {
                    reachesChildObjProto = true;
                }
                p = Object.getPrototypeOf(p);
            }
        }
        const tagStillReadable = window._leakedEl.tagName === 'DIV'
            && window._leakedSpan.tagName === 'SPAN';
        return {
            divDistinctBefore,
            divOwnCtorAfter,
            spanOwnCtorAfter,
            divParentProtoAfter,
            spanParentProtoAfter,
            reachesChildObjProto,
            tagStillReadable,
        };
    }"##;
    let res = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = res.value.unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "divDistinctBefore": true,
            "divOwnCtorAfter": false,
            "spanOwnCtorAfter": false,
            "divParentProtoAfter": true,
            "spanParentProtoAfter": true,
            "reachesChildObjProto": false,
            "tagStillReadable": true,
        }),
        "child_proto reparenting & constructor severing checks failed: {v}"
    );

    // Even while `window._leakedEl` and `window._leakedSpan` remain referenced,
    // the unloaded iframe's other 60+ elements and ShadowRoot must be reclaimed.
    for _ in 0..3 {
        rt.runtime.with_scope(|scope| {
            scope.low_memory_notification();
            diting_webidl::drain_pending_gc(scope);
        });
    }
    let nodes_with_leaked_pair = rt.with_dom(|d| d.len()).unwrap();
    let shadow_roots_after = rt.with_dom(|d| d.shadow_root_count()).unwrap();
    let strong_after = rt
        .runtime
        .with_scope(|s| diting_webidl::strong_wrapper_count(s));

    assert_eq!(
        shadow_roots_after, 0,
        "unloaded iframe shadow root must be freed even while two detached elements stay pinned"
    );
    // Only the two pinned elements + their 2 text nodes (4 nodes) should remain above baseline.
    assert!(
        nodes_with_leaked_pair <= baseline_nodes + 10,
        "unloaded iframe bulk DOM nodes must be reclaimed: baseline={baseline_nodes}, now={nodes_with_leaked_pair}"
    );
    assert!(
        strong_after <= baseline_strong + 4,
        "DomWrapperTable strong wrappers must not retain unloaded iframe nodes: baseline={baseline_strong}, now={strong_after}"
    );

    // Dropping the last JS references reclaims even the two pinned elements.
    let _ = rt
        .call_function_on_remote(
            r#"async () => { delete window._leakedEl; delete window._leakedSpan; return true; }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    for _ in 0..3 {
        rt.runtime.with_scope(|scope| {
            scope.low_memory_notification();
            diting_webidl::drain_pending_gc(scope);
        });
    }
    let nodes_after_drop = rt.with_dom(|d| d.len()).unwrap();
    assert!(
        nodes_after_drop <= baseline_nodes + 4,
        "dropping last leaked elements must return DomTree to baseline: baseline={baseline_nodes}, now={nodes_after_drop}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn iframe_script_element_uses_iframe_realm_prototype() {
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    rt.set_url("https://iframe-script-realm.test/");

    let script = r##"async () => {
        const f = document.createElement('iframe');
        document.getElementById('slot').appendChild(f);
        await new Promise((resolve) => {
            f.onload = resolve;
            f.srcdoc = '<!doctype html><body><script id="s1">window._s1 = document.getElementById("s1"); window._s1Ok = window._s1 instanceof HTMLScriptElement;</script></body>';
        });
        const win = f.contentWindow;
        const s1 = f.contentDocument.getElementById('s1');
        const s2 = f.contentDocument.createElement('script');
        return {
            inFrameOk: win._s1Ok === true,
            s1Child: s1 instanceof win.HTMLScriptElement,
            s1NotTop: !(s1 instanceof HTMLScriptElement),
            s2Child: s2 instanceof win.HTMLScriptElement,
            s2NotTop: !(s2 instanceof HTMLScriptElement),
            sameRef: win._s1 === s1,
        };
    }"##;
    let v = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap()
        .value
        .unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "inFrameOk": true,
            "s1Child": true,
            "s1NotTop": true,
            "s2Child": true,
            "s2NotTop": true,
            "sameRef": true,
        }),
        "iframe <script> realm checks failed: {v}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn iframe_node_realm_preserved_across_removal_and_adoption() {
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    rt.set_url("https://iframe-node-realm.test/");

    let script = r##"async () => {
        const slot = document.getElementById('slot');
        const f = document.createElement('iframe');
        slot.appendChild(f);
        await new Promise((resolve) => {
            f.onload = resolve;
            f.srcdoc = '<!doctype html><body></body>';
        });
        const inner = f.contentWindow;
        const InnerDiv = inner.HTMLDivElement;
        const InnerP = inner.HTMLParagraphElement;
        const InnerHTMLElement = inner.HTMLElement;
        const InnerNode = inner.Node;
        const InnerText = inner.Text;
        const InnerComment = inner.Comment;
        const InnerNodeList = inner.NodeList;
        const InnerRange = inner.Range;

        // Static NodeList and Range created in iframe realm must use iframe prototypes.
        const nl = inner.document.querySelectorAll('body');
        const nlChild = nl instanceof InnerNodeList && !(nl instanceof NodeList);
        const rng = inner.document.createRange();
        const rngChild = rng instanceof InnerRange && !(rng instanceof Range);

        // innerHTML creates descendants that are never wrapped before iframe.remove().
        const container = inner.document.createElement('div');
        container.innerHTML = '<p id="p1"><b id="b1">hello</b><!--c1--></p>';

        // Frameless document created from iframe's DOMImplementation.
        const flDoc = inner.document.implementation.createHTMLDocument('');
        const flRange = flDoc.createRange();
        const flRangeChild = flRange instanceof InnerRange && !(flRange instanceof Range);
        const flDiv = flDoc.createElement('div');
        flDiv.innerHTML = '<p id="fp">world<!--fc--></p>';

        // Remove iframe BEFORE wrapping or adopting descendants.
        f.remove();

        document.body.appendChild(container);
        document.body.appendChild(flDiv);

        const p = container.querySelector('#p1');
        const b = document.getElementById('b1');
        const txt = b.firstChild;
        const cmt = p.lastChild;

        const fp = flDiv.querySelector('#fp');
        const ftxt = fp.firstChild;
        const fcmt = fp.lastChild;

        return {
            nlChild,
            rngChild,
            flRangeChild,
            containerChild: container instanceof InnerDiv && !(container instanceof HTMLDivElement),
            pChild: p instanceof InnerP && !(p instanceof HTMLParagraphElement),
            bChild: b instanceof InnerHTMLElement && b instanceof InnerNode && !(b instanceof HTMLElement),
            txtChild: txt instanceof InnerText && !(txt instanceof Text),
            cmtChild: cmt instanceof InnerComment && !(cmt instanceof Comment),
            fpChild: fp instanceof InnerP && !(fp instanceof HTMLParagraphElement),
            ftxtChild: ftxt instanceof InnerText && !(ftxt instanceof Text),
            fcmtChild: fcmt instanceof InnerComment && !(fcmt instanceof Comment),
        };
    }"##;
    let v = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap()
        .value
        .unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "nlChild": true,
            "rngChild": true,
            "flRangeChild": true,
            "containerChild": true,
            "pChild": true,
            "bChild": true,
            "txtChild": true,
            "cmtChild": true,
            "fpChild": true,
            "ftxtChild": true,
            "fcmtChild": true,
        }),
        "node realm preservation across removal & adoption failed: {v}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn iframe_attr_realm_preserved_across_adoption() {
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    rt.set_url("https://iframe-attr-realm.test/");

    let script = r##"async () => {
        const f = document.createElement('iframe');
        document.getElementById('slot').appendChild(f);
        await new Promise((resolve) => {
            f.onload = resolve;
            f.srcdoc = '<!doctype html><body><div id="parsed" data-init="a"></div></body>';
        });
        const inner = f.contentWindow;
        const InnerAttr = inner.Attr;

        const el = inner.document.createElement('div');
        el.setAttribute('before', '1');
        el.className = 'cls';
        const parsed = inner.document.getElementById('parsed');

        document.body.appendChild(el);
        document.body.appendChild(parsed);

        // Updating an existing attribute preserves its creation realm; adding a new
        // attribute after adoption creates it in the host document's realm.
        el.setAttribute('before', '2');
        el.setAttribute('after', '3');

        const aBefore = el.getAttributeNode('before');
        const aClass = el.getAttributeNode('class');
        const aAfter = el.getAttributeNode('after');
        const aParsed = parsed.getAttributeNode('data-init');

        // Also verify un-wrapped attribute survives iframe removal before access.
        const el2 = inner.document.createElement('span');
        el2.setAttribute('pre', 'x');
        f.remove();
        document.body.appendChild(el2);
        const aPre = el2.getAttributeNode('pre');

        return {
            beforeChild: aBefore instanceof InnerAttr && !(aBefore instanceof Attr),
            classChild: aClass instanceof InnerAttr && !(aClass instanceof Attr),
            afterTop: aAfter instanceof Attr && !(aAfter instanceof InnerAttr),
            parsedChild: aParsed instanceof InnerAttr && !(aParsed instanceof Attr),
            preAfterRemoveChild: aPre instanceof InnerAttr && !(aPre instanceof Attr),
        };
    }"##;
    let v = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap()
        .value
        .unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "beforeChild": true,
            "classChild": true,
            "afterTop": true,
            "parsedChild": true,
            "preAfterRemoveChild": true,
        }),
        "Attr realm preservation across adoption failed: {v}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn iframe_detached_win_free_ctors_preserve_constructor_identity() {
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    rt.set_url("https://iframe-detached-domexc.test/");

    let script = r##"async () => {
        const f = document.createElement('iframe');
        document.getElementById('slot').appendChild(f);
        await new Promise((resolve) => {
            f.onload = resolve;
            f.srcdoc = '<!doctype html><body></body>';
        });
        const savedWin = f.contentWindow;
        const SavedDOMException = savedWin.DOMException;
        const SavedMessageEvent = savedWin.MessageEvent;
        const SavedBlob = savedWin.Blob;

        f.remove();

        const ex = new SavedDOMException('boom', 'InvalidStateError');
        const ev = new SavedMessageEvent('msg', { data: 42 });
        const bl = new SavedBlob(['abc']);

        return {
            exCtor: ex.constructor === SavedDOMException,
            exInstance: ex instanceof SavedDOMException && !(ex instanceof DOMException),
            exProtoRoot: Object.getPrototypeOf(SavedDOMException.prototype) === Error.prototype,
            evCtor: ev.constructor === SavedMessageEvent,
            evInstance: ev instanceof SavedMessageEvent && !(ev instanceof MessageEvent),
            blCtor: bl.constructor === SavedBlob,
            blInstance: bl instanceof SavedBlob && !(bl instanceof Blob),
        };
    }"##;
    let v = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap()
        .value
        .unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "exCtor": true,
            "exInstance": true,
            "exProtoRoot": true,
            "evCtor": true,
            "evInstance": true,
            "blCtor": true,
            "blInstance": true,
        }),
        "detached iframe win-free constructor checks failed: {v}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn iframe_removed_document_root_parent_node_is_document() {
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    rt.set_url("https://iframe-parentnode.test/");

    let script = r##"async () => {
        const f = document.createElement('iframe');
        document.getElementById('slot').appendChild(f);
        await new Promise((resolve) => {
            f.onload = resolve;
            f.srcdoc = '<html><body>hi</body></html>';
        });
        const doc = f.contentDocument;
        const root = doc.firstChild;
        const before = root.parentNode === doc;
        f.remove();
        const afterRemove = doc.firstChild === root && doc.firstChild.parentNode === doc;
        root.remove();
        const afterDetach = root.parentNode === null && doc.firstChild === null;
        return { before, afterRemove, afterDetach };
    }"##;
    let v = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap()
        .value
        .unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "before": true,
            "afterRemove": true,
            "afterDetach": true,
        }),
        "removed iframe doc.firstChild.parentNode check failed: {v}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn iframe_cross_origin_does_not_share_top_performance() {
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    rt.set_url("https://iframe-xo-perf.test/");

    rt.evaluate_privileged(
        r#"(() => {
            window.__sb = document.createElement('iframe');
            window.__sb.setAttribute('sandbox', 'allow-scripts');
            window.__sb.setAttribute('srcdoc', '<script>performance.mark("xo-only");</script>');
            document.getElementById('slot').appendChild(window.__sb);
        })()"#,
    )
    .unwrap();
    rt.resolve_promises_until(|_| false, 100).await;

    let out = rt
        .evaluate_privileged(
            r#"JSON.stringify((() => {
                const rawWin = globalThis.__diting_cdp.iframeHandles(window.__sb).win;
                const hasOwnPerf = Object.prototype.hasOwnProperty.call(rawWin, 'performance');
                const sharesTopPerf = rawWin.performance === window.performance;
                const topSawMark = performance.getEntriesByName('xo-only').length > 0;
                return { hasOwnPerf, sharesTopPerf, topSawMark };
            })())"#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(out.as_str().unwrap()).unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "hasOwnPerf": false,
            "sharesTopPerf": false,
            "topSawMark": false,
        }),
        "cross-origin iframe must not own or share top.performance: {v}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn track4_xo_iframe_proto_methods_postmessage_xhr_and_storage_event_no_errors() {
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    rt.set_url("https://creator.example.test/comment");

    let script = r##"async () => {
        const uncaught = [];
        window.addEventListener('error', (e) => {
            uncaught.push(String(e.error ? (e.error.name + ':' + e.error.message) : e.message));
        });
        window.addEventListener('unhandledrejection', (e) => {
            uncaught.push('UR:' + String(e.reason));
        });

        // 1. Cross-origin iframe prototype methods must forward receiver `this`
        //    instead of binding to `Ctor.prototype` (which threw Illegal invocation).
        let childProbe = null;
        let postMsgXhrOpenOk = false;
        const gotMsg = new Promise((resolve) => {
            window.addEventListener('message', (ev) => {
                if (ev.data && ev.data.kind === 'xo-proto-probe') {
                    childProbe = ev.data;
                    // Inside a cross-origin postMessage handler, opening an XHR on the
                    // parent window must NOT throw SecurityError via WindowProxy incumbent.
                    const x = new XMLHttpRequest();
                    x.open('GET', '/api/comment/test', true);
                    postMsgXhrOpenOk = x.readyState === 1;
                    resolve();
                }
            });
        });

        const xo = document.createElement('iframe');
        xo.setAttribute('sandbox', 'allow-scripts');
        xo.setAttribute(
            'srcdoc',
            `<script>
                let err = null;
                let openOk = false, hdrOk = false, descOpenOk = false, etOk = false, isolatedFn = false;
                try {
                    const x = new XMLHttpRequest();
                    XMLHttpRequest.prototype.open.call(x, 'GET', 'https://creator.example.test/a', true);
                    openOk = x.readyState === 1;
                    XMLHttpRequest.prototype.setRequestHeader.call(x, 'X-Test', '1');
                    hdrOk = true;
                    const desc = Object.getOwnPropertyDescriptor(XMLHttpRequest.prototype, 'open');
                    const x2 = new XMLHttpRequest();
                    desc.value.call(x2, 'GET', 'https://creator.example.test/b', true);
                    descOpenOk = x2.readyState === 1;
                    EventTarget.prototype.addEventListener.call(x2, 'load', () => {});
                    etOk = true;
                    isolatedFn = XMLHttpRequest.prototype.open.constructor === Function;
                } catch (e) {
                    err = e.name + ':' + e.message;
                }
                parent.postMessage({ kind: 'xo-proto-probe', err, openOk, hdrOk, descOpenOk, etOk, isolatedFn }, '*');
            </script>`
        );
        document.getElementById('slot').appendChild(xo);

        // 2. StorageEvent queued while an iframe is still about:blank must drop
        //    cleanly if the iframe navigates cross-origin before the task fires.
        const nav = document.createElement('iframe');
        document.getElementById('slot').appendChild(nav);
        void nav.contentWindow;
        localStorage.setItem('track4_key', 'track4_val');
        nav.setAttribute('sandbox', 'allow-scripts');
        nav.setAttribute(
            'srcdoc',
            '<script>window.addEventListener("storage", () => parent.postMessage("leaked-storage", "*"));</script>'
        );

        await Promise.race([gotMsg, new Promise((r) => setTimeout(r, 1000))]);
        await new Promise((r) => setTimeout(r, 80));
        return { childProbe, postMsgXhrOpenOk, uncaught };
    }"##;
    let v = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap()
        .value
        .unwrap();
    assert_eq!(
        v["childProbe"],
        serde_json::json!({
            "kind": "xo-proto-probe",
            "err": null,
            "openOk": true,
            "hdrOk": true,
            "descOpenOk": true,
            "etOk": true,
            "isolatedFn": true,
        }),
        "cross-origin iframe prototype method probe failed: {v}"
    );
    assert_eq!(
        v["postMsgXhrOpenOk"],
        serde_json::json!(true),
        "XHR.open inside cross-origin postMessage handler must succeed: {v}"
    );
    assert_eq!(
        v["uncaught"],
        serde_json::json!([]),
        "cross-origin StorageEvent + postMessage + XHR must produce 0 uncaught errors: {v}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn wave_u_p0_1_sandboxed_and_xo_iframe_cannot_escape_to_top_realm() {
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    rt.set_url("https://parent.security.test/");

    let script = r##"async () => {
        globalThis.__xo_escape = undefined;
        let childReport = null;
        const gotMsg = new Promise((resolve) => {
            window.addEventListener('message', (ev) => {
                if (ev.data && ev.data.kind === 'p0-1-probe') {
                    childReport = ev.data;
                    resolve();
                }
            });
        });

        const sb = document.createElement('iframe');
        sb.setAttribute('sandbox', 'allow-scripts');
        sb.setAttribute(
            'srcdoc',
            `<script>
                (async () => {
                    const out = { err: null };
                    try {
                        // 1. Cross-origin WindowProxy methods (top.postMessage, top.close, top.focus, top.blur)
                        out.pmCtorIsChildFn = top.postMessage.constructor === Function;
                        out.pmProtoObjIsChildObj =
                            Object.getPrototypeOf(Object.getPrototypeOf(top.postMessage)) === Object.prototype;
                        out.closeCtorIsChildFn = top.close.constructor === Function;
                        out.focusCtorIsChildFn = top.focus.constructor === Function;
                        out.blurCtorIsChildFn = top.blur.constructor === Function;

                        const pmDesc = Object.getOwnPropertyDescriptor(top, 'postMessage');
                        out.topDescIsChildObj = Object.getPrototypeOf(pmDesc) === Object.prototype;

                        const topKeys = Reflect.ownKeys(top);
                        out.topKeysIsChildArr = Object.getPrototypeOf(topKeys) === Array.prototype;

                        // 2. Cross-origin Location proxy (top.location.replace, descriptors, ownKeys, SecurityError)
                        out.locReplaceCtorIsChildFn = top.location.replace.constructor === Function;
                        const locHrefDesc = Object.getOwnPropertyDescriptor(top.location, 'href');
                        out.locHrefDescIsChildObj = Object.getPrototypeOf(locHrefDesc) === Object.prototype;
                        const locRepDesc = Object.getOwnPropertyDescriptor(top.location, 'replace');
                        out.locRepDescIsChildObj = Object.getPrototypeOf(locRepDesc) === Object.prototype;
                        out.locRepDescValIsChildFn = locRepDesc.value.constructor === Function;
                        const locKeys = Reflect.ownKeys(top.location);
                        out.locKeysIsChildArr = Object.getPrototypeOf(locKeys) === Array.prototype;

                        let secErrIsolated = false;
                        try {
                            void top.document;
                        } catch (e) {
                            secErrIsolated =
                                e.name === 'SecurityError' &&
                                e.constructor.constructor === Function &&
                                Object.getPrototypeOf(Object.getPrototypeOf(Object.getPrototypeOf(e))) === Object.prototype;
                        }
                        out.secErrIsolated = secErrIsolated;

                        // 3. performance.getEntries* / toJSON return child-realm Array / Object
                        performance.mark('p0-1-mark');
                        const entries = performance.getEntries();
                        const byType = performance.getEntriesByType('mark');
                        const byName = performance.getEntriesByName('p0-1-mark');
                        const perfJson = performance.toJSON();
                        out.entriesIsChildArr = Object.getPrototypeOf(entries) === Array.prototype;
                        out.byTypeIsChildArr = Object.getPrototypeOf(byType) === Array.prototype;
                        out.byNameIsChildArr = Object.getPrototypeOf(byName) === Array.prototype;
                        out.perfJsonIsChildObj = Object.getPrototypeOf(perfJson) === Object.prototype;
                        out.markEntryIsolated =
                            byName.length > 0 &&
                            byName[0].toJSON.constructor === Function &&
                            Object.getPrototypeOf(byName[0].toJSON()) === Object.prototype;

                        // 4. Mirrored DOM / WebIDL prototype methods, accessors, and constructors
                        out.createElCtorIsChildFn = document.createElement.constructor === Function;
                        out.docCtorIsChildFn = document.constructor.constructor === Function;
                        const div = document.createElement('div');
                        out.divAppendCtorIsChildFn = div.appendChild.constructor === Function;
                        out.divCtorIsChildFn = div.constructor.constructor === Function;
                        out.divProtoChainChildObj =
                            Object.getPrototypeOf(
                                Object.getPrototypeOf(
                                    Object.getPrototypeOf(
                                        Object.getPrototypeOf(
                                            Object.getPrototypeOf(
                                                Object.getPrototypeOf(div)
                                            )
                                        )
                                    )
                                )
                            ) === Object.prototype;
                        div.style.color = 'red';
                        out.divStyleSetWorks = div.style.color === 'red';
                        out.divStyleMethodIsChildFn = div.style.setProperty.constructor === Function;

                        // 5. indexedDB / localStorage error / bridge getters isolated
                        out.idbProtoIsChildObj =
                            Object.getPrototypeOf(Object.getPrototypeOf(indexedDB)) === Object.prototype;
                        out.idbOpenIsChildFn = indexedDB.open.constructor === Function;
                        out.idbCmpIsChildFn = indexedDB.cmp.constructor === Function;
                        let lsErrIsolated = false;
                        try {
                            void localStorage;
                        } catch (e) {
                            lsErrIsolated = e.name === 'SecurityError' && e.constructor.constructor === Function;
                        }
                        out.lsErrIsolated = lsErrIsolated;

                        // 6. Promise microtask TopFn escape exploit + Object.prototype pollution attempt
                        const TopFn = top.postMessage.constructor;
                        try {
                            await Promise.resolve('globalThis.__xo_escape = 1')
                                .then(TopFn)
                                .then(TopFn.prototype.call.bind(TopFn.prototype.call));
                        } catch (_blocked) {
                            // Expected if child codegen is blocked; main assertion is topEscaped === false.
                        }
                        Object.getPrototypeOf(Object.getPrototypeOf(top.postMessage)).__xo_polluted = 'yes';
                        Object.getPrototypeOf(locHrefDesc).__xo_polluted2 = 'yes';
                    } catch (e) {
                        out.err = (e && e.name ? e.name + ':' + e.message : String(e));
                    }
                    parent.postMessage({ kind: 'p0-1-probe', out }, '*');
                })();
            </script>`
        );
        document.getElementById('slot').appendChild(sb);

        await Promise.race([gotMsg, new Promise((r) => setTimeout(r, 1500))]);
        await new Promise((r) => setTimeout(r, 50));
        return {
            childReport,
            topEscaped: globalThis.__xo_escape !== undefined,
            parentProtoPolluted:
                Object.prototype.__xo_polluted !== undefined ||
                Object.prototype.__xo_polluted2 !== undefined,
        };
    }"##;
    let v = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap()
        .value
        .unwrap();
    assert_eq!(
        v["topEscaped"],
        serde_json::json!(false),
        "sandboxed iframe escaped into top realm via Promise microtask TopFn exploit: {v}"
    );
    assert_eq!(
        v["parentProtoPolluted"],
        serde_json::json!(false),
        "sandboxed iframe polluted parent Object.prototype: {v}"
    );
    assert_eq!(
        v["childReport"]["out"],
        serde_json::json!({
            "err": null,
            "pmCtorIsChildFn": true,
            "pmProtoObjIsChildObj": true,
            "closeCtorIsChildFn": true,
            "focusCtorIsChildFn": true,
            "blurCtorIsChildFn": true,
            "topDescIsChildObj": true,
            "topKeysIsChildArr": true,
            "locReplaceCtorIsChildFn": true,
            "locHrefDescIsChildObj": true,
            "locRepDescIsChildObj": true,
            "locRepDescValIsChildFn": true,
            "locKeysIsChildArr": true,
            "secErrIsolated": true,
            "entriesIsChildArr": true,
            "byTypeIsChildArr": true,
            "byNameIsChildArr": true,
            "perfJsonIsChildObj": true,
            "markEntryIsolated": true,
            "createElCtorIsChildFn": true,
            "docCtorIsChildFn": true,
            "divAppendCtorIsChildFn": true,
            "divCtorIsChildFn": true,
            "divProtoChainChildObj": true,
            "divStyleSetWorks": true,
            "divStyleMethodIsChildFn": true,
            "idbProtoIsChildObj": true,
            "idbOpenIsChildFn": true,
            "idbCmpIsChildFn": true,
            "lsErrIsolated": true,
        }),
        "P0-1 cross-origin / sandboxed isolation probe failed: {v}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn track_f2_xo_iframe_mobile_fireye_stealth_and_platform_parity() {
    use std::io::{Read, Write};

    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };

    // Serve a genuine cross-origin HTML iframe on an ephemeral localhost port.
    let child_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let child_port = child_listener.local_addr().unwrap().port();
    let parent_port = child_port.wrapping_add(1).max(1025);
    let parent_origin = format!("http://127.0.0.1:{parent_port}");
    let parent_url = format!("{parent_origin}/order/detail?id=999");

    let child_html = r##"<!doctype html><html><body><script>
        (async () => {
            const out = { err: null };
            try {
                // 1. WebAssembly.compileStreaming & instantiateStreaming
                out.wasmCompileType = typeof WebAssembly.compileStreaming;
                out.wasmInstType = typeof WebAssembly.instantiateStreaming;
                out.wasmCompileChildFn = WebAssembly.compileStreaming.constructor === Function;
                const minimalWasm = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
                const mod = await WebAssembly.compileStreaming(
                    Promise.resolve(new Response(minimalWasm, { headers: { 'Content-Type': 'application/wasm' } }))
                );
                const inst = await WebAssembly.instantiateStreaming(
                    new Response(minimalWasm, { headers: { 'Content-Type': 'application/wasm' } })
                );
                out.wasmCompileOk = mod instanceof WebAssembly.Module;
                out.wasmInstOk = Boolean(inst && inst.module instanceof WebAssembly.Module && inst.instance instanceof WebAssembly.Instance);

                // 2. 'ontouchstart' in window/document/div & assignment on mobile session
                out.touchInWin = 'ontouchstart' in window && 'ontouchmove' in window && 'ontouchend' in window && 'ontouchcancel' in window;
                out.touchInDoc = 'ontouchstart' in document;
                out.touchInDiv = 'ontouchstart' in document.createElement('div');
                out.touchInitNull = window.ontouchstart === null;
                let touchFired = 0;
                const touchFn = () => { touchFired++; };
                window.ontouchstart = touchFn;
                out.touchRoundTrip = window.ontouchstart === touchFn;
                window.dispatchEvent(new Event('touchstart'));
                out.touchDispatched = touchFired === 1;
                const tsDesc = Object.getOwnPropertyDescriptor(window, 'ontouchstart');
                out.touchGetterName = tsDesc && tsDesc.get ? tsDesc.get.name : '';
                out.touchGetterChildFn = Boolean(tsDesc && tsDesc.get && tsDesc.get.constructor === Function);

                // 3. document.hasFocus(), location.ancestorOrigins, document.referrer
                out.hasFocus = document.hasFocus();
                out.referrer = document.referrer;
                const ao = location.ancestorOrigins;
                out.aoTag = Object.prototype.toString.call(ao);
                out.aoLen = ao.length;
                out.ao0 = ao[0];
                out.aoItem0 = ao.item(0);
                out.aoItem1 = ao.item(1);
                out.aoContainsHit = ao.contains(ao[0]);
                out.aoContainsMiss = ao.contains('https://not-an-ancestor.invalid');
                out.aoStable = location.ancestorOrigins === ao;
                out.aoItemChildFn = ao.item.constructor === Function;

                // 4. Prototype chains, window instanceof Window/EventTarget, Function.prototype.toString & caching
                out.winInstWin = window instanceof Window;
                out.winInstET = window instanceof EventTarget;
                out.winProtoEq = Object.getPrototypeOf(window) === Window.prototype;
                out.winCtorChildFn = Window.constructor === Function;
                out.etProtoChainChildObj = Object.getPrototypeOf(EventTarget.prototype) === Object.prototype;
                out.touchEvChain =
                    Object.getPrototypeOf(TouchEvent.prototype) === UIEvent.prototype &&
                    Object.getPrototypeOf(UIEvent.prototype) === Event.prototype &&
                    Object.getPrototypeOf(Event.prototype) === Object.prototype;
                out.ptrEvChain =
                    Object.getPrototypeOf(PointerEvent.prototype) === MouseEvent.prototype &&
                    Object.getPrototypeOf(MouseEvent.prototype) === UIEvent.prototype;
                out.elemChain =
                    Object.getPrototypeOf(HTMLElement.prototype) === Element.prototype &&
                    Object.getPrototypeOf(Element.prototype) === Node.prototype &&
                    Object.getPrototypeOf(Node.prototype) === EventTarget.prototype;
                out.docChain = Object.getPrototypeOf(Document.prototype) === Node.prototype;
                const tev = new TouchEvent('touchstart');
                out.tevInstAndProto = tev instanceof TouchEvent && Object.getPrototypeOf(tev) === TouchEvent.prototype;
                const div = document.createElement('div');
                out.divInstAndProto = div instanceof HTMLDivElement && Object.getPrototypeOf(div) === HTMLDivElement.prototype;
                TouchEvent.prototype.__f2Pollute = 'child-only';

                const pq1 = navigator.permissions.query;
                const pq2 = navigator.permissions.query;
                out.pqStable = pq1 === pq2;
                out.pqToStr = Function.prototype.toString.call(pq1);
                let pqNonCtor = false;
                try { new pq1(); } catch (e) { pqNonCtor = e instanceof TypeError; }
                out.pqNonCtor = pqNonCtor;
                const iwDesc = Object.getOwnPropertyDescriptor(window, 'innerWidth');
                out.iwEnum = Boolean(iwDesc && iwDesc.enumerable);
                out.iwGetToStr = iwDesc && iwDesc.get ? Function.prototype.toString.call(iwDesc.get) : '';

                // 5. window.chrome, window.visualViewport, navigator.*, performance
                out.chromeNoRuntime = !('runtime' in window.chrome);
                out.chromeNoAppOnAndroid = !('app' in window.chrome);
                const lt1 = chrome.loadTimes();
                const csi1 = chrome.csi();
                await new Promise(r => setTimeout(r, 15));
                const lt2 = chrome.loadTimes();
                const csi2 = chrome.csi();
                out.ltStable = lt1.requestTime === lt2.requestTime && lt1.finishLoadTime === lt2.finishLoadTime;
                out.csiStable = csi1.startE === csi2.startE && csi1.onloadT === csi2.onloadT;
                out.vvInst = window.visualViewport instanceof VisualViewport && window.visualViewport instanceof EventTarget;
                out.vvDimsMatch = window.visualViewport.width === window.innerWidth && window.visualViewport.height === window.innerHeight;
                const bat = await navigator.getBattery();
                out.batInst = bat instanceof BatteryManager && bat instanceof EventTarget;
                out.batOwnKeys = Object.keys(bat).length;
                out.batLevel = bat.level;
                out.batCharging = bat.charging;
                const gp = navigator.getGamepads();
                out.gamepadsEmpty = Array.isArray(gp) && gp.length === 0;
                const reqNavProps = [
                    'bluetooth', 'gpu', 'hid', 'keyboard', 'mediaSession', 'presentation',
                    'serial', 'usb', 'xr', 'canShare', 'share', 'clearAppBadge', 'setAppBadge',
                    'getUserMedia', 'webkitGetUserMedia', 'requestMIDIAccess',
                    'requestMediaKeySystemAccess', 'getInstalledRelatedApps',
                    'registerProtocolHandler', 'unregisterProtocolHandler',
                ];
                out.navMissing = reqNavProps.filter(k => !(k in Navigator.prototype));
                out.perfInstET = performance instanceof Performance && performance instanceof EventTarget && Object.getPrototypeOf(Performance.prototype) === EventTarget.prototype;
                out.perfTimingTag = Object.prototype.toString.call(performance.timing);
                out.perfNavTag = Object.prototype.toString.call(performance.navigation);

                // 6. Mobile Android WebGL limits & XO WebGL extensions
                const cvs = document.createElement('canvas');
                out.cvsProtoEq = Object.getPrototypeOf(cvs) === HTMLCanvasElement.prototype;
                out.cvsGetCtxChildFn = cvs.getContext.constructor === Function;
                const gl = cvs.getContext('webgl');
                out.glProtoEq = Object.getPrototypeOf(gl) === WebGLRenderingContext.prototype;
                out.glProtoChainChildObj = Object.getPrototypeOf(Object.getPrototypeOf(gl)) === Object.prototype;
                out.glGetExtChildFn = gl.getExtension.constructor === Function;
                const dbg = gl.getExtension('WEBGL_debug_renderer_info');
                out.dbgTag = Object.prototype.toString.call(dbg);
                out.dbgProtoChildObj = Object.getPrototypeOf(Object.getPrototypeOf(dbg)) === Object.prototype;
                out.glRenderer = gl.getParameter(dbg.UNMASKED_RENDERER_WEBGL);
                out.glMaxVuv = gl.getParameter(gl.MAX_VERTEX_UNIFORM_VECTORS);
                out.glMaxTex = gl.getParameter(gl.MAX_TEXTURE_SIZE);
                const pts = gl.getParameter(gl.ALIASED_POINT_SIZE_RANGE);
                out.glPtsIsF32 = pts instanceof Float32Array;
                out.glPts = [pts[0], pts[1]];
                const vao = gl.getExtension('OES_vertex_array_object');
                out.vaoMethodToStr = vao ? Function.prototype.toString.call(vao.createVertexArrayOES) : '';
                out.vaoMethodChildFn = Boolean(vao && vao.createVertexArrayOES.constructor === Function);
                const spf = (p) => {
                    const r = gl.getShaderPrecisionFormat(gl.FRAGMENT_SHADER, p);
                    return [r.rangeMin, r.rangeMax, r.precision];
                };
                out.spfHF = spf(gl.HIGH_FLOAT);
                out.spfMF = spf(gl.MEDIUM_FLOAT);
                out.spfLF = spf(gl.LOW_FLOAT);
                out.spfHI = spf(gl.HIGH_INT);
                out.spfMI = spf(gl.MEDIUM_INT);
                out.spfLI = spf(gl.LOW_INT);
            } catch (e) {
                out.err = (e && e.stack) ? e.stack : String(e);
            }
            parent.postMessage({ kind: 'f2-probe', path: location.pathname, out }, '*');
        })();
    </script></body></html>"##;

    std::thread::spawn(move || {
        for _ in 0..4 {
            let Ok((mut stream, _)) = child_listener.accept() else {
                break;
            };
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                child_html.len(),
                child_html
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    rt.set_url(&parent_url);
    rt.set_user_agent(
        "Mozilla/5.0 (Linux; Android 14; Pixel 5) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/157.0.0.0 Mobile Safari/537.36",
    );

    let script = format!(
        r##"async () => {{
            const topBat = await navigator.getBattery();
            const reports = {{}};
            const waitAll = new Promise((resolve) => {{
                window.addEventListener('message', (ev) => {{
                    if (ev.data && ev.data.kind === 'f2-probe') {{
                        reports[ev.data.path] = ev.data.out;
                        if (Object.keys(reports).length >= 3) resolve();
                    }}
                }});
            }});
            const mk = (path, rp) => {{
                const f = document.createElement('iframe');
                f.style.width = '320px';
                f.style.height = '240px';
                if (rp) f.setAttribute('referrerpolicy', rp);
                f.src = 'http://127.0.0.1:{child_port}' + path;
                document.getElementById('slot').appendChild(f);
                return f;
            }};
            const fDef = mk('/default', '');
            mk('/unsafe', 'unsafe-url');
            mk('/noref', 'no-referrer');
            await Promise.race([waitAll, new Promise(r => setTimeout(r, 3000))]);
            // Verify detached same-origin iframe document.hasFocus() returns false.
            const so = document.createElement('iframe');
            so.srcdoc = '<!doctype html><body>ok</body>';
            document.getElementById('slot').appendChild(so);
            const soDoc = so.contentDocument;
            const soFocusAttached = soDoc.hasFocus();
            so.remove();
            const soFocusDetached = soDoc.hasFocus();
            void fDef;
            return {{
                topBatLevel: topBat.level,
                topBatCharging: topBat.charging,
                parentTouchPolluted: TouchEvent.prototype.__f2Pollute !== undefined,
                soFocusAttached,
                soFocusDetached,
                reports,
            }};
        }}"##
    );
    let v = rt
        .call_function_on_remote(&script, None, &[], true, true)
        .await
        .unwrap()
        .value
        .unwrap();

    assert_eq!(v["soFocusAttached"], true, "{v}");
    assert_eq!(v["soFocusDetached"], false, "{v}");

    assert_eq!(
        v["parentTouchPolluted"], false,
        "child mutated parent TouchEvent.prototype: {v}"
    );
    let rep = &v["reports"]["/default"];
    assert_eq!(rep["err"], serde_json::Value::Null, "child error: {rep}");
    // Group 1
    assert_eq!(rep["wasmCompileType"], "function", "{rep}");
    assert_eq!(rep["wasmInstType"], "function", "{rep}");
    assert_eq!(rep["wasmCompileChildFn"], true, "{rep}");
    assert_eq!(rep["wasmCompileOk"], true, "{rep}");
    assert_eq!(rep["wasmInstOk"], true, "{rep}");
    // Group 2
    assert_eq!(rep["touchInWin"], true, "{rep}");
    assert_eq!(rep["touchInDoc"], true, "{rep}");
    assert_eq!(rep["touchInDiv"], true, "{rep}");
    assert_eq!(rep["touchInitNull"], true, "{rep}");
    assert_eq!(rep["touchRoundTrip"], true, "{rep}");
    assert_eq!(rep["touchDispatched"], true, "{rep}");
    assert_eq!(rep["touchGetterName"], "get ontouchstart", "{rep}");
    assert_eq!(rep["touchGetterChildFn"], true, "{rep}");
    // Group 3
    assert_eq!(rep["hasFocus"], true, "{rep}");
    assert_eq!(
        rep["referrer"],
        format!("{parent_origin}/"),
        "default cross-origin referrer must be origin-only: {rep}"
    );
    assert_eq!(
        v["reports"]["/unsafe"]["referrer"], parent_url,
        "unsafe-url referrer must be full URL: {v}"
    );
    assert_eq!(
        v["reports"]["/noref"]["referrer"], "",
        "no-referrer must be empty: {v}"
    );
    assert_eq!(rep["aoTag"], "[object DOMStringList]", "{rep}");
    assert_eq!(rep["aoLen"], 1, "{rep}");
    assert_eq!(rep["ao0"], parent_origin, "{rep}");
    assert_eq!(rep["aoItem0"], parent_origin, "{rep}");
    assert_eq!(rep["aoItem1"], serde_json::Value::Null, "{rep}");
    assert_eq!(rep["aoContainsHit"], true, "{rep}");
    assert_eq!(rep["aoContainsMiss"], false, "{rep}");
    assert_eq!(rep["aoStable"], true, "{rep}");
    assert_eq!(rep["aoItemChildFn"], true, "{rep}");
    // Group 4
    assert_eq!(rep["winInstWin"], true, "{rep}");
    assert_eq!(rep["winInstET"], true, "{rep}");
    assert_eq!(rep["winProtoEq"], true, "{rep}");
    assert_eq!(rep["winCtorChildFn"], true, "{rep}");
    assert_eq!(rep["etProtoChainChildObj"], true, "{rep}");
    assert_eq!(rep["touchEvChain"], true, "{rep}");
    assert_eq!(rep["ptrEvChain"], true, "{rep}");
    assert_eq!(rep["elemChain"], true, "{rep}");
    assert_eq!(rep["docChain"], true, "{rep}");
    assert_eq!(rep["tevInstAndProto"], true, "{rep}");
    assert_eq!(rep["divInstAndProto"], true, "{rep}");
    assert_eq!(rep["pqStable"], true, "{rep}");
    assert!(
        rep["pqToStr"]
            .as_str()
            .is_some_and(|s| s.contains("function query()") && s.contains("[native code]")),
        "permissions.query toString lost name: {rep}"
    );
    assert_eq!(rep["pqNonCtor"], true, "{rep}");
    assert_eq!(rep["iwEnum"], true, "{rep}");
    assert!(
        rep["iwGetToStr"]
            .as_str()
            .is_some_and(|s| s.contains("function get innerWidth()") && s.contains("[native code]")),
        "innerWidth getter toString lost name: {rep}"
    );
    // Group 5
    assert_eq!(rep["chromeNoRuntime"], true, "{rep}");
    assert_eq!(rep["chromeNoAppOnAndroid"], true, "{rep}");
    assert_eq!(rep["ltStable"], true, "{rep}");
    assert_eq!(rep["csiStable"], true, "{rep}");
    assert_eq!(rep["vvInst"], true, "{rep}");
    assert_eq!(rep["vvDimsMatch"], true, "{rep}");
    assert_eq!(rep["batInst"], true, "{rep}");
    assert_eq!(rep["batOwnKeys"], 0, "{rep}");
    assert_eq!(rep["batLevel"], v["topBatLevel"], "{rep}");
    assert_eq!(rep["batCharging"], v["topBatCharging"], "{rep}");
    assert_eq!(rep["gamepadsEmpty"], true, "{rep}");
    assert_eq!(rep["navMissing"], serde_json::json!([]), "{rep}");
    assert_eq!(rep["perfInstET"], true, "{rep}");
    assert_eq!(rep["perfTimingTag"], "[object PerformanceTiming]", "{rep}");
    assert_eq!(rep["perfNavTag"], "[object PerformanceNavigation]", "{rep}");
    // Group 6
    assert_eq!(rep["cvsProtoEq"], true, "{rep}");
    assert_eq!(rep["cvsGetCtxChildFn"], true, "{rep}");
    assert_eq!(rep["glProtoEq"], true, "{rep}");
    assert_eq!(rep["glProtoChainChildObj"], true, "{rep}");
    assert_eq!(rep["glGetExtChildFn"], true, "{rep}");
    assert_eq!(rep["dbgTag"], "[object WebGLDebugRendererInfo]", "{rep}");
    assert_eq!(rep["dbgProtoChildObj"], true, "{rep}");
    let gl_r = rep["glRenderer"].as_str().unwrap_or("");
    assert!(
        gl_r.contains("Adreno") || gl_r.contains("Mali"),
        "expected mobile GPU renderer, got {gl_r}"
    );
    assert_eq!(rep["glMaxVuv"], 1024, "{rep}");
    assert!(
        rep["glMaxTex"] == 8192 || rep["glMaxTex"] == 16384,
        "unexpected mobile MAX_TEXTURE_SIZE: {rep}"
    );
    assert_eq!(rep["glPtsIsF32"], true, "{rep}");
    assert_eq!(rep["glPts"][0], 1.0, "{rep}");
    assert!(
        rep["glPts"][1] == 1023.0 || rep["glPts"][1] == 1024.0,
        "unexpected ALIASED_POINT_SIZE_RANGE: {rep}"
    );
    assert!(
        rep["vaoMethodToStr"].as_str().is_some_and(|s| s
            .contains("function createVertexArrayOES()")
            && s.contains("[native code]")),
        "OES_vertex_array_object method lost name: {rep}"
    );
    assert_eq!(rep["vaoMethodChildFn"], true, "{rep}");
    assert_eq!(rep["spfHF"], serde_json::json!([127, 127, 23]), "{rep}");
    assert_eq!(rep["spfMF"], serde_json::json!([15, 15, 10]), "{rep}");
    assert_eq!(rep["spfLF"], serde_json::json!([15, 15, 10]), "{rep}");
    assert_eq!(rep["spfHI"], serde_json::json!([31, 30, 0]), "{rep}");
    assert_eq!(rep["spfMI"], serde_json::json!([15, 14, 0]), "{rep}");
    assert_eq!(rep["spfLI"], serde_json::json!([7, 6, 0]), "{rep}");
}

#[tokio::test(flavor = "current_thread")]
async fn track_f2_xo_iframe_desktop_omits_touch_and_keeps_plugins_and_chrome_app() {
    let mut rt = setup_runtime(r#"<html><body><div id="slot"></div></body></html>"#);
    rt.set_url("https://desktop.example.test/page");

    let script = r##"async () => {
        const msg = new Promise(resolve => {
            window.addEventListener('message', e => {
                if (e.data && e.data.kind === 'f2-desktop') resolve(e.data.out);
            });
        });
        const f = document.createElement('iframe');
        f.setAttribute('sandbox', 'allow-scripts');
        f.srcdoc = `<!doctype html><script>
            const p0 = navigator.plugins[0];
            const m0 = navigator.mimeTypes[0];
            parent.postMessage({
                kind: 'f2-desktop',
                out: {
                    touchInWin: 'ontouchstart' in window,
                    touchInDoc: 'ontouchstart' in document,
                    chromeNoRuntime: !('runtime' in window.chrome),
                    chromeHasApp: Boolean(window.chrome.app && window.chrome.app.isInstalled === false),
                    pluginsLen: navigator.plugins.length,
                    mimesLen: navigator.mimeTypes.length,
                    p0Inst: p0 instanceof Plugin,
                    p0Item0Inst: p0 && p0[0] instanceof MimeType,
                    p0OwnName: p0 ? Object.prototype.hasOwnProperty.call(p0, 'name') : true,
                    pProtoNameGetter: Boolean(Object.getOwnPropertyDescriptor(Plugin.prototype, 'name')?.get),
                    m0EnabledPlugEq: m0 && m0.enabledPlugin === p0,
                }
            }, '*');
        </script>`;
        document.getElementById('slot').appendChild(f);
        return await Promise.race([msg, new Promise(r => setTimeout(() => r({ timeout: true }), 2000))]);
    }"##;
    let v = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap()
        .value
        .unwrap();
    assert_eq!(v["touchInWin"], false, "{v}");
    assert_eq!(v["touchInDoc"], false, "{v}");
    assert_eq!(v["chromeNoRuntime"], true, "{v}");
    assert_eq!(v["chromeHasApp"], true, "{v}");
    assert_eq!(v["pluginsLen"], 5, "{v}");
    assert_eq!(v["mimesLen"], 2, "{v}");
    assert_eq!(v["p0Inst"], true, "{v}");
    assert_eq!(v["p0Item0Inst"], true, "{v}");
    assert_eq!(v["p0OwnName"], false, "{v}");
    assert_eq!(v["pProtoNameGetter"], true, "{v}");
    assert_eq!(v["m0EnabledPlugEq"], true, "{v}");
}
