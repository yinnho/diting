//! Worker/SharedWorker/MessagePort/broadcast/SW 注册/websocket
use super::common::setup_runtime;

#[test]
fn test_issue_81_service_worker_event_target() {
    // X's bootstrap does `navigator.serviceWorker?.addEventListener(...)`.
    // `?.` only guards null/undefined — a truthy container without the
    // EventTarget methods throws TypeError and the page renders its
    // failure branch ("Something went wrong") while the network face is
    // fine. The container must be a functioning EventTarget (issue #81).
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
        .evaluate(
            r#"
            var sw = navigator.serviceWorker;
            var booted = true;
            try { sw?.addEventListener('message', function () {}); } catch (e) { booted = false; }
            return [
                typeof sw,
                typeof sw.addEventListener,
                typeof sw.removeEventListener,
                typeof sw.dispatchEvent,
                typeof sw.register,
                typeof sw.getRegistration,
                typeof sw.getRegistrations,
                booted,
                sw.dispatchEvent(new Event('x')),
                sw.addEventListener.toString().indexOf('[native code]') !== -1,
            ];
        "#,
        )
        .unwrap();
    assert_eq!(
        result,
        serde_json::json!([
            "object", "function", "function", "function", "function", "function", "function",
            // dispatchEvent of an unhandled event returns true in Chrome (the container is a real EventTarget since M4 knife 49)
            true, true, true,
        ]),
        "serviceWorker container must survive X's optional-chained addEventListener"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_issue_83_sw_register_resolves_registration() {
    // Pages chain off register(): `register('/sw.js').then(reg => reg.scope)`.
    // The old stub resolved undefined, so the .scope read threw — xhs logs
    // it as "Service Worker registration failed: Cannot read properties of
    // undefined (reading 'scope')" (issue #83). register/ready must resolve
    // a registration-shaped object; getRegistration keeps resolving
    // undefined — nothing ever registered, and a lie there pushes pages
    // into the has-registration branch.
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://www.xiaohongshu.com/explore");
    rt.evaluate(
        // (P7) register follows the script fetch now — stub it ok+JS so
        // this test keeps pinning the RESOLVE face (scope math + shape).
        "globalThis.__fetch = globalThis.fetch;
             globalThis.fetch = function () {
               return Promise.resolve({ ok: true, status: 200,
                 headers: { get: function () { return 'application/javascript'; } } });
             };
             globalThis.__out = {};
             navigator.serviceWorker.register('/sw.js').then(function (reg) {
               __out.scope = reg.scope;
               __out.viaCache = reg.updateViaCache;
               __out.activeNull = reg.active === null;
               __out.methods = typeof reg.update === 'function'
                 && typeof reg.unregister === 'function'
                 && typeof reg.addEventListener === 'function';
               return reg.unregister();
             }).then(function (v) { __out.unreg = v; });
             navigator.serviceWorker.register('sw.js', { scope: '/im/' })
               .then(function (reg) { __out.optScope = reg.scope; });
             navigator.serviceWorker.ready
               .then(function (reg) { __out.readyScope = reg.scope; });
             navigator.serviceWorker.getRegistration()
               .then(function (r) { __out.getReg = (r === undefined); });",
    )
    .unwrap();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), rt.run_event_loop()).await;
    let out = rt.evaluate("globalThis.__out").unwrap();
    assert_eq!(
        out,
        serde_json::json!({
            "scope": "https://www.xiaohongshu.com/",
            "viaCache": "imports",
            "activeNull": true,
            "methods": true,
            "unreg": true,
            // register('sw.js', {scope:'/im/'}) on /explore: script
            // resolves against the page dir, scope against the option.
            "optScope": "https://www.xiaohongshu.com/im/",
            "readyScope": "https://www.xiaohongshu.com/",
            "getReg": true,
        }),
        "register/ready resolve registration-shaped objects; getRegistration stays undefined"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn sw_register_reject_faces_p7() {
    // (300015 P7) ark registers a service worker whose script 404s on the
    // CDN; real Chrome REJECTS the register() promise and the app swallows
    // it. Our unconditional resolve was a one-line bot check. Chrome truth
    // (CDP 155, 10-15): !ok -> TypeError "A bad HTTP response code…",
    // non-JS MIME -> SecurityError "unsupported MIME type", cross-origin
    // script -> SecurityError origin mismatch before any fetch. ok+JS
    // keeps resolving the stub registration.
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://ark.xiaohongshu.com/ark");
    rt.evaluate(
            "globalThis.__out = {};
             function stubFetch(status, ct) {
               globalThis.fetch = function () {
                 return Promise.resolve({ ok: status >= 200 && status < 300, status: status,
                   headers: { get: function () { return ct; } } });
               };
             }
             // 404 + application/xml (the live ark SW URL shape)
             stubFetch(404, 'application/xml');
             navigator.serviceWorker.register('/service-worker?hash=1792046827315').then(
               function () { __out.a = 'RESOLVED'; },
               function (e) { __out.a = e.name + '|' + e.message; });
             // 200 + text/html (customer-origin SPA fallback shape)
             stubFetch(200, 'text/html');
             navigator.serviceWorker.register('/sw.js').then(
               function () { __out.b = 'RESOLVED'; },
               function (e) { __out.b = e.name + '|' + e.message; });
             // cross-origin script: rejects before fetch (stub stays armed,
             // proving no fetch happened)
             var fetched = false;
             globalThis.fetch = function () { fetched = true; return Promise.resolve({ ok: true }); };
             navigator.serviceWorker.register('https://other.example/sw.js').then(
               function () { __out.c = 'RESOLVED'; },
               function (e) { __out.c = e.name + '|' + e.message; });
             __out.noFetch = String(!fetched);
             // ok + JS MIME -> resolves with scope
             stubFetch(200, 'application/javascript');
             navigator.serviceWorker.register('/real-sw.js').then(
               function (reg) { __out.d = 'RESOLVED|' + reg.scope; },
               function (e) { __out.d = e.name + '|' + e.message; });",
        )
        .unwrap();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), rt.run_event_loop()).await;
    let out = rt.evaluate("globalThis.__out").unwrap();
    let m = out.as_object().unwrap();
    let get = |k: &str| m.get(k).unwrap().as_str().unwrap().to_string();
    assert_eq!(
        get("a"),
        "TypeError|Failed to register a ServiceWorker for scope ('https://ark.xiaohongshu.com/') \
             with script ('https://ark.xiaohongshu.com/service-worker?hash=1792046827315'): \
             A bad HTTP response code (404) was received when fetching the script."
    );
    assert_eq!(
        get("b"),
        "SecurityError|Failed to register a ServiceWorker for scope ('https://ark.xiaohongshu.com/') \
             with script ('https://ark.xiaohongshu.com/sw.js'): \
             The script has an unsupported MIME type ('text/html')."
    );
    assert_eq!(
        get("c"),
        "SecurityError|Failed to register a ServiceWorker: The origin of the provided scriptURL \
             ('https://other.example') does not match the current origin ('https://ark.xiaohongshu.com')."
    );
    assert_eq!(
        get("noFetch"),
        "true",
        "cross-origin rejects before fetching"
    );
    assert_eq!(
        get("d"),
        "RESOLVED|https://ark.xiaohongshu.com/",
        "ok+JS MIME keeps resolving the stub registration"
    );
}

// importScripts() was a silent no-op stub: Yahoo Finance's worker imports
// protobuf at startup, got `undefined` instead, and the SDK died to a
// TypeError pages could not see (obscura#827 family). The worker source
// executes synchronously inside new Function, so imports cannot be
// fetched at call time — they are preloaded from string-literal targets
// in the source, then replayed from cache via indirect eval, which puts
// top-level `var` in the global lexical scope the Function-wrapped body
// can see (a plain `var` assignment would also work, but declarations
// would not — pin the declaration semantics).
#[tokio::test(flavor = "current_thread")]
async fn worker_import_scripts_expose_declarations_to_worker_body() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
            .evaluate_remote(
                r#"new Promise((resolve, reject) => {
                    const body = "importScripts('data:text/javascript,var%20pbVersion=42');" +
                        "self.onmessage = function(e) { self.postMessage(pbVersion + '|' + typeof window); };";
                    const w = new Worker(URL.createObjectURL(new Blob([body])));
                    w.onerror = e => reject(new Error('worker error: ' + e.message));
                    w.onmessage = e => resolve(e.data);
                    w.postMessage('go');
                })"#,
                true,
                true,
            )
            .await
            .unwrap();
    assert_eq!(result.value.unwrap(), serde_json::json!("42|undefined"));
}

// #98: importScripts replays through the page realm (so declarations
// persist), which exposed the page's MutationObserver to PDD's wheel —
// its bundled scheduler picked the DOM branch and died on
// document.createTextNode. The replay window must mask the
// main-thread-only family like a Chrome worker global, and restore the
// page faces afterwards.
#[tokio::test(flavor = "current_thread")]
async fn worker_import_scripts_see_no_dom_globals() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
            .evaluate_remote(
                r#"new Promise((resolve, reject) => {
                    const imp = "var __domProbe = [typeof MutationObserver, typeof document, typeof window,"
                        + " typeof localStorage, typeof Promise, typeof Math].join('|');";
                    const url = 'data:text/javascript;base64,' + btoa(imp);
                    const body = "importScripts(" + JSON.stringify(url) + ");"
                        + "self.onmessage = function(e) { self.postMessage(__domProbe); };";
                    const w = new Worker(URL.createObjectURL(new Blob([body])));
                    w.onerror = e => reject(new Error('worker error: ' + e.message));
                    w.onmessage = e => resolve([e.data,
                        typeof MutationObserver, typeof document, typeof window].join('#'));
                    w.postMessage('go');
                    setTimeout(() => reject(new Error('no reply')), 2000);
                })"#,
                true,
                true,
            )
            .await
            .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!(
            "undefined|undefined|undefined|undefined|function|object#function#object#object"
        ),
        "imports see Chrome-worker reality; the page global is fully restored after the replay"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn worker_import_scripts_failed_target_fires_error_event() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
        .evaluate_remote(
            r#"new Promise((resolve) => {
                    const body = "importScripts('data:text/javascript;base64,!!!!');" +
                        "self.onmessage = function(e) { self.postMessage('unreached'); };";
                    const w = new Worker(URL.createObjectURL(new Blob([body])));
                    w.onerror = e => resolve('err|' + e.message);
                    w.onmessage = e => resolve('msg|' + e.data);
                    w.postMessage('go');
                })"#,
            true,
            true,
        )
        .await
        .unwrap();
    let msg = result.value.unwrap();
    let msg = msg.as_str().unwrap();
    assert!(
        msg.starts_with("err|"),
        "worker delivered instead of erroring: {msg}"
    );
    assert!(
        msg.contains("failed to load"),
        "error lost the importScripts origin: {msg}"
    );
}

