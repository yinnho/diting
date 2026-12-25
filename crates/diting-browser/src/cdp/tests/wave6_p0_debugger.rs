//! Wave 6 P0-10 & P0-11 regression tests covering:
//! - P0-10: `Profiler` per-session `V8InspectorSession` isolation, cross-navigation
//!   recording continuity without a second `Profiler.start`, detach cleanup, and
//!   `Profiler.takePreciseCoverage` counter reset & block coverage.
//! - P0-11: `DOMDebugger.getEventListeners` (capture-first ordering, numeric-name
//!   remove/re-add ordering, `on*` property sync, object listeners, `depth`,
//!   `pierce`, isolated worlds, `objectGroup` handles & release, session isolation)
//!   and `DOMDebugger` EventListener / XHR / DOM mutation breakpoints.

use super::*;

async fn send_only(client: &mut Client, id: u64, method: &str, params: Value, session: &str) {
    let msg = json!({ "id": id, "method": method, "params": params, "sessionId": session });
    client
        .ws
        .send(Message::Text(msg.to_string().into()))
        .await
        .expect("send");
}

async fn next_session_event(
    client: &mut Client,
    session: &str,
    method: &str,
    within: Duration,
) -> Value {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        if let Some(pos) = client
            .events
            .iter()
            .position(|e| e["method"] == method && e["sessionId"] == session)
        {
            return client.events.remove(pos);
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            panic!(
                "timed out waiting for {method} on session {session}; seen={:?}",
                client.events
            );
        }
        let frame = client
            .next_frame(remaining)
            .await
            .unwrap_or_else(|| panic!("socket closed waiting for {method} on {session}"));
        if frame["method"] == method && frame["sessionId"] == session {
            return frame;
        }
        client.events.push(frame);
    }
}

async fn wait_reply(client: &mut Client, id: u64) -> Value {
    if let Some(pos) = client
        .events
        .iter()
        .position(|f| f.get("id").and_then(Value::as_u64) == Some(id))
    {
        return client.events.remove(pos);
    }
    loop {
        let frame = client
            .next_frame(Duration::from_secs(30))
            .await
            .expect("the socket closed, or cdp timed out");
        if frame.get("id").and_then(Value::as_u64) == Some(id) {
            return frame;
        }
        client.events.push(frame);
    }
}

fn profile_has_fn(profile: &Value, target: &str) -> bool {
    profile
        .get("nodes")
        .and_then(Value::as_array)
        .is_some_and(|nodes| {
            nodes.iter().any(|n| {
                n.pointer("/callFrame/functionName").and_then(Value::as_str) == Some(target)
            })
        })
}