#[test]
fn worker_import_url_extraction_skips_dynamic_arguments() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
            .evaluate(
                r#"return globalThis.__ditingWorkerImportUrls(
                    "importScripts('a.js', \"b.js\"); importScripts(runtimePath); importScripts()")"#,
            )
            .unwrap();
    assert_eq!(result, serde_json::json!(["a.js", "b.js"]));
}

// A bare `onmessage = fn` (no self. prefix) inside the worker body must
// land on the worker scope, not create window.onmessage — the plain
// Function wrapper let the assignment fall through to the page global
// and the worker never received anything (obscura#867 family).
#[tokio::test(flavor = "current_thread")]
async fn worker_bare_onmessage_assignment_receives_messages() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
        .evaluate_remote(
            r#"new Promise((resolve, reject) => {
                    const before = globalThis.onmessage;
                    const body = "onmessage = function(e) { postMessage('bare|' + e.data); };";
                    const w = new Worker(URL.createObjectURL(new Blob([body])));
                    w.onerror = e => reject(new Error('worker error: ' + e.message));
                    w.onmessage = e => resolve([e.data, globalThis.onmessage === before]);
                    w.postMessage('go');
                })"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!(["bare|go", true]),
        "bare onmessage works and leaves the page global untouched"
    );
}

// #213: the SharedWorker stub swallowed every port.postMessage and never
// replied. 抖店's sif-dxs security layer builds its request-signing channel
// on exactly this shape (self.onconnect → event.ports[0] → port.start(),
// then every page request waits on it), so the page boot died on the SDK's
// own timeout with a blank screen. Messages posted before the script
// attached its handler must be buffered, not dropped.
#[tokio::test(flavor = "current_thread")]
async fn shared_worker_port_roundtrips_messages() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
            .evaluate_remote(
                r#"new Promise((resolve, reject) => {
                    const body = "self.onconnect = function(e) {"
                        + "  const p = e.ports[0];"
                        + "  p.onmessage = function(ev) { p.postMessage('sw|' + ev.data); };"
                        + "  p.start();"
                        + "};";
                    const w = new SharedWorker(URL.createObjectURL(new Blob([body])), 'probe');
                    const got = [];
                    w.port.onmessage = e => { got.push(e.data); if (got.length === 2) resolve(got); };
                    w.port.postMessage('a');
                    w.port.postMessage('b');
                    setTimeout(() => reject(new Error('no reply: ' + JSON.stringify(got))), 2000);
                })"#,
                true,
                true,
            )
            .await
            .unwrap();
    assert_eq!(result.value.unwrap(), serde_json::json!(["sw|a", "sw|b"]));
}

// Window timer functions are native-shaped ("Illegal invocation" for a
// foreign receiver). A worker script runs under with(self), so its bare
// setTimeout/setInterval calls arrive with the worker scope as receiver —
// that must stay legal. 抖店's sif-dxs worker calls setInterval at boot;
// the receiver check broke it and the page never got past its skeleton.
#[tokio::test(flavor = "current_thread")]
async fn shared_worker_scope_can_call_window_timers() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
            .evaluate_remote(
                r#"new Promise((resolve, reject) => {
                    const body = "var ticks = 0;"
                        + "var iv = setInterval(function() { ticks++; if (ticks === 2) clearInterval(iv); }, 5);"
                        + "setTimeout(function() {}, 1);"
                        + "self.onconnect = function(e) {"
                        + "  const p = e.ports[0];"
                        + "  p.onmessage = function() { setTimeout(function() { p.postMessage('ticks=' + ticks); }, 60); };"
                        + "  p.start();"
                        + "};";
                    const w = new SharedWorker(URL.createObjectURL(new Blob([body])), 'timers');
                    w.port.onmessage = e => resolve(e.data);
                    w.port.postMessage('go');
                    setTimeout(() => reject(new Error('worker timers broke')), 2000);
                })"#,
                true,
                true,
            )
            .await
            .unwrap();
    assert_eq!(result.value.unwrap(), serde_json::json!("ticks=2"));
}

// #98: the with(self) wrapper only shadows names the scope object
// carries — everything else fell through to the page realm, so PDD's
// sharedWorker polyfill saw the page's MutationObserver, picked its DOM
// scheduling branch (document.createTextNode on a text node) and died.
// Chrome workers have no DOM at all: those names must read undefined,
// while genuine worker globals keep resolving.
#[tokio::test(flavor = "current_thread")]
async fn shared_worker_scope_masks_main_thread_globals() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
            .evaluate_remote(
                r#"new Promise((resolve, reject) => {
                    const body = "self.onconnect = function(e) {"
                        + "  const p = e.ports[0];"
                        + "  const probe = [typeof globalThis.MutationObserver, typeof globalThis.document,"
                        + "    typeof globalThis.window].join('|');"
                        + "  p.onmessage = function() {"
                        + "    p.postMessage(probe + '|' + [typeof MutationObserver, typeof document, typeof window,"
                        + "      typeof HTMLElement, typeof localStorage, typeof Promise, typeof Math].join('|'));"
                        + "  };"
                        + "  p.start();"
                        + "};";
                    const w = new SharedWorker(URL.createObjectURL(new Blob([body])), 'mask');
                    w.port.onmessage = e => resolve(e.data);
                    w.port.postMessage('x');
                    setTimeout(() => reject(new Error('no reply')), 2000);
                })"#,
                true,
                true,
            )
            .await
            .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!(
            "undefined|undefined|undefined|undefined|undefined|undefined|undefined|undefined|function|object"
        ),
        "DOM names read undefined in the worker scope — bare names and globalThis reads during the synchronous dispatch — while real globals still fall through"
    );
}

// #98: BroadcastChannel delivers as a task to every OTHER open channel
// of the same name, payload structured-cloned per receiver — the old
// postMessage(){} stub hung PDD's titan handshake (replyStatus over
// BroadcastChannel('WebSocketChannel')) and with it mms goods_list.
#[tokio::test(flavor = "current_thread")]
async fn broadcast_channel_delivers_cloned_tasks() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
            .evaluate_remote(
                r#"new Promise((resolve, reject) => {
                    const a1 = new BroadcastChannel('bus');
                    const a2 = new BroadcastChannel('bus');
                    const a3 = new BroadcastChannel('bus');
                    const b1 = new BroadcastChannel('other');
                    const events = [];
                    a2.onmessage = e => { events.push('a2:' + e.data.v + ':' + (e.target === a2)); e.data.v = 'mutated'; };
                    a3.onmessage = e => events.push('a3:' + e.data.v);
                    b1.onmessage = e => events.push('b1:' + e.data.v);
                    a1.onmessage = e => events.push('self:' + e.data.v);
                    a1.postMessage({ v: 'hello' });
                    a1.postMessage({ v: 'second' });
                    setTimeout(() => {
                        a1.close();
                        let threw = '';
                        try { a1.postMessage({ v: 'x' }); } catch (err) { threw = err.name; }
                        a2.close(); a3.close(); b1.close();
                        resolve(events.join('|') + '#' + threw);
                    }, 300);
                    setTimeout(() => reject(new Error('no delivery: ' + JSON.stringify(events))), 2000);
                })"#,
                true,
                true,
            )
            .await
            .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!("a2:hello:true|a3:hello|a2:second:true|a3:second#InvalidStateError"),
        "delivery reaches the same-named channel only, as a task, with per-receiver clones (a2's mutation never reaches a3); postMessage after close throws InvalidStateError"
    );
}

// #98: the PDD topology — a SharedWorker replies through
// BroadcastChannel, not through the port. The page listens on the bus
// and only then posts createSocket on the port.
#[tokio::test(flavor = "current_thread")]
async fn shared_worker_replies_via_broadcast_channel() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
            .evaluate_remote(
                r#"new Promise((resolve, reject) => {
                    const bus = new BroadcastChannel('WebSocketChannel');
                    const body = "self.onconnect = function(e) {"
                        + "  const p = e.ports[0];"
                        + "  const bc = new BroadcastChannel('WebSocketChannel');"
                        + "  p.onmessage = function(ev) {"
                        + "    if (ev.data.type !== 'queryStatus') return;"
                        + "    bc.postMessage({ type: 'replyStatus', data: { uniqueId: ev.data.data.uniqueId } });"
                        + "  };"
                        + "  p.start();"
                        + "};";
                    const w = new SharedWorker(URL.createObjectURL(new Blob([body])), 'bc');
                    w.port.start();
                    bus.onmessage = e => {
                        bus.close();
                        resolve(e.data.type + ':' + e.data.data.uniqueId);
                    };
                    w.port.postMessage({ type: 'queryStatus', data: { uniqueId: 'u1' } });
                    setTimeout(() => reject(new Error('no bus reply')), 2000);
                })"#,
                true,
                true,
            )
            .await
            .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!("replyStatus:u1"),
        "the worker's BroadcastChannel post reaches the page-side listener — same name, cross-context"
    );
}

// Same (url, name) is ONE shared script instance, not one copy per
// construction: its connect counter advances across both clients. The id
// is captured at connect time — reading the shared self.__n at reply time
// would give 2 to both clients whether or not they share a scope, so it
// could not tell sharing from not-sharing.
#[tokio::test(flavor = "current_thread")]
async fn shared_worker_same_key_shares_one_instance() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
        .evaluate_remote(
            r#"new Promise((resolve, reject) => {
                    const body = "self.__n = 0;"
                        + "self.onconnect = function(e) {"
                        + "  const id = ++self.__n;"
                        + "  const p = e.ports[0];"
                        + "  p.onmessage = function() { p.postMessage(id); };"
                        + "};";
                    const u = URL.createObjectURL(new Blob([body]));
                    const a = new SharedWorker(u, 'shared');
                    const b = new SharedWorker(u, 'shared');
                    const seen = [];
                    const done = v => { seen.push(v); if (seen.length === 2) resolve(seen); };
                    a.port.onmessage = e => done(e.data);
                    b.port.onmessage = e => done(e.data);
                    a.port.postMessage('x');
                    b.port.postMessage('x');
                    setTimeout(() => reject(new Error('no reply: ' + JSON.stringify(seen))), 2000);
                })"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!([1, 2]),
        "both clients must reach the same scope"
    );
}

// A different name is a different instance, so neither client sees the
// other's connects.
#[tokio::test(flavor = "current_thread")]
async fn shared_worker_distinct_names_are_distinct_instances() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
        .evaluate_remote(
            r#"new Promise((resolve, reject) => {
                    const body = "self.__n = 0;"
                        + "self.onconnect = function(e) {"
                        + "  const id = ++self.__n;"
                        + "  const p = e.ports[0];"
                        + "  p.onmessage = function() { p.postMessage(id); };"
                        + "};";
                    const u = URL.createObjectURL(new Blob([body]));
                    const a = new SharedWorker(u, 'one');
                    const b = new SharedWorker(u, 'two');
                    const seen = [];
                    const done = v => { seen.push(v); if (seen.length === 2) resolve(seen); };
                    a.port.onmessage = e => done(e.data);
                    b.port.onmessage = e => done(e.data);
                    a.port.postMessage('x');
                    b.port.postMessage('x');
                    setTimeout(() => reject(new Error('no reply: ' + JSON.stringify(seen))), 2000);
                })"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(result.value.unwrap(), serde_json::json!([1, 1]));
}

// MessagePort queues messages until start() or an onmessage setter enables
// delivery; addEventListener('message') alone leaves the port unstarted per
// HTML §9.4.2, and start() flushes buffered messages to listeners.
#[tokio::test(flavor = "current_thread")]
async fn message_port_buffers_until_start_and_supports_listeners() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
        .evaluate_remote(
            r#"new Promise((resolve) => {
                    const ch = new MessageChannel();
                    const got = [];
                    ch.port2.addEventListener('message', e => got.push(e.data));
                    ch.port1.postMessage('one');
                    ch.port1.postMessage('two');
                    setTimeout(() => {
                        const beforeStart = got.slice();
                        ch.port2.start();
                        setTimeout(() => resolve([
                            beforeStart,
                            got,
                            ch.port1 instanceof MessagePort,
                            ch.port2 instanceof MessagePort,
                        ]), 50);
                    }, 30);
                })"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!([[], ["one", "two"], true, true])
    );
}

// Anti-fraud SDKs probe the worker's HTTP surface before using it and
// bail with "no supported http request object" when it is bare. fetch is
// on the synthetic scope; XMLHttpRequest resolves through to the shared
// realm's constructor — pin all three readable by bare identifier
// (obscura#851 family).
#[tokio::test(flavor = "current_thread")]
async fn worker_scope_exposes_http_request_surface() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
            .evaluate_remote(
                r#"new Promise((resolve, reject) => {
                    const body = "onmessage = function(e) { postMessage(typeof fetch + '|' + typeof XMLHttpRequest + '|' + typeof Request); };";
                    const w = new Worker(URL.createObjectURL(new Blob([body])));
                    w.onerror = e => reject(new Error('worker error: ' + e.message));
                    w.onmessage = e => resolve(e.data);
                    w.postMessage('go');
                })"#,
                true,
                true,
            )
            .await
            .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!("function|function|function")
    );
}

// A real worker executes its top-level script the moment the source
// lands — collectors that only set up timers/probes and never wait for
// a parent message must still run. The old flow deferred the whole body
// to the first postMessage, so message-less workers never booted
// (obscura#851 family).
#[tokio::test(flavor = "current_thread")]
async fn worker_top_level_runs_without_any_postmessage() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
        .evaluate_remote(
            r#"new Promise((resolve, reject) => {
                    const body = "postMessage('booted');";
                    const w = new Worker(URL.createObjectURL(new Blob([body])));
                    w.onerror = e => reject(new Error('worker error: ' + e.message));
                    w.onmessage = e => resolve(e.data);
                })"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(result.value.unwrap(), serde_json::json!("booted"));
}

/// Upstream obscura #704: postMessage's targetOrigin argument must gate
/// delivery — '*' or a matching origin delivers, a mismatched origin
/// drops silently (browsers never throw), '/' requires same-origin with
/// the calling document. The pre-fix wrappers delivered unconditionally,
/// leaking caller-restricted payloads to whatever frame was targeted.
#[tokio::test(flavor = "current_thread")]
async fn test_post_message_target_origin_gates_delivery() {
    let mut rt = setup_runtime(
        "<html><body><iframe src=\"https://frame.example/widget\"></iframe></body></html>",
    );
    rt.set_url("https://sender.example/app");

    // One async eval drives all three gates on the target iframe window while
    // also verifying parent `window` never receives child-targeted messages:
    // mismatched targetOrigin drops silently, matching origin delivers with
    // sender origin + WindowProxy source, and '*' wildcard delivers.
    let result = rt
        .evaluate_remote_outcome_privileged(
            "(async function(){ \
                window.__parentLeak = []; \
                window.addEventListener('message', function(e){ window.__parentLeak.push(e.data) }); \
                const ifr = document.querySelector('iframe'); \
                const w = ifr.contentWindow; \
                const ifrWin = globalThis.__diting_cdp.iframeHandles(ifr, true).win; \
                ifrWin.addEventListener('message', function(e){ \
                    window.__leak = window.__leak || []; \
                    let blocked = false; \
                    try { void e.source.document; } catch (err) { blocked = err && err.name === 'SecurityError'; } \
                    window.__leak.push(e.data + '@' + e.origin + ':' + (e.source === ifrWin.parent && blocked)); \
                }); \
                window.__leak = []; \
                w.postMessage('secret', 'https://trusted.example'); \
                await new Promise(r => setTimeout(r, 20)); \
                const afterMismatch = window.__leak.slice(); \
                w.postMessage('hello', 'https://frame.example'); \
                await new Promise(r => setTimeout(r, 20)); \
                const afterMatch = window.__leak.slice(); \
                w.postMessage('wild', '*'); \
                await new Promise(r => setTimeout(r, 20)); \
                return [afterMismatch, afterMatch, window.__leak.slice(), window.__parentLeak]; \
            })()",
            true,
            true,
            2_000,
            None,
            crate::runtime::EvalInput::Forgiving,
        )
        .await
        .unwrap()
        .info;
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!([
            [],
            ["hello@https://sender.example:true"],
            [
                "hello@https://sender.example:true",
                "wild@https://sender.example:true"
            ],
            []
        ])
    );
}

/// Same-origin '/' targetOrigin delivers on a same-origin frame and the
/// self-targeted window.postMessage(path) honors the same gate.
#[tokio::test(flavor = "current_thread")]
async fn test_post_message_same_origin_slash_and_self_gate() {
    let mut rt = setup_runtime(
        "<html><body><iframe src=\"http://example.com/frame\"></iframe></body></html>",
    );
    rt.set_url("http://example.com/test");

    // '/': iframe origin equals page origin → deliver to iframe window.
    // Self-targeted with mismatched explicit origin → drop.
    // Self-targeted matching origin → deliver to main window.
    rt.evaluate(
            "(function(){ \
                window.__got = []; \
                window.__frameGot = []; \
                window.addEventListener('message', function(e){ window.__got.push(e.data) }); \
                const fw = document.querySelector('iframe').contentWindow; \
                fw.addEventListener('message', function(e){ window.__frameGot.push(e.data + '@' + e.origin) }); \
                fw.postMessage('same-origin', '/'); \
                postMessage('self-mismatch', 'https://other.example'); \
                postMessage('self-ok', 'http://example.com'); \
            })()",
        )
        .unwrap();

    let got = rt
        .evaluate_remote(
            "new Promise(r => setTimeout(() => r([window.__frameGot, window.__got]), 50))",
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        got.value.unwrap(),
        serde_json::json!([["same-origin@http://example.com"], ["self-ok"]])
    );
}

/// #161 / obscura#1038 family: send() while CONNECTING buffers (Chrome
/// semantics) instead of throwing InvalidStateError — the queued frames
/// flush in order once the handshake completes, and bufferedAmount
/// tracks the queued bytes until then.
#[allow(clippy::await_holding_lock)] // the env guard must span the await — that's the serialization
#[tokio::test(flavor = "current_thread")]
async fn websocket_send_buffers_while_connecting() {
    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        use futures_util::StreamExt;
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream)
            .await
            .expect("ws handshake");
        let mut got = Vec::new();
        // Read until both queued frames arrive or the peer stalls.
        while got.len() < 2 {
            match tokio::time::timeout(std::time::Duration::from_secs(10), ws.next()).await {
                Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Text(t)))) => got.push(t),
                Ok(Some(Ok(_))) => continue,
                _ => break,
            }
        }
        got
    });

    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url(&format!("http://127.0.0.1:{}/page", port));
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                    const ws = new WebSocket('ws://127.0.0.1:__PORT__/');
                    let sent = 'no-throw';
                    try { ws.send('early-1'); } catch (e) { sent = 'throw:' + e.name; }
                    await new Promise((res) => { ws.onopen = res; ws.onerror = res; });
                    const openState = ws.readyState;
                    ws.send('early-1');
                    ws.send('early-2');
                    const syncBuffered = ws.bufferedAmount;
                    await new Promise((res) => setTimeout(res, 0));
                    return { sent, state: openState, syncBuffered, after: ws.bufferedAmount };
                }"#
            .replace("__PORT__", &port.to_string())
            .as_str(),
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();

    let v = result.value.unwrap();
    assert_eq!(
        v["sent"],
        serde_json::json!("throw:InvalidStateError"),
        "send at CONNECTING must throw InvalidStateError per WHATWG WebSocket"
    );
    assert_eq!(v["state"], serde_json::json!(1), "open resolved");
    assert_eq!(
        v["syncBuffered"],
        serde_json::json!(14),
        "bufferedAmount increases synchronously on send()"
    );
    assert_eq!(
        v["after"],
        serde_json::json!(0),
        "bufferedAmount drains asynchronously on next event-loop turn"
    );

    let got = server.await.unwrap();
    assert_eq!(
        got,
        vec!["early-1".to_string(), "early-2".to_string()],
        "frames arrive in order after open"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_message_delivery_waits_for_dispatch_window() {
    // MessageChannel delivery must never fire inside a synchronous event
    // dispatch. The op_sleep continuation a post resolves to is a
    // microtask that lands at the next op checkpoint — routinely inside
    // a listener on heavy pages. React 16's scheduler re-entered its own
    // commit that way and threw #327 ("This root is already working"),
    // after which the root stopped committing anything (taobao publish
    // form frozen: every setState queued forever).
    let mut rt = setup_runtime("<html><body></body></html>");
    let script = r#"() => {
            const log = [];
            const ch = new MessageChannel();
            ch.port1.onmessage = () => log.push('msg@' + globalThis.__phase);
            let phase = 'start';
            globalThis.__phase = 'start';
            globalThis.__log = log;
            document.addEventListener('ping', () => {
                ch.port2.postMessage('x');      // due immediately, but the dispatch window is open
                setTimeout(() => {}, 0);        // an op checkpoint inside the listener
                phase = 'in-dispatch';
                globalThis.__phase = phase;
            });
            document.dispatchEvent(new Event('ping'));
            globalThis.__phase = 'after-dispatch';
            return new Promise((resolve) => {
                setTimeout(() => resolve({ log: globalThis.__log.slice() }), 30);
            });
        }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    let log = v["log"].as_array().unwrap();
    assert_eq!(log.len(), 1, "message delivered exactly once: {:?}", log);
    assert_eq!(
        log[0], "msg@after-dispatch",
        "delivery must wait for the dispatch window to close: {:?}",
        log
    );
}