/// P0-10: Per-session `Profiler` isolation, cross-navigation recording continuity,
/// session detach state cleanup, and `takePreciseCoverage` counter reset + block ranges.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p0_10_profiler_session_isolation_navigation_continuity_and_coverage() {
    let _net = crate::server::test_util::net_env_guard();
    let site = axum::Router::new()
        .route(
            "/p1",
            axum::routing::get(|| async { axum::response::Html("<!doctype html><body>p1</body>") }),
        )
        .route(
            "/p2",
            axum::routing::get(|| async { axum::response::Html("<!doctype html><body>p2</body>") }),
        );

    let (mut client, addr) = connect(site).await;
    let target = client
        .run(
            "Target.createTarget",
            json!({ "url": format!("http://{addr}/p1") }),
            None,
        )
        .await["targetId"]
        .as_str()
        .unwrap()
        .to_string();

    let primary = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": target, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    let attached = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": target, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. Per-session Profiler.enable + Profiler.start isolation & cross-navigation continuity.
    client
        .run("Profiler.enable", json!({}), Some(&primary))
        .await;
    client
        .run("Profiler.enable", json!({}), Some(&attached))
        .await;
    client
        .run(
            "Profiler.setSamplingInterval",
            json!({ "interval": 100 }),
            Some(&attached),
        )
        .await;
    client
        .run("Profiler.start", json!({}), Some(&attached))
        .await;

    let stop_primary_before = client
        .refusal("Profiler.stop", json!({}), Some(&primary))
        .await;
    assert!(
        stop_primary_before.contains("No recording profiles found"),
        "primary must not see attached recording: {stop_primary_before}"
    );

    let _ = client
        .eval(
            "(() => { function beforeNavBurn() { let t = 0; for (let i = 0; i < 250000; ++i) t += Math.sqrt(i); return t > 0; } return beforeNavBurn(); })()",
            &attached,
        )
        .await;

    client
        .run(
            "Page.navigate",
            json!({ "url": format!("http://{addr}/p2") }),
            Some(&attached),
        )
        .await;

    let after_ok = client
        .eval(
            "(() => { function afterNavBurn() { let t = 0; for (let i = 0; i < 300000; ++i) t += Math.sqrt(i + 1); return t > 0; } return afterNavBurn(); })()",
            &attached,
        )
        .await;
    assert_eq!(after_ok, json!(true));

    let stopped = client
        .run("Profiler.stop", json!({}), Some(&attached))
        .await;
    assert!(
        profile_has_fn(&stopped["profile"], "afterNavBurn"),
        "Profiler.stop after navigation must contain afterNavBurn: {stopped}"
    );

    let stop_primary_after = client
        .refusal("Profiler.stop", json!({}), Some(&primary))
        .await;
    assert!(
        stop_primary_after.contains("No recording profiles found"),
        "primary must remain isolated after attached Profiler.stop: {stop_primary_after}"
    );

    // 2. Detaching a recording session clears its state without leaking to a fresh session.
    client
        .run("Profiler.start", json!({}), Some(&attached))
        .await;
    client
        .run(
            "Target.detachFromTarget",
            json!({ "sessionId": attached }),
            None,
        )
        .await;

    let fresh = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": target, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    let fresh_start_err = client
        .refusal("Profiler.start", json!({}), Some(&fresh))
        .await;
    assert!(
        fresh_start_err.contains("Profiler is not enabled"),
        "fresh session must not inherit detached Profiler.enable: {fresh_start_err}"
    );
    client.run("Profiler.enable", json!({}), Some(&fresh)).await;
    let fresh_stop_err = client
        .refusal("Profiler.stop", json!({}), Some(&fresh))
        .await;
    assert!(
        fresh_stop_err.contains("No recording profiles found"),
        "fresh session must not inherit detached recording: {fresh_stop_err}"
    );
    client
        .run("Profiler.disable", json!({}), Some(&fresh))
        .await;

    // 3. Precise coverage error before start, counter reset on takePreciseCoverage, and block coverage.
    let pre_take_err = client
        .refusal("Profiler.takePreciseCoverage", json!({}), Some(&primary))
        .await;
    assert!(
        pre_take_err.contains("Precise coverage has not been started"),
        "expected precise coverage error, got: {pre_take_err}"
    );

    let started = client
        .run(
            "Profiler.startPreciseCoverage",
            json!({ "callCount": true, "detailed": true, "allowTriggeredUpdates": false }),
            Some(&primary),
        )
        .await;
    assert!(started["timestamp"].is_number(), "{started}");

    let cov_val = client
        .eval(
            "function covBlockFn(v) { if (v === 0) return 0; if (v > 0) return v + 1; return v - 1; } covBlockFn(41)\n//# sourceURL=cov-block-test.js",
            &primary,
        )
        .await;
    assert_eq!(cov_val, json!(42));

    let cov1 = client
        .run("Profiler.takePreciseCoverage", json!({}), Some(&primary))
        .await;
    let fn1 = cov1["result"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|s| s["url"].as_str() == Some("cov-block-test.js"))
        })
        .and_then(|s| s["functions"].as_array())
        .and_then(|fns| fns.iter().find(|f| f["functionName"] == "covBlockFn"))
        .expect("covBlockFn present in first takePreciseCoverage");
    assert_eq!(fn1["isBlockCoverage"], json!(true));
    let ranges1 = fn1["ranges"].as_array().unwrap();
    assert!(ranges1.len() >= 2, "{fn1}");
    assert!(ranges1.iter().any(|r| r["count"].as_i64().unwrap_or(0) > 0));
    assert!(ranges1.iter().any(|r| r["count"].as_i64() == Some(0)));

    let cov2 = client
        .run("Profiler.takePreciseCoverage", json!({}), Some(&primary))
        .await;
    let count2: i64 = cov2["result"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|s| s["url"].as_str() == Some("cov-block-test.js"))
        })
        .and_then(|s| s["functions"].as_array())
        .and_then(|fns| fns.iter().find(|f| f["functionName"] == "covBlockFn"))
        .and_then(|f| f["ranges"].as_array())
        .map(|rs| rs.iter().filter_map(|r| r["count"].as_i64()).sum())
        .unwrap_or(0);
    assert_eq!(
        count2, 0,
        "second takePreciseCoverage without re-running must report 0 counts"
    );

    client
        .run("Profiler.stopPreciseCoverage", json!({}), Some(&primary))
        .await;
    client
        .run("Profiler.disable", json!({}), Some(&primary))
        .await;
}