/// #237: a MessageChannel arm is a macrotask; a severed op chain means
/// its closure never runs. Splicing the queued closure out of `_mtQueue`
/// is the deterministic stand-in for that loss (observed live on fxg:
/// React 18's scheduler latches `isMessageLoopScheduled` on its first
/// post, so one lost delivery wedges every later async update — the
/// doudian upload stuck at 上传中1%). After the stall window the sweep
/// must re-arm and deliver exactly once, with clean bookkeeping.
#[tokio::test(flavor = "current_thread")]
async fn test_port_stalled_message_recovered_by_sweep() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let script = r#"() => {
            const ch = new MessageChannel();
            const got = [];
            globalThis.__got = got;
            ch.port1.onmessage = (e) => got.push(e.data);
            ch.port2.postMessage('survivor');
            // Kill the armed delivery: the closure is the last item pushed
            // (same synchronous block), so splice it off the tail.
            const dropped = _mtQueue.splice(_mtQueue.length - 1, 1);
            globalThis.__dropped = dropped.length;
            // Age the stall window past the 5s threshold, then run one sweep.
            ch.port1._pending[0].since -= 6000;
            __ditingPortSweep();
            return new Promise((resolve) => {
                setTimeout(() => resolve({
                    got: globalThis.__got.slice(),
                    dropped: globalThis.__dropped,
                    left: ch.port1._pending.length,
                }), 50);
            });
        }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    assert_eq!(v["dropped"].as_i64(), Some(1), "the arm was really removed");
    let got = v["got"].as_array().unwrap();
    assert_eq!(
        got,
        &[serde_json::json!("survivor")],
        "sweep re-arm must deliver the stalled message: {:?}",
        got
    );
    assert_eq!(
        v["left"].as_i64(),
        Some(0),
        "pending list empties (and a lost arm leaves no counter residue)"
    );
}

/// #237: termination recovery is the engine's "nothing is executing"
/// moment — still-pending port arms there are necessarily orphaned, so
/// the recovery hook re-arms them immediately instead of waiting out the
/// 5s sweep. No stall aging involved.
#[tokio::test(flavor = "current_thread")]
async fn test_port_recovery_on_termination_recover() {
    let mut rt = setup_runtime("<html><body></body></html>");
    super::common::expose_priv_hooks(
        &mut rt,
        &[(
            "__diting_mt_recover_termination",
            b"diting#g:mt_recover_termination",
        )],
    );
    let script = r#"() => {
            const ch = new MessageChannel();
            const got = [];
            globalThis.__got = got;
            ch.port1.onmessage = (e) => got.push(e.data);
            ch.port2.postMessage('after-terminate');
            _mtQueue.splice(_mtQueue.length - 1, 1);
            __diting_mt_recover_termination();
            return new Promise((resolve) => {
                setTimeout(() => resolve({ got: globalThis.__got.slice() }), 50);
            });
        }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    let got = v["got"].as_array().unwrap();
    assert_eq!(
        got,
        &[serde_json::json!("after-terminate")],
        "recovery hook must re-arm orphaned messages: {:?}",
        got
    );
}

/// #237: re-arming must be at-least-once, never at-least-twice. If the
/// sweep fires while the original arm is still queued (a #230-style
/// backlog, not a loss), both closures run — the per-entry generation
/// must turn the superseded one into a no-op so the page sees exactly
/// one message event.
#[tokio::test(flavor = "current_thread")]
async fn test_port_sweep_rarm_does_not_duplicate() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let script = r#"() => {
            const ch = new MessageChannel();
            const got = [];
            globalThis.__got = got;
            ch.port1.onmessage = (e) => got.push(e.data);
            ch.port2.postMessage('only-once');
            // Original arm still queued — only age the window and sweep.
            // Sibling recovery test ages `_pending[0].since`; `_pendSince`
            // was a typo and never crossed the stall gate, so the sweep
            // never re-armed and this pin never actually saw two arms.
            ch.port1._pending[0].since -= 6000;
            __ditingPortSweep();
            return new Promise((resolve) => {
                setTimeout(() => resolve({
                    got: globalThis.__got.slice(),
                    // #330: the queue consumes under a head cursor — the
                    // executing item itself still occupies its slot, so the
                    // live backlog is length - head (what shift() used to
                    // hide by splicing the running item out). Prefer the
                    // public probe so the pin tracks the same face pages use.
                    qlen: globalThis.__MT_STATE().qlen,
                }), 80);
            });
        }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    let got = v["got"].as_array().unwrap();
    assert_eq!(
        got.len(),
        1,
        "superseded arm must no-op; exactly one delivery: {:?}",
        got
    );
    assert_eq!(
        got[0],
        serde_json::json!("only-once"),
        "payload intact through the re-arm"
    );
    assert_eq!(v["qlen"].as_i64(), Some(0), "queue drains fully");
}

/// #249: soft PORT-RECOVER under a live `_mtQueue` backlog must NOT bump
/// `gen`. Re-arming demotes the still-queued original arm to the tail
/// (and no-ops it), which is exactly the PDD goods_edit self-starvation
/// loop (PORT-RECOVER wait climbing every 5s). Soft recover returns 0
/// while qlen>0 && !mt_stalled; the original arm delivers once.
#[tokio::test(flavor = "current_thread")]
async fn test_port_soft_recover_skips_live_backlog() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let script = r#"() => {
            const ch = new MessageChannel();
            const got = [];
            globalThis.__got = got;
            ch.port1.onmessage = (e) => got.push(e.data);
            // Artificial backlog ahead of the port arm.
            for (let i = 0; i < 200; i++) setTimeout(() => {}, 0);
            ch.port2.postMessage('keep-front');
            const genBefore = ch.port1._pending[0].gen;
            ch.port1._pending[0].since -= 6000;
            const recovered = __ditingPortSweep();
            const genAfter = ch.port1._pending[0] ? ch.port1._pending[0].gen : -1;
            return new Promise((resolve) => {
                setTimeout(() => resolve({
                    got: globalThis.__got.slice(),
                    genBefore,
                    genAfter,
                    recovered,
                    qlen: globalThis.__MT_STATE().qlen,
                }), 200);
            });
        }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    assert_eq!(
        v["genBefore"].as_i64(),
        v["genAfter"].as_i64(),
        "soft sweep must not bump gen under live backlog: {:?}",
        v
    );
    let got = v["got"].as_array().unwrap();
    assert_eq!(
        got,
        &[serde_json::json!("keep-front")],
        "original arm still delivers exactly once: {:?}",
        got
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_terminated_payload_severed_chain_self_heals() {
    // #39: the #37 escape hatch was push-counted (retire after 1000
    // stale pushes) — it needs the page to keep pushing. A page whose
    // timers are self-chained setTimeouts stops pushing the moment the
    // chain dies (its callbacks never run, so nothing schedules the
    // next one); observed live on a wedged fxg create page as
    // {qlen:160819, stale:0, armed:true}. This reproduces the kill —
    // a terminate_execution landing while a payload spins inside the
    // drain frame unwinds the frame itself (the boot-time heap guard
    // does exactly this) — then requires a quiet page to recover with
    // zero further pushes: the only push after the kill is the probe
    // timer's own delivery.
    let mut rt = setup_runtime("<html><body></body></html>");
    let wd = rt.arm_watchdog(std::time::Duration::from_millis(400));
    let script = r#"() => {
            setTimeout(() => { while (true) {} }, 0);
            return new Promise((resolve) => {
                setTimeout(() => resolve('healed'), 100);
            });
        }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let fired = rt.disarm_watchdog(wd);
    assert!(fired, "watchdog must have fired: the spin was terminated");
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!("healed"),
        "a quiet page must self-heal a severed chain without pushes"
    );
}