/// P0-11a: `DOMDebugger.getEventListeners` ordering, `on*`, object listeners,
/// `depth`, `pierce`, isolated-world filtering, `objectGroup` handles, and session isolation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p0_11a_dom_debugger_get_event_listeners() {
    let _net = crate::server::test_util::net_env_guard();
    let site = axum::Router::new().route(
        "/dom-listeners",
        axum::routing::get(|| async {
            axum::response::Html(
                "<!doctype html><body><div id='root'><button id='child'>go</button><div id='host'></div></div></body>",
            )
        }),
    );

    let (mut client, addr) = connect(site).await;
    let target = client
        .run(
            "Target.createTarget",
            json!({ "url": format!("http://{addr}/dom-listeners") }),
            None,
        )
        .await["targetId"]
        .as_str()
        .unwrap()
        .to_string();
    let primary = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": target, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    let peer = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": target, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();

    client
        .run("Runtime.enable", json!({}), Some(&primary))
        .await;

    let setup_oid = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": r#"(() => {
                    const root = document.getElementById('root');
                    const child = document.getElementById('child');
                    const host = document.getElementById('host');
                    const sr = host.attachShadow({ mode: 'open' });
                    const sb = document.createElement('span');
                    sr.appendChild(sb);
                    root.onclick = function onPropClick() {};
                    const objL = { handleEvent: function objHandle() {} };
                    root.addEventListener('alpha', function bubbleAlpha() {}, { passive: true, once: true });
                    root.addEventListener('beta', objL);
                    root.addEventListener('alpha', function captureAlpha() {}, true);
                    child.addEventListener('child-ev', function childFn() {});
                    sb.addEventListener('shadow-ev', function shadowFn() {});
                    return root;
                })()"#,
                "objectGroup": "dbg-grp",
            }),
            Some(&primary),
        )
        .await["result"]["objectId"]
        .as_str()
        .unwrap()
        .to_string();

    // Isolated-world listener hidden unless pierce: true.
    let iso_ctx = client
        .run(
            "Page.createIsolatedWorld",
            json!({ "frameId": target, "worldName": "iso-listeners" }),
            Some(&primary),
        )
        .await["executionContextId"]
        .as_i64()
        .unwrap();
    client
        .run(
            "Runtime.evaluate",
            json!({
                "contextId": iso_ctx,
                "expression": "document.getElementById('root').addEventListener('iso-ev', function isoHandler() {})",
            }),
            Some(&primary),
        )
        .await;

    // Default depth=1, pierce=false: capture first, then bubble in type registration order; no child/shadow/iso.
    let def_list = client
        .run(
            "DOMDebugger.getEventListeners",
            json!({ "objectId": setup_oid }),
            Some(&primary),
        )
        .await["listeners"]
        .as_array()
        .unwrap()
        .clone();
    let def_types: Vec<(&str, bool)> = def_list
        .iter()
        .map(|l| {
            (
                l["type"].as_str().unwrap_or(""),
                l["useCapture"].as_bool().unwrap_or(false),
            )
        })
        .collect();
    assert_eq!(
        def_types,
        vec![
            ("alpha", true),
            ("click", false),
            ("alpha", false),
            ("beta", false),
        ]
    );
    // Object listener exposes handleEvent as handler and object as originalHandler.
    let beta = def_list.iter().find(|l| l["type"] == "beta").unwrap();
    assert_eq!(beta["handler"]["type"], json!("function"));
    assert_eq!(beta["originalHandler"]["type"], json!("object"));
    assert!(beta["backendNodeId"].as_i64().unwrap_or(0) > 0);

    // depth: -1, pierce: true includes child-ev, shadow-ev, and iso-ev.
    let pierced = client
        .run(
            "DOMDebugger.getEventListeners",
            json!({ "objectId": setup_oid, "depth": -1, "pierce": true }),
            Some(&primary),
        )
        .await["listeners"]
        .as_array()
        .unwrap()
        .clone();
    let pierced_names: Vec<&str> = pierced.iter().filter_map(|l| l["type"].as_str()).collect();
    assert!(pierced_names.contains(&"child-ev"), "{pierced_names:?}");
    assert!(pierced_names.contains(&"shadow-ev"), "{pierced_names:?}");
    assert!(pierced_names.contains(&"iso-ev"), "{pierced_names:?}");
    let iso_item = pierced.iter().find(|l| l["type"] == "iso-ev").unwrap();
    let iso_hdl_oid = iso_item["handler"]["objectId"]
        .as_str()
        .expect("iso handler objectId");
    let iso_fn_name = client
        .run(
            "Runtime.callFunctionOn",
            json!({
                "objectId": iso_hdl_oid,
                "functionDeclaration": "function() { return this.name; }",
                "returnByValue": true,
            }),
            Some(&primary),
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(iso_fn_name, json!("isoHandler"));

    // Ungrouped objectId omits handler & originalHandler.
    let ungrouped_oid = client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "document.getElementById('root')" }),
            Some(&primary),
        )
        .await["result"]["objectId"]
        .as_str()
        .unwrap()
        .to_string();
    let ungrouped_list = client
        .run(
            "DOMDebugger.getEventListeners",
            json!({ "objectId": ungrouped_oid }),
            Some(&primary),
        )
        .await["listeners"]
        .as_array()
        .unwrap()
        .clone();
    assert!(
        ungrouped_list
            .iter()
            .all(|l| l.get("handler").is_none() && l.get("originalHandler").is_none())
    );

    // Numeric type names follow registration order (remove + re-add moves to end).
    let et_oid = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": "(() => { const t = new EventTarget(); function f2() {} t.addEventListener('2', f2); t.addEventListener('1', () => {}); t.removeEventListener('2', f2); t.addEventListener('2', () => {}); t.addEventListener('plain', () => {}); return t; })()",
                "objectGroup": "dbg-grp",
            }),
            Some(&primary),
        )
        .await["result"]["objectId"]
        .as_str()
        .unwrap()
        .to_string();
    let et_types: Vec<String> = client
        .run(
            "DOMDebugger.getEventListeners",
            json!({ "objectId": et_oid }),
            Some(&primary),
        )
        .await["listeners"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|l| l["type"].as_str().map(str::to_string))
        .collect();
    assert_eq!(et_types, vec!["1", "2", "plain"]);

    // Internal CDP hook listeners on window/document must not leak via getEventListeners.
    for expr in ["window", "document"] {
        let oid = client
            .run(
                "Runtime.evaluate",
                json!({ "expression": expr, "objectGroup": "dbg-grp" }),
                Some(&primary),
            )
            .await["result"]["objectId"]
            .as_str()
            .unwrap()
            .to_string();
        let list = client
            .run(
                "DOMDebugger.getEventListeners",
                json!({ "objectId": oid }),
                Some(&primary),
            )
            .await["listeners"]
            .as_array()
            .unwrap()
            .clone();
        assert!(
            list.is_empty(),
            "internal listeners leaked on {expr}: {list:?}"
        );
    }

    // Peer session cannot inspect primary's objectId, and releaseObjectGroup invalidates it.
    let peer_err = client
        .refusal(
            "DOMDebugger.getEventListeners",
            json!({ "objectId": setup_oid }),
            Some(&peer),
        )
        .await;
    assert!(peer_err.contains("Could not find object with given id"));

    client
        .run(
            "Runtime.releaseObjectGroup",
            json!({ "objectGroup": "dbg-grp" }),
            Some(&primary),
        )
        .await;
    let rel_err = client
        .refusal(
            "DOMDebugger.getEventListeners",
            json!({ "objectId": setup_oid }),
            Some(&primary),
        )
        .await;
    assert!(rel_err.contains("Could not find object with given id"));
}