#[allow(clippy::await_holding_lock)]
#[tokio::test(flavor = "current_thread")]
async fn service_worker_lifecycle_claim_fetch_reentrancy_and_bypass() {
    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    struct PrivateNetReset;
    impl Drop for PrivateNetReset {
        fn drop(&mut self) {
            // SAFETY: serialized test-only process env mutation.
            unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") };
        }
    }
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };
    let _reset = PrivateNetReset;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_bg = stop.clone();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        use std::io::{Read, Write};
        let sw_js = r#"
            self.addEventListener('install', (e) => {
                e.waitUntil(self.skipWaiting());
            });
            self.addEventListener('activate', (e) => {
                e.waitUntil(self.clients.claim());
            });
            self.addEventListener('fetch', (e) => {
                const u = new URL(e.request.url);
                if (u.pathname === '/app/sw-probe') {
                    e.respondWith(new Response('SW:hit', { headers: { 'content-type': 'text/plain' } }));
                } else if (u.pathname === '/app/sub-fetch') {
                    e.respondWith((async () => {
                        await Promise.resolve();
                        const r = await fetch('/app/origin-echo');
                        return new Response('SW-via:' + await r.text(), { headers: { 'content-type': 'text/plain' } });
                    })());
                }
            });
        "#;
        while !stop_bg.load(std::sync::atomic::Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(500)));
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let clean_path = path.split('?').next().unwrap_or(path);
                    let (ct, body): (&str, &str) = match clean_path {
                        "/app/sw.js" => ("application/javascript", sw_js),
                        "/app/sw-probe" => ("text/plain", "ORIGIN:probe"),
                        "/app/origin-echo" => ("text/plain", "ORIGIN:echo"),
                        "/app/pass" => ("text/plain", "ORIGIN:pass"),
                        _ => ("text/plain", "404"),
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: {ct}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url(&format!("http://127.0.0.1:{port}/app/index.html"));
    let first = rt
        .call_function_on_remote(
            r#"async () => {
                let cc = 0;
                navigator.serviceWorker.addEventListener('controllerchange', () => { cc += 1; });
                await navigator.serviceWorker.register('/app/sw.js', { scope: '/app/' });
                const readyReg = await navigator.serviceWorker.ready;
                const gotReg = await navigator.serviceWorker.getRegistration();
                const allRegs = await navigator.serviceWorker.getRegistrations();
                const hit = await (await fetch('/app/sw-probe')).text();
                const sub = await (await fetch('/app/sub-fetch')).text();
                const pass = await (await fetch('/app/pass')).text();
                return {
                    cc,
                    readyState: readyReg.active && readyReg.active.state,
                    ctrlUrl: navigator.serviceWorker.controller && navigator.serviceWorker.controller.scriptURL,
                    sameReg: gotReg === readyReg,
                    regCount: allRegs.length,
                    hit,
                    sub,
                    pass,
                };
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap()
        .value
        .unwrap();

    assert_eq!(first["cc"], serde_json::json!(1));
    assert_eq!(first["readyState"], serde_json::json!("activated"));
    assert_eq!(
        first["ctrlUrl"],
        serde_json::json!(format!("http://127.0.0.1:{port}/app/sw.js"))
    );
    assert_eq!(first["sameReg"], serde_json::json!(true));
    assert_eq!(first["regCount"], serde_json::json!(1));
    assert_eq!(first["hit"], serde_json::json!("SW:hit"));
    assert_eq!(first["sub"], serde_json::json!("SW-via:ORIGIN:echo"));
    assert_eq!(first["pass"], serde_json::json!("ORIGIN:pass"));

    rt.set_bypass_service_worker(true);
    let bypassed = rt
        .call_function_on_remote(
            "async () => await (await fetch('/app/sw-probe?nc=1')).text()",
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap()
        .value
        .unwrap();
    assert_eq!(bypassed, serde_json::json!("ORIGIN:probe"));

    rt.set_bypass_service_worker(false);
    let restored = rt
        .call_function_on_remote(
            "async () => await (await fetch('/app/sw-probe?nc=2')).text()",
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap()
        .value
        .unwrap();
    assert_eq!(restored, serde_json::json!("SW:hit"));

    let saved = rt.sw_registrations();
    assert_eq!(saved.len(), 1);
    let mut rt2 = setup_runtime("<html><body></body></html>");
    rt2.set_sw_registrations(saved);
    rt2.set_url(&format!("http://127.0.0.1:{port}/app/page2.html"));
    let hydrated = rt2
        .call_function_on_remote(
            r#"async () => ({
                hasCtrl: navigator.serviceWorker.controller !== null,
                hit: await (await fetch('/app/sw-probe?nc=3')).text(),
            })"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap()
        .value
        .unwrap();
    assert_eq!(
        hydrated,
        serde_json::json!({ "hasCtrl": true, "hit": "SW:hit" })
    );

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = server.join();
}

#[tokio::test(flavor = "current_thread")]
async fn worker_self_proxy_hides_window_in_operator_exposes_eval_and_umd_globals() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
        .evaluate_remote(
            r#"new Promise((resolve, reject) => {
                const umdBundle = "(function(){ globalThis.__FlexSearchProbe = { Index: function(n){ this.n = n; } }; return globalThis.__FlexSearchProbe; })";
                const workerSrc = [
                    "const bootChecks = {",
                    "  selfEqGlobal: self === globalThis && self.self === self,",
                    "  winInSelf: ('window' in self),",
                    "  docInSelf: ('document' in self),",
                    "  winInGlobal: ('window' in globalThis),",
                    "  typeofWin: typeof window,",
                    "  typeofDoc: typeof document,",
                    "  evalRes: typeof self.eval === 'function' ? self.eval('20 + 22') : -1,",
                    "};",
                    "onmessage = function(e) {",
                    "  Function('return ' + e.data)()(self);",
                    "  const idx = new self.__FlexSearchProbe.Index(99);",
                    "  postMessage(Object.assign({}, bootChecks, {",
                    "    umdViaSelf: idx.n,",
                    "    umdViaBare: typeof __FlexSearchProbe === 'object',",
                    "    msgThisEqSelf: this === self && !('window' in this),",
                    "  }));",
                    "};",
                ].join('\n');
                const w = new Worker(URL.createObjectURL(new Blob([workerSrc])));
                w.onerror = e => reject(new Error('worker error: ' + e.message));
                w.onmessage = e => resolve({
                    worker: e.data,
                    mainWinSelf: window.self === window,
                    mainWinInSelf: 'window' in window,
                });
                w.postMessage(umdBundle);
                setTimeout(() => reject(new Error('worker timeout')), 2000);
            })"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!({
            "worker": {
                "selfEqGlobal": true,
                "winInSelf": false,
                "docInSelf": false,
                "winInGlobal": false,
                "typeofWin": "undefined",
                "typeofDoc": "undefined",
                "evalRes": 42,
                "umdViaSelf": 99,
                "umdViaBare": true,
                "msgThisEqSelf": true,
            },
            "mainWinSelf": true,
            "mainWinInSelf": true,
        })
    );
}

#[test]
fn strict_mode_console_memory_setter_is_noop_and_does_not_throw() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let v = rt
        .evaluate(
            r#"(function() {
                "use strict";
                const before = console.memory;
                let strictAssignOk = false;
                try {
                    console.memory = { custom: 1 };
                    strictAssignOk = true;
                } catch (e) {
                    strictAssignOk = false;
                }
                let perfThrows = false;
                try {
                    performance.memory = { custom: 1 };
                } catch (e) {
                    perfThrows = e instanceof TypeError;
                }
                return {
                    strictAssignOk,
                    consoleMemStillObj: typeof console.memory === "object" && console.memory !== null,
                    unchanged: console.memory.jsHeapSizeLimit === before.jsHeapSizeLimit,
                    perfThrows,
                };
            })()"#,
        )
        .unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "strictAssignOk": true,
            "consoleMemStillObj": true,
            "unchanged": true,
            "perfThrows": true,
        })
    );
}