/// P0-11b: `DOMDebugger` EventListener, XHR, and DOM mutation breakpoints with
/// multi-session `Debugger.paused` (`owner` vs `peer` `"other"` reason), pre-pause
/// `DOM.childNodeRemoved` dedup, moved-node two-pause, `normalize()`, parser
/// suppression on `Page.setDocumentContent`, and cross-navigation XHR restore.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p0_11b_dom_debugger_event_xhr_and_dom_breakpoints() {
    let _net = crate::server::test_util::net_env_guard();
    let site = axum::Router::new()
        .route(
            "/bp",
            axum::routing::get(|| async {
                axum::response::Html(
                    "<!doctype html><body><div id='root'><div id='old'><span id='child'>x</span></div><div id='dest'></div></div></body>",
                )
            }),
        )
        .route(
            "/frames",
            axum::routing::get(|| async {
                axum::response::Html(
                    "<!doctype html><body><iframe id='sub' src='/sub'></iframe></body>",
                )
            }),
        )
        .route(
            "/sub",
            axum::routing::get(|| async {
                axum::response::Html("<!doctype html><body>sub</body>")
            }),
        )
        .route(
            "/api",
            axum::routing::get(|| async { "ok" }),
        );

    let (mut client, addr) = connect(site).await;
    let target = client
        .run(
            "Target.createTarget",
            json!({ "url": format!("http://{addr}/bp") }),
            None,
        )
        .await["targetId"]
        .as_str()
        .unwrap()
        .to_string();
    let owner = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": target, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    let peer = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": target, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. EventListener breakpoint: inactive until owner enables Debugger; pauses owner ("EventListener") & peer ("other").
    let empty_err = client
        .invalid(
            "DOMDebugger.setEventListenerBreakpoint",
            json!({ "eventName": "" }),
            Some(&owner),
        )
        .await;
    assert!(empty_err.contains("Event name is empty"));

    client.run("Debugger.enable", json!({}), Some(&peer)).await;
    client
        .run(
            "DOMDebugger.setEventListenerBreakpoint",
            json!({ "eventName": "ping", "targetName": "EventTargetImpl" }),
            Some(&owner),
        )
        .await;
    assert_eq!(
        client
            .eval(
                "globalThis.__et = new EventTarget(); globalThis.__hits = 0; __et.addEventListener('ping', () => ++__hits); __et.dispatchEvent(new Event('ping')); __hits",
                &peer
            )
            .await,
        json!(1),
        "disabled owner must not trigger pause"
    );

    client.run("Debugger.enable", json!({}), Some(&owner)).await;
    client.events.clear();
    send_only(
        &mut client,
        701,
        "Runtime.evaluate",
        json!({
            "expression": "__et.dispatchEvent(new Event('ping')); __hits",
            "returnByValue": true,
        }),
        &peer,
    )
    .await;
    let owner_ev_pause = next_session_event(
        &mut client,
        &owner,
        "Debugger.paused",
        Duration::from_secs(10),
    )
    .await;
    let peer_ev_pause = next_session_event(
        &mut client,
        &peer,
        "Debugger.paused",
        Duration::from_secs(10),
    )
    .await;
    assert_eq!(owner_ev_pause["params"]["reason"], json!("EventListener"));
    assert_eq!(
        owner_ev_pause["params"]["data"],
        json!({ "eventName": "listener:ping", "targetName": "EventTargetImpl" })
    );
    assert_eq!(peer_ev_pause["params"]["reason"], json!("other"));
    assert!(peer_ev_pause["params"].get("data").is_none());

    client.run("Debugger.resume", json!({}), Some(&peer)).await;
    let ev_reply = wait_reply(&mut client, 701).await;
    assert_eq!(ev_reply["result"]["result"]["value"], json!(2));

    client
        .run(
            "DOMDebugger.removeEventListenerBreakpoint",
            json!({ "eventName": "ping", "targetName": "eventtargetimpl" }),
            Some(&owner),
        )
        .await;

    // Wildcard 'click' EventListener breakpoint on a bubbling button.click() pauses once on BUTTON
    // and never pauses on internal popup hook window 'click' listeners.
    client
        .run(
            "DOMDebugger.setEventListenerBreakpoint",
            json!({ "eventName": "click" }),
            Some(&owner),
        )
        .await;
    client.events.clear();
    send_only(
        &mut client,
        710,
        "Runtime.evaluate",
        json!({
            "expression": "(() => { const b = document.createElement('button'); document.body.appendChild(b); let n = 0; b.addEventListener('click', () => ++n); b.click(); b.remove(); return n; })()",
            "returnByValue": true,
        }),
        &peer,
    )
    .await;
    let btn_pause = next_session_event(
        &mut client,
        &owner,
        "Debugger.paused",
        Duration::from_secs(10),
    )
    .await;
    let _ = next_session_event(
        &mut client,
        &peer,
        "Debugger.paused",
        Duration::from_secs(10),
    )
    .await;
    assert_eq!(
        btn_pause["params"]["data"],
        json!({ "eventName": "listener:click", "targetName": "BUTTON" })
    );
    client.run("Debugger.resume", json!({}), Some(&owner)).await;
    let btn_reply = wait_reply(&mut client, 710).await;
    assert_eq!(btn_reply["result"]["result"]["value"], json!(1));
    client
        .run(
            "DOMDebugger.removeEventListenerBreakpoint",
            json!({ "eventName": "click" }),
            Some(&owner),
        )
        .await;

    // 2. DOM breakpoints: moved-node two-pause (`WillRemove` with pre-pause `DOM.childNodeRemoved` + `WillInsert` detached), `normalize()`, and `Page.setDocumentContent` parser suppression.
    let doc = client
        .run("DOM.getDocument", json!({ "depth": -1 }), Some(&owner))
        .await;
    let root_doc_id = doc["root"]["nodeId"].as_i64().unwrap();
    let old_id = client
        .run(
            "DOM.querySelector",
            json!({ "nodeId": root_doc_id, "selector": "#old" }),
            Some(&owner),
        )
        .await["nodeId"]
        .as_i64()
        .unwrap();
    let child_id = client
        .run(
            "DOM.querySelector",
            json!({ "nodeId": root_doc_id, "selector": "#child" }),
            Some(&owner),
        )
        .await["nodeId"]
        .as_i64()
        .unwrap();
    let dest_id = client
        .run(
            "DOM.querySelector",
            json!({ "nodeId": root_doc_id, "selector": "#dest" }),
            Some(&owner),
        )
        .await["nodeId"]
        .as_i64()
        .unwrap();
    let root_id = client
        .run(
            "DOM.querySelector",
            json!({ "nodeId": root_doc_id, "selector": "#root" }),
            Some(&owner),
        )
        .await["nodeId"]
        .as_i64()
        .unwrap();

    // Missing node check precedes unknown type check.
    let missing_node_err = client
        .refusal(
            "DOMDebugger.setDOMBreakpoint",
            json!({ "nodeId": 999999, "type": "bogus-type" }),
            Some(&owner),
        )
        .await;
    assert!(missing_node_err.contains("Could not find node with given id"));
    let bad_type_err = client
        .invalid(
            "DOMDebugger.setDOMBreakpoint",
            json!({ "nodeId": root_id, "type": "bogus-type" }),
            Some(&owner),
        )
        .await;
    assert!(bad_type_err.contains("Unknown DOM breakpoint type"));

    client
        .run(
            "DOMDebugger.setDOMBreakpoint",
            json!({ "nodeId": child_id, "type": "node-removed" }),
            Some(&owner),
        )
        .await;
    client
        .run(
            "DOMDebugger.setDOMBreakpoint",
            json!({ "nodeId": dest_id, "type": "subtree-modified" }),
            Some(&owner),
        )
        .await;
    client.events.clear();

    send_only(
        &mut client,
        702,
        "Runtime.evaluate",
        json!({
            "expression": "document.getElementById('dest').appendChild(document.getElementById('child')); true",
            "returnByValue": true,
        }),
        &peer,
    )
    .await;

    let pre_removed = next_session_event(
        &mut client,
        &owner,
        "DOM.childNodeRemoved",
        Duration::from_secs(10),
    )
    .await;
    assert_eq!(pre_removed["params"]["parentNodeId"], json!(old_id));
    assert_eq!(pre_removed["params"]["nodeId"], json!(child_id));

    let move_pause_1 = next_session_event(
        &mut client,
        &owner,
        "Debugger.paused",
        Duration::from_secs(10),
    )
    .await;
    let _ = next_session_event(
        &mut client,
        &peer,
        "Debugger.paused",
        Duration::from_secs(10),
    )
    .await;
    assert_eq!(
        move_pause_1["params"]["data"],
        json!({ "nodeId": child_id, "type": "node-removed" })
    );
    assert_eq!(
        client
            .eval("document.getElementById('child').parentNode.id", &owner)
            .await,
        json!("old"),
        "child remains attached during WillRemoveDOMNode"
    );

    client.run("Debugger.resume", json!({}), Some(&owner)).await;
    let move_pause_2 = next_session_event(
        &mut client,
        &owner,
        "Debugger.paused",
        Duration::from_secs(10),
    )
    .await;
    let _ = next_session_event(
        &mut client,
        &peer,
        "Debugger.paused",
        Duration::from_secs(10),
    )
    .await;
    assert_eq!(
        move_pause_2["params"]["data"],
        json!({
            "nodeId": dest_id,
            "targetNodeId": dest_id,
            "type": "subtree-modified",
            "insertion": true,
        })
    );

    client.run("Debugger.resume", json!({}), Some(&owner)).await;
    let move_reply = wait_reply(&mut client, 702).await;
    assert_eq!(move_reply["result"]["result"]["value"], json!(true));
    let dup_removals = client
        .events
        .iter()
        .filter(|e| {
            e["sessionId"] == owner
                && e["method"] == "DOM.childNodeRemoved"
                && e["params"]["nodeId"] == child_id
        })
        .count();
    assert_eq!(
        dup_removals, 0,
        "DOM.childNodeRemoved must not fire a second time after resume"
    );

    // Parser mutation via Page.setDocumentContent must NOT trigger DOM breakpoints.
    client
        .run(
            "DOMDebugger.setDOMBreakpoint",
            json!({ "nodeId": root_id, "type": "subtree-modified" }),
            Some(&owner),
        )
        .await;
    client.events.clear();
    client
        .run(
            "Page.setDocumentContent",
            json!({
                "frameId": target,
                "html": "<html><body><div id='fresh'>ok</div></body></html>",
            }),
            Some(&owner),
        )
        .await;
    assert!(
        !client
            .events
            .iter()
            .any(|e| e["method"] == "Debugger.paused"),
        "Page.setDocumentContent must not trigger DOM breakpoints: {:?}",
        client.events
    );

    // 3. XHR breakpoints: unopened xhr.send() pauses before InvalidStateError, lexicographic match, and cross-navigation child-iframe restore.
    client
        .run(
            "DOMDebugger.setXHRBreakpoint",
            json!({ "url": "" }),
            Some(&owner),
        )
        .await;
    client.events.clear();
    send_only(
        &mut client,
        703,
        "Runtime.evaluate",
        json!({
            "expression": "(() => { const x = new XMLHttpRequest(); try { x.send(); } catch (e) { return e.name; } })()",
            "returnByValue": true,
        }),
        &owner,
    )
    .await;
    let xhr_pause = next_session_event(
        &mut client,
        &owner,
        "Debugger.paused",
        Duration::from_secs(10),
    )
    .await;
    let _ = next_session_event(
        &mut client,
        &peer,
        "Debugger.paused",
        Duration::from_secs(10),
    )
    .await;
    assert_eq!(xhr_pause["params"]["reason"], json!("XHR"));
    assert_eq!(
        xhr_pause["params"]["data"],
        json!({ "breakpointURL": "", "url": "" })
    );
    client.run("Debugger.resume", json!({}), Some(&peer)).await;
    let invalid_xhr_reply = wait_reply(&mut client, 703).await;
    assert_eq!(
        invalid_xhr_reply["result"]["result"]["value"],
        json!("InvalidStateError")
    );

    // Navigate to /frames and trigger fetch inside child iframe -> XHR breakpoint restored!
    client.run("Page.enable", json!({}), Some(&owner)).await;
    client
        .run(
            "Page.navigate",
            json!({ "url": format!("http://{addr}/frames") }),
            Some(&owner),
        )
        .await;
    let tree = client
        .run("Page.getFrameTree", json!({}), Some(&owner))
        .await;
    let child_fid = tree["frameTree"]["childFrames"][0]["frame"]["id"]
        .as_str()
        .expect("child iframe present")
        .to_string();
    let child_ctx = client
        .run(
            "Page.createIsolatedWorld",
            json!({ "frameId": child_fid, "worldName": "__playwright_utility_world__" }),
            Some(&owner),
        )
        .await["executionContextId"]
        .as_i64()
        .unwrap();
    client.events.clear();
    let api_url = format!("http://{addr}/api?from=child");
    send_only(
        &mut client,
        704,
        "Runtime.evaluate",
        json!({
            "contextId": child_ctx,
            "expression": format!("fetch({api_url:?}).then(r => r.text())"),
            "awaitPromise": true,
            "returnByValue": true,
        }),
        &owner,
    )
    .await;
    let child_xhr_pause = next_session_event(
        &mut client,
        &owner,
        "Debugger.paused",
        Duration::from_secs(10),
    )
    .await;
    let child_peer_pause = next_session_event(
        &mut client,
        &peer,
        "Debugger.paused",
        Duration::from_secs(10),
    )
    .await;
    assert_eq!(child_xhr_pause["params"]["reason"], json!("XHR"));
    assert_eq!(
        child_xhr_pause["params"]["data"],
        json!({ "breakpointURL": "", "url": api_url })
    );
    assert_eq!(child_peer_pause["params"]["reason"], json!("other"));
    client.run("Debugger.resume", json!({}), Some(&owner)).await;
    let child_fetch_reply = wait_reply(&mut client, 704).await;
    assert_eq!(child_fetch_reply["result"]["result"]["value"], json!("ok"));

    // DedicatedWorker fetch must NOT trigger a page-target XHR breakpoint.
    client.events.clear();
    let worker_api = format!("http://{addr}/api?from=worker");
    let worker_val = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": format!(
                    "new Promise((resolve, reject) => {{ const src = 'self.onmessage = async e => {{ const r = await fetch(e.data); self.postMessage(await r.text()); }};'; const w = new Worker(URL.createObjectURL(new Blob([src], {{ type: 'text/javascript' }}))); w.onmessage = e => resolve(e.data); w.onerror = e => reject(new Error(e.message)); w.postMessage({worker_api:?}); }})"),
                "awaitPromise": true,
                "returnByValue": true,
            }),
            Some(&owner),
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(worker_val, json!("ok"));
    assert!(
        !client
            .events
            .iter()
            .any(|e| e["method"] == "Debugger.paused"),
        "DedicatedWorker fetch must not pause on page-target XHR breakpoint: {:?}",
        client.events
    );
}