#[allow(clippy::await_holding_lock)]
#[tokio::test(flavor = "current_thread")]
async fn worker_global_scope_and_dynamic_import_scripts_in_classic_and_module_workers() {
    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let body = b"self.__dynLoaded = 77;";
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/javascript\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.write_all(body);
            let _ = stream.flush();
        }
    });

    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url(&format!("http://127.0.0.1:{port}/app/page.html"));
    let out = rt
        .evaluate_remote(
            r#"(async () => {
                const mainHasWgs = typeof WorkerGlobalScope !== 'undefined';
                const extracted = globalThis.__ditingWorkerImportUrls(
                    "importScripts(p + 'chunk.js', 'static.js'); importScripts('a' + 'b');"
                );
                const classicSrc = `
                    const prefix = '/assets/';
                    importScripts(prefix + 'chunk.js');
                    const dataUrl = 'data:text/javascript,' + encodeURIComponent('self.__dataDyn = 9;');
                    importScripts(dataUrl);
                    postMessage({
                        isWgs: typeof WorkerGlobalScope === 'function' && self instanceof WorkerGlobalScope,
                        isDwgs: self instanceof DedicatedWorkerGlobalScope,
                        isEt: self instanceof EventTarget,
                        tag: Object.prototype.toString.call(self),
                        locOk: location instanceof WorkerLocation,
                        navOk: navigator instanceof WorkerNavigator,
                        dynLoaded: self.__dynLoaded,
                        dataDyn: self.__dataDyn,
                    });
                `;
                const classicBlob = URL.createObjectURL(new Blob([classicSrc], { type: 'application/javascript' }));
                const classicRes = await new Promise((resolve, reject) => {
                    const w = new Worker(classicBlob);
                    w.onmessage = (e) => resolve(e.data);
                    w.onerror = (e) => reject(new Error(e.message || 'classic worker error'));
                });

                const modSrc = `
                    postMessage({
                        modIsWgs: typeof WorkerGlobalScope === 'function' && self instanceof WorkerGlobalScope,
                        modIsDwgs: self instanceof DedicatedWorkerGlobalScope,
                        modNoWin: typeof window === 'undefined',
                    });
                `;
                const modBlob = URL.createObjectURL(new Blob([modSrc], { type: 'application/javascript' }));
                const modRes = await new Promise((resolve, reject) => {
                    const w = new Worker(modBlob, { type: 'module' });
                    w.onmessage = (e) => resolve(e.data);
                    w.onerror = (e) => reject(new Error(e.message || 'module worker error'));
                });
                return { mainHasWgs, extracted, classicRes, modRes };
            })()"#,
            true,
            true,
        )
        .await
        .unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") };
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "mainHasWgs": false,
            "extracted": ["static.js"],
            "classicRes": {
                "isWgs": true,
                "isDwgs": true,
                "isEt": true,
                "tag": "[object DedicatedWorkerGlobalScope]",
                "locOk": true,
                "navOk": true,
                "dynLoaded": 77,
                "dataDyn": 9,
            },
            "modRes": {
                "modIsWgs": true,
                "modIsDwgs": true,
                "modNoWin": true,
            }
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn worker_scope_exposes_real_cache_storage() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://example.test/app/");
    let out = rt
        .evaluate_remote(
            r#"(async () => {
                const body = `
                    (async () => {
                        const c = await self.caches.open('ngsw-v1');
                        await c.put('https://example.test/api/state.json', new Response('{"ok":true}', {
                            headers: { 'content-type': 'application/json' },
                        }));
                        const hit = await c.match('https://example.test/api/state.json');
                        const text = hit ? await hit.text() : null;
                        const has = await self.caches.has('ngsw-v1');
                        const keys = await self.caches.keys();
                        const del = await self.caches.delete('ngsw-v1');
                        postMessage({ text, has, hasKey: keys.includes('ngsw-v1'), del });
                    })().catch(e => postMessage({ err: String(e && e.message || e) }));
                `;
                const run = (opts) => new Promise((resolve, reject) => {
                    const blob = URL.createObjectURL(new Blob([body], { type: 'application/javascript' }));
                    const w = new Worker(blob, opts);
                    w.onmessage = (e) => resolve(e.data);
                    w.onerror = (e) => reject(new Error(e.message || 'worker error'));
                });
                const classic = await run(undefined);
                const mod = await run({ type: 'module' });
                return { classic, mod };
            })()"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "classic": { "text": "{\"ok\":true}", "has": true, "hasKey": true, "del": true },
            "mod": { "text": "{\"ok\":true}", "has": true, "hasKey": true, "del": true },
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn service_worker_registration_exposes_push_preload_and_sync_managers() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://example.test/app/");
    let out = rt
        .evaluate_remote(
            r#"(async () => {
                globalThis.fetch = async () => ({
                    ok: true,
                    status: 200,
                    headers: { get: () => 'application/javascript' },
                    text: async () => "self.addEventListener('install', () => {});",
                });
                const reg = await navigator.serviceWorker.register('/sw.js');
                const pmIsInstance = reg.pushManager instanceof PushManager;
                const sub = await reg.pushManager.getSubscription();
                const perm = await reg.pushManager.permissionState();
                let subErr = null;
                try {
                    await reg.pushManager.subscribe({ userVisibleOnly: true });
                } catch (e) {
                    subErr = e.name;
                }

                const npIsInstance = reg.navigationPreload instanceof NavigationPreloadManager;
                const npBefore = await reg.navigationPreload.getState();
                await reg.navigationPreload.enable();
                await reg.navigationPreload.setHeaderValue('custom-val');
                const npAfter = await reg.navigationPreload.getState();
                await reg.navigationPreload.disable();
                const npDisabled = await reg.navigationPreload.getState();

                const syncIsInstance = reg.sync instanceof SyncManager;
                await reg.sync.register('sync-orders');
                const syncTags = await reg.sync.getTags();

                const psyncIsInstance = reg.periodicSync instanceof PeriodicSyncManager;
                await reg.periodicSync.register('refresh-feed', { minInterval: 60000 });
                const psyncBefore = await reg.periodicSync.getTags();
                await reg.periodicSync.unregister('refresh-feed');
                const psyncAfter = await reg.periodicSync.getTags();

                const notifs = await reg.getNotifications();
                let notifErr = null;
                try {
                    await reg.showNotification('Hi');
                } catch (e) {
                    notifErr = e.name;
                }

                return {
                    pmIsInstance,
                    sub,
                    perm,
                    subErr,
                    npIsInstance,
                    npBefore,
                    npAfter,
                    npDisabled,
                    syncIsInstance,
                    syncTags,
                    psyncIsInstance,
                    psyncBefore,
                    psyncAfter,
                    notifsLen: notifs.length,
                    notifErr,
                };
            })()"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "pmIsInstance": true,
            "sub": null,
            "perm": "prompt",
            "subErr": "NotAllowedError",
            "npIsInstance": true,
            "npBefore": { "enabled": false, "headerValue": "true" },
            "npAfter": { "enabled": true, "headerValue": "custom-val" },
            "npDisabled": { "enabled": false, "headerValue": "custom-val" },
            "syncIsInstance": true,
            "syncTags": ["sync-orders"],
            "psyncIsInstance": true,
            "psyncBefore": ["refresh-feed"],
            "psyncAfter": [],
            "notifsLen": 0,
            "notifErr": "TypeError",
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_compression_and_decompression_streams_all_formats() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let out = rt
        .evaluate_remote(
            r#"(async () => {
                const enc = new TextEncoder();
                const dec = new TextDecoder();
                const sample = 'hello streaming compression! '.repeat(64);
                const bytes = enc.encode(sample);
                const results = {};
                for (const fmt of ['gzip', 'deflate', 'deflate-raw', 'brotli']) {
                    const cs = new CompressionStream(fmt);
                    const ds = new DecompressionStream(fmt);
                    const w = cs.writable.getWriter();
                    const piped = cs.readable.pipeThrough(ds);
                    const r = piped.getReader();
                    const writeDone = (async () => {
                        await w.write(bytes.subarray(0, 500));
                        await w.write(bytes.subarray(500));
                        await w.close();
                    })();
                    const chunks = [];
                    let total = 0;
                    while (true) {
                        const { value, done } = await r.read();
                        if (done) break;
                        chunks.push(value);
                        total += value.byteLength;
                    }
                    await writeDone;
                    const merged = new Uint8Array(total);
                    let off = 0;
                    for (const c of chunks) { merged.set(c, off); off += c.byteLength; }
                    results[fmt] = dec.decode(merged) === sample;
                }

                // SharedArrayBuffer-backed view must reject with TypeError.
                // Read from `.readable` to relieve WHATWG TransformStream
                // initial backpressure (`readableHighWaterMark = 0`), matching
                // Chrome and WPT `compression/compression-bad-chunks.any.js`.
                let sabErr = null;
                try {
                    const cs = new CompressionStream('gzip');
                    const r = cs.readable.getReader();
                    const w = cs.writable.getWriter();
                    const sab = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true }).buffer;
                    const rp = r.read().catch(() => {});
                    try {
                        await w.write(new Uint8Array(sab, 0, 8));
                    } finally {
                        await rp;
                    }
                } catch (e) {
                    sabErr = e && e.name;
                }

                // Trailing junk after valid gzip stream must reject DecompressionStream.
                let junkErr = null;
                try {
                    const cs = new CompressionStream('gzip');
                    const cw = cs.writable.getWriter();
                    const cr = cs.readable.getReader();
                    const cp = (async () => { await cw.write(enc.encode('hi')); await cw.close(); })();
                    const outChunks = [];
                    let n = 0;
                    while (true) {
                        const { value, done } = await cr.read();
                        if (done) break;
                        outChunks.push(value);
                        n += value.byteLength;
                    }
                    await cp;
                    const bad = new Uint8Array(n + 4);
                    let p = 0;
                    for (const c of outChunks) { bad.set(c, p); p += c.byteLength; }
                    bad.set([1, 2, 3, 4], n);
                    const ds = new DecompressionStream('gzip');
                    const dw = ds.writable.getWriter();
                    const dr = ds.readable.getReader();
                    const wp = dw.write(bad).then(() => dw.close()).catch((e) => { junkErr = e && e.name; });
                    try {
                        while (!(await dr.read()).done) {}
                    } catch (e) {
                        junkErr = e && e.name;
                    }
                    await wp;
                } catch (e) {
                    junkErr = e && e.name;
                }

                const csDesc = Object.getOwnPropertyDescriptor(CompressionStream, 'prototype');
                const dsDesc = Object.getOwnPropertyDescriptor(DecompressionStream, 'prototype');
                return {
                    results,
                    sabErr,
                    junkErr,
                    protoLocked: csDesc.writable === false && dsDesc.writable === false,
                };
            })()"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "results": {
                "gzip": true,
                "deflate": true,
                "deflate-raw": true,
                "brotli": true,
            },
            "sabErr": "TypeError",
            "junkErr": "TypeError",
            "protoLocked": true,
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_webmcp_tool_interface_wait_and_validation() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://example.test/");
    let out = rt
        .evaluate_remote(
            r#"(async () => {
                const mc = document.modelContext;
                mc.waitForToolsUntil(Promise.resolve());

                let wsDescErr = null;
                try {
                    await mc.registerTool({ name: 'bad_ws', description: ' \t\n\r ', execute: () => 'x' });
                } catch (e) { wsDescErr = e && e.name; }

                let badOutSchemaErr = null;
                try {
                    await mc.registerTool({ name: 'bad_os', description: 'ok', outputSchema: [1, 2], execute: () => 'x' });
                } catch (e) { badOutSchemaErr = e && e.name; }

                const ac = new AbortController();
                await mc.registerTool({
                    name: 'calc',
                    title: 'Calculator',
                    description: 'Adds two numbers',
                    inputSchema: { type: 'object', properties: { a: { type: 'number' } } },
                    outputSchema: { type: 'object', properties: { sum: { type: 'number' } } },
                    execute: ({ a }) => ({ sum: a + 1 }),
                }, { signal: ac.signal });

                const [stale] = await mc.getTools();
                const isTool = stale instanceof Tool;
                const metaOk = stale.name === 'calc'
                    && stale.title === 'Calculator'
                    && stale.description === 'Adds two numbers'
                    && stale.outputSchema.properties.sum.type === 'number'
                    && stale.annotations === null
                    && stale.source === window;
                const execRes = await mc.executeTool(stale, { a: 41 });

                // Re-registration race: stale Tool must reject with NotFoundError.
                ac.abort();
                await mc.registerTool({ name: 'calc', description: 'replacement', execute: () => 'new' });
                let raceErr = null;
                try {
                    await mc.executeTool(stale, {});
                } catch (e) { raceErr = e && e.name; }

                return { wsDescErr, badOutSchemaErr, isTool, metaOk, execRes, raceErr };
            })()"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "wsDescErr": "InvalidStateError",
            "badOutSchemaErr": "TypeError",
            "isTool": true,
            "metaOk": true,
            "execRes": "{\"sum\":42}",
            "raceErr": "NotFoundError",
        })
    );
}

/// Regression test: an unhandled ServiceWorker `fetch` listener must NOT consume
/// the outgoing `Request` body before network fallback (`POST` with `FormData`
/// previously threw `Cannot construct a Request with a Request object that has
/// already been used`).
#[allow(clippy::await_holding_lock)]
#[tokio::test(flavor = "current_thread")]
async fn test_sw_unhandled_fetch_preserves_post_formdata_body() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        for _ in 0..4 {
            let Ok((mut sock, _)) =
                tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept())
                    .await
                    .unwrap_or(Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "accept timeout",
                    )))
            else {
                break;
            };
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let first = req.lines().next().unwrap_or("");
            if first.starts_with("GET /sw.js ") {
                let sw = "self.addEventListener('activate', e => e.waitUntil(self.clients.claim()));\n\
                          self.addEventListener('fetch', e => { void e.request.url; });\n";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sw.len(),
                    sw
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            } else if first.starts_with("POST /upload ") {
                let has_field = req.contains("name=\"tag\"") && req.contains("hello-sw-body");
                let body = if has_field {
                    "ok:body-intact"
                } else {
                    "err:missing-body"
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                break;
            } else {
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
            }
        }
    });

    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url(&format!("http://127.0.0.1:{port}/app"));
    let out = rt
        .evaluate_remote(
            r#"(async () => {
                await navigator.serviceWorker.register('/sw.js');
                await navigator.serviceWorker.ready;
                const fd = new FormData();
                fd.append('tag', 'hello-sw-body');
                const r = await fetch('/upload', { method: 'POST', body: fd });
                return { status: r.status, text: await r.text(), hasController: !!navigator.serviceWorker.controller };
            })()"#,
            true,
            true,
        )
        .await
        .unwrap();
    let _ = server.await;
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "status": 200,
            "text": "ok:body-intact",
            "hasController": true,
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_webmcp_p03_schema_popup_and_initial_blank_replacement() {
    let mut rt =
        setup_runtime(r#"<!DOCTYPE html><html><body><iframe id="lazy"></iframe></body></html>"#);
    rt.set_url("https://example.test/");
    let out = rt
        .evaluate_remote(
            r#"(async () => {
                const mc = document.modelContext;

                // 1. Bare `{ toJSON: () => undefined }` must be rejected.
                let undefSchemaErr = null;
                try {
                    await mc.registerTool({
                        name: 'undef_schema',
                        description: 'bad schema',
                        inputSchema: { toJSON: () => undefined },
                        execute: () => 'ok',
                    });
                } catch (e) { undefSchemaErr = e && e.name; }

                // 2. Initial about:blank replacement replaces contentDocument synchronously
                //    and clears tools registered on the initial document.
                const iframe = document.getElementById('lazy');
                const initDoc = iframe.contentDocument;
                await initDoc.modelContext.registerTool({
                    name: 'init_tool',
                    description: 'initial blank tool',
                    execute: () => 'init',
                });
                const beforeNames = (await mc.getTools()).map(t => t.name);
                iframe.src = 'about:blank';
                const newDoc = iframe.contentDocument;
                const replaced = newDoc !== initDoc && newDoc.URL === 'about:blank';
                const afterReplaceNames = (await mc.getTools()).map(t => t.name);

                // 3. `javascript:` URL navigation replaces document and clears prior tools.
                await newDoc.modelContext.registerTool({
                    name: 'before_js_nav',
                    description: 'tool before javascript: replacement',
                    execute: () => 'old',
                });
                const beforeJsNames = (await mc.getTools()).map(t => t.name);
                iframe.src = "javascript:'<html><body>replaced</body></html>'";
                await new Promise(r => setTimeout(r, 30));
                const afterJsNames = (await mc.getTools()).map(t => t.name);

                return {
                    undefSchemaErr,
                    beforeNames,
                    replaced,
                    afterReplaceNames,
                    beforeJsNames,
                    afterJsNames,
                    hasResumeTool: typeof mc.resumeTool === 'function',
                };
            })()"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "undefSchemaErr": "TypeError",
            "beforeNames": ["init_tool"],
            "replaced": true,
            "afterReplaceNames": [],
            "beforeJsNames": ["before_js_nav"],
            "afterJsNames": [],
            "hasResumeTool": true,
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_webmcp_tool_execution_error_surface_and_capture() {
    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><body>
            <form id="decl_f" toolautosubmit toolname="decl_reject" tooldescription="Declarative reject">
                <input name="q" type="text">
                <button type="submit">Go</button>
            </form>
            <iframe id="child"></iframe>
        </body></html>"#,
    );
    rt.set_url("https://example.test/");
    let out = rt
        .evaluate_remote(
            r#"(async () => {
                const mc = document.modelContext;
                const registerAndGet = async (name, execute) => {
                    const ac = new AbortController();
                    await mc.registerTool({ name, description: `tool ${name}`, execute }, { signal: ac.signal });
                    const tools = await mc.getTools();
                    return { tool: tools.find(t => t.name === name), ac };
                };
                const execErr = async (name, makeReason) => {
                    const { tool, ac } = await registerAndGet(name, async () => { throw makeReason(); });
                    const err = await mc.executeTool(tool).then(() => null, e => e);
                    ac.abort();
                    return err;
                };

                // 1. Interface surface & non-constructibility & brand check.
                const protoChainOk = Object.getPrototypeOf(ToolExecutionError.prototype) === DOMException.prototype
                    && Object.getPrototypeOf(ToolExecutionError) === DOMException;
                let ctorThrows = false;
                try { new ToolExecutionError('x'); } catch (e) { ctorThrows = e instanceof TypeError; }
                let brandThrows = false;
                try {
                    Object.getOwnPropertyDescriptor(ToolExecutionError.prototype, 'cause')
                        .get.call(new DOMException('x'));
                } catch (e) { brandThrows = e instanceof TypeError; }
                const cw = document.getElementById('child').contentWindow;
                const childProtoOk = typeof cw.ToolExecutionError === 'function'
                    && Object.getPrototypeOf(cw.ToolExecutionError.prototype) === cw.DOMException.prototype;

                // 2. Error, TypeError, nested cause, Error subclass, DOMException, primitives, uncloneable.
                const errPlain = await execErr('e_plain', () => new Error('future date'));
                const plainOk = errPlain instanceof ToolExecutionError
                    && errPlain instanceof DOMException
                    && errPlain.name === 'ToolExecutionError'
                    && errPlain.code === 0
                    && errPlain.message === 'future date'
                    && String(errPlain) === 'ToolExecutionError: future date'
                    && errPlain.cause instanceof Error
                    && Object.getPrototypeOf(errPlain.cause) === Error.prototype
                    && !('cause' in errPlain.cause);

                const origType = new TypeError('bad type');
                const errType = await execErr('e_type', () => origType);
                const typeOk = errType.cause instanceof TypeError
                    && errType.cause !== origType
                    && errType.cause.message === 'bad type';

                const errChain = await execErr('e_chain',
                    () => new RangeError('outer', { cause: new SyntaxError('inner') }));
                const chainOk = errChain.message === 'outer'
                    && errChain.cause instanceof RangeError
                    && errChain.cause.cause instanceof SyntaxError
                    && errChain.cause.cause.message === 'inner';

                class ValidationError extends Error {
                    constructor(m) { super(m); this.name = 'ValidationError'; this.field = 'x'; }
                }
                const errSub = await execErr('e_sub', () => new ValidationError('bad field'));
                const subOk = errSub.message === 'bad field'
                    && Object.getPrototypeOf(errSub.cause) === Error.prototype
                    && errSub.cause.name === 'Error'
                    && !('field' in errSub.cause);

                const errDom = await execErr('e_dom', () => new DOMException('missing', 'NotFoundError'));
                const domOk = errDom.name === 'ToolExecutionError'
                    && errDom.message === 'missing'
                    && errDom.cause instanceof DOMException
                    && errDom.cause.name === 'NotFoundError';

                const errStr = await execErr('e_str', () => 'raw text');
                const errObj = await execErr('e_obj', () => ({ code: 7 }));
                const errUndef = await execErr('e_undef', () => undefined);
                const errNull = await execErr('e_null', () => null);
                const errFn = await execErr('e_fn', () => function uncloneable() {});
                const errBadCause = await execErr('e_badc', () => new Error('msg', { cause: () => {} }));
                const primAndUncloneOk = errStr.message === 'raw text' && errStr.cause === 'raw text'
                    && errObj.message === '[object Object]' && errObj.cause.code === 7
                    && errUndef.message === 'undefined' && errUndef.cause === undefined
                    && errNull.message === 'null' && errNull.cause === null
                    && errFn.message === String(function uncloneable() {}) && errFn.cause === undefined
                    && errBadCause.message === 'msg' && errBadCause.cause === undefined;

                // 3. Message getter throw & read-before-serialize order.
                const errThrowGet = await execErr('e_tget', () => ({ get message() { throw new Error('g'); } }));
                let reads = 0;
                const errChanging = await execErr('e_chg', () => ({
                    get message() { return ++reads === 1 ? 'first read' : 'second read'; },
                }));
                const getterOrderOk = errThrowGet.message === '' && errThrowGet.cause === undefined
                    && reads === 2 && errChanging.message === 'first read' && errChanging.cause.message === 'second read';

                // 4. Stack stripping across Object/Array/Map/Set/Error.cause/ToolExecutionError.cause.
                const mkOwnerErr = new Function('m', 'o', 'return new Error(m, o);\n//# sourceURL=tool-owner.js');
                const rich = {
                    error: mkOwnerErr('o'),
                    array: [mkOwnerErr('a')],
                    map: new Map([[mkOwnerErr('mk'), mkOwnerErr('mv')]]),
                    set: new Set([mkOwnerErr('s')]),
                    chain: mkOwnerErr('c1', { cause: mkOwnerErr('c2') }),
                };
                const origHasStack = String(rich.error.stack).includes('tool-owner.js');
                const errStacks = await execErr('e_stacks', () => rich);
                const [[mk, mv]] = errStacks.cause.map;
                const [sv] = errStacks.cause.set;
                const allStripped = [errStacks.cause.error, errStacks.cause.array[0], mk, mv, sv,
                    errStacks.cause.chain, errStacks.cause.chain.cause]
                    .every(c => c instanceof Error && !String(c.stack).includes('tool-owner.js'));
                const origStillHasStack = String(rich.error.stack).includes('tool-owner.js');

                // 5. Sync throw + Tool.execute() + structuredClone + mutable cause DataCloneError + chaining.
                const { tool: syncTool, ac: syncAc } = await registerAndGet('e_sync', () => { throw new TypeError('sync'); });
                const syncErr = await mc.executeTool(syncTool).then(() => null, e => e);
                const viaToolExec = await syncTool.execute({}).then(() => null, e => e);
                syncAc.abort();
                const syncOk = syncErr instanceof ToolExecutionError && syncErr.message === 'sync' && syncErr.cause instanceof TypeError
                    && viaToolExec instanceof ToolExecutionError && viaToolExec.cause instanceof TypeError;

                const clonedErr = structuredClone(errChain);
                const clonedNoCause = structuredClone(errFn);
                const cloneOk = clonedErr !== errChain && clonedErr instanceof ToolExecutionError
                    && clonedErr.cause instanceof RangeError && clonedErr.cause !== errChain.cause
                    && clonedErr.cause.cause instanceof SyntaxError
                    && clonedNoCause instanceof ToolExecutionError && clonedNoCause.cause === undefined;

                const mutErr = await execErr('e_mut', () => ({ ok: 1 }));
                mutErr.cause.fn = () => {};
                let mutCloneName = null;
                try { structuredClone(mutErr); } catch (e) { mutCloneName = e && e.name; }

                const { tool: innerT, ac: innerAc } = await registerAndGet('e_in', async () => { throw { message: 'in' }; });
                const { tool: outerT, ac: outerAc } = await registerAndGet('e_out', async () => {
                    const ie = await mc.executeTool(innerT).then(() => null, e => e);
                    ie.cause.added = mkOwnerErr('added');
                    throw ie;
                });
                const chainedErr = await mc.executeTool(outerT).then(() => null, e => e);
                outerAc.abort();
                innerAc.abort();
                const nestedTeeOk = chainedErr instanceof ToolExecutionError
                    && chainedErr.message === 'in'
                    && chainedErr.cause instanceof ToolExecutionError
                    && chainedErr.cause.cause.added instanceof Error
                    && !String(chainedErr.cause.cause.added.stack).includes('tool-owner.js');

                // 6. Abort reason & unserializable result & declarative respondWith rejection stay unchanged.
                const { tool: abortT, ac: abortAc } = await registerAndGet('e_ab', (_in, { signal }) =>
                    new Promise((_res, rej) => signal.addEventListener('abort', () => rej(new Error('tool')))));
                const callAc = new AbortController();
                const abP = mc.executeTool(abortT, {}, { signal: callAc.signal });
                callAc.abort('caller-reason');
                const abortRes = await abP.then(() => null, e => e);
                abortAc.abort();

                const { tool: circT, ac: circAc } = await registerAndGet('e_circ', () => { const a = {}; a.a = a; return a; });
                const circErr = await mc.executeTool(circT).then(() => null, e => e);
                circAc.abort();

                const form = document.getElementById('decl_f');
                form.addEventListener('submit', e => {
                    e.preventDefault();
                    e.respondWith(Promise.reject('decl-fail'));
                }, { once: true });
                const declTools = await mc.getTools();
                const declTool = declTools.find(t => t.name === 'decl_reject');
                const declErr = await mc.executeTool(declTool, { q: 'hi' }).then(() => null, e => e);

                // 7. Detaching tool iframe inside reason.message getter must not crash.
                const detIframe = document.createElement('iframe');
                document.body.appendChild(detIframe);
                const detDoc = detIframe.contentDocument;
                await detDoc.modelContext.registerTool({
                    name: 'detach_during_reject',
                    description: 'detaches iframe inside message getter',
                    execute: () => Promise.reject({
                        get message() {
                            detIframe.remove();
                            return 'detached';
                        },
                    }),
                });
                const detTool = (await mc.getTools()).find(t => t.name === 'detach_during_reject');
                let detachSettled = false;
                await mc.executeTool(detTool).catch(() => { detachSettled = true; });

                return {
                    protoChainOk, ctorThrows, brandThrows, childProtoOk,
                    plainOk, typeOk, chainOk, subOk, domOk, primAndUncloneOk,
                    getterOrderOk, origHasStack, allStripped, origStillHasStack,
                    syncOk, cloneOk, mutCloneName, nestedTeeOk,
                    abortRes,
                    circErrName: circErr && circErr.name,
                    declErrName: declErr && declErr.name,
                    declIsNotTee: !(declErr instanceof ToolExecutionError),
                    detachSettled,
                };
            })()"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "protoChainOk": true,
            "ctorThrows": true,
            "brandThrows": true,
            "childProtoOk": true,
            "plainOk": true,
            "typeOk": true,
            "chainOk": true,
            "subOk": true,
            "domOk": true,
            "primAndUncloneOk": true,
            "getterOrderOk": true,
            "origHasStack": true,
            "allStripped": true,
            "origStillHasStack": true,
            "syncOk": true,
            "cloneOk": true,
            "mutCloneName": "DataCloneError",
            "nestedTeeOk": true,
            "abortRes": "caller-reason",
            "circErrName": "OperationError",
            "declErrName": "OperationError",
            "declIsNotTee": true,
            "detachSettled": true,
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_webmcp_tool_source_ready_lifecycle() {
    let mut rt = setup_runtime("<!DOCTYPE html><html><body></body></html>");
    rt.set_url("https://example.test/");
    let out = rt
        .evaluate_remote(
            r#"(async () => {
                // Brand check on ToolSource.prototype.ready getter.
                let readyBrandThrows = false;
                try {
                    Object.getOwnPropertyDescriptor(ToolSource.prototype, 'ready').get.call({});
                } catch (e) { readyBrandThrows = e instanceof TypeError; }

                const ac = new AbortController();
                const ts = new ToolSource(window, { signal: ac.signal });
                const initialReady = ts.ready;
                const initialLen = ts.tools.length;

                const events = [];
                const nextChange = () => new Promise(resolve => {
                    ts.addEventListener('change', () => resolve({ tools: ts.tools, ready: ts.ready }), { once: true });
                });
                ts.addEventListener('change', () => events.push({ len: ts.tools.length, ready: ts.ready }));

                // 1. Privacy rule: empty source with waitForToolsUntil settling fires NO change & stays ready=false.
                let resolveEmptyWait;
                window.toolManager.waitForToolsUntil(new Promise(r => { resolveEmptyWait = r; }));
                await new Promise(r => setTimeout(r, 20));
                resolveEmptyWait();
                await new Promise(r => setTimeout(r, 20));
                const emptyEventsCount = events.length;
                const emptyReadyAfterWait = ts.ready;

                // 2. Registering a tool while no wait is pending sets tools + ready=true in one change.
                const toolAc = new AbortController();
                const pReg = nextChange();
                await window.toolManager.registerTool({
                    name: 'alpha',
                    execute: () => 'ok',
                    signal: toolAc.signal,
                });
                const regSnap = await pReg;
                const toolsAfterReg = regSnap.tools;
                const regOk = regSnap.ready === true && toolsAfterReg.length === 1 && Object.isFrozen(toolsAfterReg);

                // 3. Overlapping waitForToolsUntil transitions ready true -> false preserving exact `tools` identity.
                let resolveW1, rejectW2;
                const pWaitStart = nextChange();
                window.toolManager.waitForToolsUntil(new Promise(r => { resolveW1 = r; }));
                document.modelContext.waitForToolsUntil(new Promise((_r, rej) => { rejectW2 = rej; }));
                const waitStartSnap = await pWaitStart;
                const waitStartOk = waitStartSnap.ready === false && waitStartSnap.tools === toolsAfterReg;

                // Settling only w1 keeps ready=false (no premature change).
                const countBeforeW1 = events.length;
                resolveW1();
                await new Promise(r => setTimeout(r, 20));
                const w1StillWaiting = ts.ready === false && events.length === countBeforeW1;

                // Rejecting w2 finishes all waits -> ready flips false -> true preserving exact `tools` identity!
                const pWaitDone = nextChange();
                rejectW2(new Error('wait failed'));
                const waitDoneSnap = await pWaitDone;
                const waitDoneOk = waitDoneSnap.ready === true && waitDoneSnap.tools === toolsAfterReg;

                // 4. Registering a second tool during an active wait updates tools with ready=false,
                //    then settling wait flips ready=true keeping the new FrozenArray identical.
                let resolveW3;
                const pW3Start = nextChange();
                window.toolManager.waitForToolsUntil(new Promise(r => { resolveW3 = r; }));
                await pW3Start;

                const toolAc2 = new AbortController();
                const pReg2 = nextChange();
                await window.toolManager.registerTool({
                    name: 'beta',
                    execute: () => 'ok2',
                    signal: toolAc2.signal,
                });
                const reg2Snap = await pReg2;
                const reg2DuringWaitOk = reg2Snap.ready === false
                    && reg2Snap.tools.length === 2
                    && reg2Snap.tools !== toolsAfterReg;

                const pW3Done = nextChange();
                resolveW3();
                const w3DoneSnap = await pW3Done;
                const w3DoneOk = w3DoneSnap.ready === true && w3DoneSnap.tools === reg2Snap.tools;

                // 5. Aborting ToolSource resets ready=false and tools=[] synchronously and fires change.
                const pAbort = nextChange();
                ac.abort();
                const syncAfterAbort = ts.ready === false && ts.tools.length === 0;
                const abortSnap = await pAbort;
                const abortOk = syncAfterAbort && abortSnap.ready === false && abortSnap.tools.length === 0;

                toolAc.abort();
                toolAc2.abort();

                return {
                    readyBrandThrows,
                    initialReady,
                    initialLen,
                    emptyEventsCount,
                    emptyReadyAfterWait,
                    regOk,
                    waitStartOk,
                    w1StillWaiting,
                    waitDoneOk,
                    reg2DuringWaitOk,
                    w3DoneOk,
                    abortOk,
                };
            })()"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "readyBrandThrows": true,
            "initialReady": false,
            "initialLen": 0,
            "emptyEventsCount": 0,
            "emptyReadyAfterWait": false,
            "regOk": true,
            "waitStartOk": true,
            "w1StillWaiting": true,
            "waitDoneOk": true,
            "reg2DuringWaitOk": true,
            "w3DoneOk": true,
            "abortOk": true,
        })
    );
}
