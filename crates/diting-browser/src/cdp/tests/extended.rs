//! End-to-end tests for extended CDP domains: `DOM.*` tree/query/mutation,
//! `CSS.getComputedStyleForNode`, `DOMSnapshot.captureSnapshot`,
//! `Accessibility.*`, `Runtime.{getProperties,addBinding,compileScript,runScript}`,
//! `Network`/`Storage` cookies, `Page.{setDocumentContent,getResourceTree}`,
//! `Performance.getMetrics`, `Schema.getDomains`, and `DOMStorage.*`.

use super::*;

const SAMPLE: &str = "data:text/html,<!doctype html><html><head><title>CDP Demo</title></head>\
<body><h1 id=\"hdr\">Hello World</h1>\
<label for=\"email\">Email Address</label><input id=\"email\" type=\"text\" value=\"a@b.com\">\
<button id=\"go\" style=\"color:rgb(10, 20, 30)\">Submit</button>\
<div id=\"hidden\" style=\"display:none\">Secret</div></body></html>";

#[tokio::test]
async fn dom_tree_query_mutate_css_and_snapshot() {
    let (mut client, _) = connect(axum::Router::new()).await;
    let session = page_at(&mut client, 1, SAMPLE).await;
    let on = Some(session.as_str());

    let doc = client
        .run("DOM.getDocument", json!({ "depth": -1 }), on)
        .await;
    let root_id = doc["root"]["nodeId"].as_i64().unwrap();
    assert!(root_id > 0);
    assert_eq!(doc["root"]["nodeType"], 9);

    let q = client
        .run(
            "DOM.querySelector",
            json!({ "nodeId": root_id, "selector": "#go" }),
            on,
        )
        .await;
    let btn_id = q["nodeId"].as_i64().unwrap();
    assert!(btn_id > 0);

    client
        .run(
            "DOM.setAttributeValue",
            json!({ "nodeId": btn_id, "name": "data-k", "value": "v1" }),
            on,
        )
        .await;
    let attrs = client
        .run("DOM.getAttributes", json!({ "nodeId": btn_id }), on)
        .await;
    let attr_list = attrs["attributes"].as_array().unwrap();
    assert!(
        attr_list
            .windows(2)
            .any(|w| w[0] == "data-k" && w[1] == "v1")
    );

    let html = client
        .run("DOM.getOuterHTML", json!({ "nodeId": btn_id }), on)
        .await;
    assert!(
        html["outerHTML"]
            .as_str()
            .unwrap()
            .contains("data-k=\"v1\"")
    );

    let resolved = client
        .run("DOM.resolveNode", json!({ "nodeId": btn_id }), on)
        .await;
    assert_eq!(resolved["object"]["subtype"], "node");

    let css = client
        .run(
            "CSS.getComputedStyleForNode",
            json!({ "nodeId": btn_id }),
            on,
        )
        .await;
    let style_arr = css["computedStyle"].as_array().unwrap();
    assert!(
        style_arr
            .iter()
            .any(|p| p["name"] == "color" && p["value"].as_str().unwrap().contains("10"))
    );

    let search = client
        .run("DOM.performSearch", json!({ "query": "h1" }), on)
        .await;
    assert_eq!(search["resultCount"], 1);
    let sid = search["searchId"].as_str().unwrap().to_string();
    let res = client
        .run(
            "DOM.getSearchResults",
            json!({ "searchId": sid, "fromIndex": 0, "toIndex": 1 }),
            on,
        )
        .await;
    assert_eq!(res["nodeIds"].as_array().unwrap().len(), 1);
    client
        .run("DOM.discardSearchResults", json!({ "searchId": sid }), on)
        .await;

    let snap = client
        .run(
            "DOMSnapshot.captureSnapshot",
            json!({ "computedStyles": ["display", "color"] }),
            on,
        )
        .await;
    assert_eq!(snap["documents"].as_array().unwrap().len(), 1);
    assert!(!snap["strings"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn accessibility_tree_and_stable_ids() {
    let (mut client, _) = connect(axum::Router::new()).await;
    let session = page_at(&mut client, 1, SAMPLE).await;
    let on = Some(session.as_str());

    client.run("Accessibility.enable", json!({}), on).await;
    let tree1 = client
        .run("Accessibility.getFullAXTree", json!({}), on)
        .await;
    let nodes1 = tree1["nodes"].as_array().unwrap();
    assert_eq!(nodes1[0]["role"]["value"], "RootWebArea");
    assert_eq!(nodes1[0]["name"]["value"], "CDP Demo");

    let btn1 = nodes1
        .iter()
        .find(|n| n["role"]["value"] == "button" && n["name"]["value"] == "Submit")
        .expect("button in AX tree");
    let btn_ax_id = btn1["nodeId"].as_str().unwrap().to_string();
    let btn_backend_id = btn1["backendDOMNodeId"].as_i64().unwrap();

    // Label association for `<input id="email">`.
    let input = nodes1
        .iter()
        .find(|n| n["role"]["value"] == "textbox" && n["name"]["value"] == "Email Address")
        .expect("labeled textbox in AX tree");
    assert_eq!(input["value"]["value"], "a@b.com");

    // Mutate the DOM and verify button's AX nodeId and backendDOMNodeId stay stable.
    client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "document.body.appendChild(document.createElement('p')).textContent='added'" }),
            on,
        )
        .await;
    let queried = client
        .run(
            "Accessibility.queryAXTree",
            json!({ "role": "button", "accessibleName": "Submit" }),
            on,
        )
        .await;
    let qnodes = queried["nodes"].as_array().unwrap();
    assert_eq!(qnodes.len(), 1);
    assert_eq!(qnodes[0]["nodeId"], btn_ax_id);
    assert_eq!(qnodes[0]["backendDOMNodeId"], btn_backend_id);
}

#[tokio::test]
async fn runtime_properties_binding_compile_and_page_extras() {
    let (mut client, _) = connect(axum::Router::new()).await;
    let (target, session) = open_owned_page(&mut client, 1).await;
    let on = Some(session.as_str());

    client.run("Runtime.enable", json!({}), on).await;
    client.run("Page.enable", json!({}), on).await;

    // Page.setDocumentContent
    client
        .run(
            "Page.setDocumentContent",
            json!({ "frameId": target, "html": "<title>Injected</title><p id='p'>ok</p>" }),
            on,
        )
        .await;
    let title = client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "document.title", "returnByValue": true }),
            on,
        )
        .await;
    assert_eq!(title["result"]["value"], "Injected");

    // Runtime.getProperties
    let obj_id = handle_of(&mut client, &session, "({ a: 42, b: 'hi' })").await;
    let props = client
        .run(
            "Runtime.getProperties",
            json!({ "objectId": obj_id, "ownProperties": true }),
            on,
        )
        .await;
    let list = props["result"].as_array().unwrap();
    assert!(
        list.iter()
            .any(|p| p["name"] == "a" && p["value"]["value"] == 42)
    );
    assert!(
        list.iter()
            .any(|p| p["name"] == "b" && p["value"]["value"] == "hi")
    );

    // Runtime.addBinding + Runtime.bindingCalled
    client
        .run("Runtime.addBinding", json!({ "name": "sendToHost" }), on)
        .await;
    client.events.clear();
    client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "window.sendToHost('ping-123')" }),
            on,
        )
        .await;
    assert!(client.events.iter().any(|ev| {
        ev["method"] == "Runtime.bindingCalled"
            && ev["params"]["name"] == "sendToHost"
            && ev["params"]["payload"] == "ping-123"
    }));

    // Runtime.compileScript + Runtime.runScript
    let compiled = client
        .run(
            "Runtime.compileScript",
            json!({ "expression": "19 + 23", "sourceURL": "test.js", "persistScript": true }),
            on,
        )
        .await;
    let script_id = compiled["scriptId"].as_str().unwrap().to_string();
    let ran = client
        .run(
            "Runtime.runScript",
            json!({ "scriptId": script_id, "returnByValue": true }),
            on,
        )
        .await;
    assert_eq!(ran["result"]["value"], 42);

    // Network cookies
    client
        .run(
            "Network.setCookies",
            json!({
                "cookies": [{
                    "name": "sid",
                    "value": "xyz",
                    "domain": "example.com",
                    "path": "/"
                }]
            }),
            on,
        )
        .await;
    let got = client
        .run(
            "Network.getCookies",
            json!({ "urls": ["https://example.com/"] }),
            on,
        )
        .await;
    assert!(
        got["cookies"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "sid" && c["value"] == "xyz")
    );
    client
        .run("Network.clearBrowserCookies", json!({}), on)
        .await;
    let empty = client
        .run(
            "Network.getCookies",
            json!({ "urls": ["https://example.com/"] }),
            on,
        )
        .await;
    assert!(empty["cookies"].as_array().unwrap().is_empty());

    // Performance.getMetrics & Schema.getDomains & Page.getResourceTree
    client.run("Performance.enable", json!({}), on).await;
    let perf = client.run("Performance.getMetrics", json!({}), on).await;
    assert!(
        perf["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == "Nodes")
    );
    let schema = client.run("Schema.getDomains", json!({}), on).await;
    assert!(
        schema["domains"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["name"] == "Accessibility")
    );
    let res_tree = client.run("Page.getResourceTree", json!({}), on).await;
    assert_eq!(res_tree["frameTree"]["frame"]["id"], target);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interactive_js_dialogs_confirm_and_prompt() {
    let (mut client, _) = connect(axum::Router::new()).await;
    let session = page_at(&mut client, 1, "data:text/html,<!doctype html><p>hi</p>").await;
    let on = Some(session.as_str());
    client.run("Page.enable", json!({}), on).await;

    // Fire a confirm() without waiting for the reply yet so we can answer
    // Page.handleJavaScriptDialog while the eval is paused in op_dialog.
    let eval_msg = json!({
        "id": 9001,
        "method": "Runtime.evaluate",
        "params": { "expression": "confirm('proceed?') + '|' + prompt('name?', 'def')", "returnByValue": true },
        "sessionId": session,
    });
    client
        .ws
        .send(Message::Text(eval_msg.to_string().into()))
        .await
        .expect("send eval");

    // 1. Wait for confirm opening and accept it.
    loop {
        let frame = client
            .next_frame(Duration::from_secs(10))
            .await
            .expect("confirm opening");
        if frame["method"] == "Page.javascriptDialogOpening" {
            assert_eq!(frame["params"]["type"], "confirm");
            assert_eq!(frame["params"]["message"], "proceed?");
            break;
        }
    }
    client
        .ws
        .send(Message::Text(
            json!({
                "id": 9002,
                "method": "Page.handleJavaScriptDialog",
                "params": { "accept": true },
                "sessionId": session,
            })
            .to_string()
            .into(),
        ))
        .await
        .expect("answer confirm");

    // 2. Wait for prompt opening and answer with custom text.
    loop {
        let frame = client
            .next_frame(Duration::from_secs(10))
            .await
            .expect("prompt opening");
        if frame["method"] == "Page.javascriptDialogOpening" {
            assert_eq!(frame["params"]["type"], "prompt");
            assert_eq!(frame["params"]["message"], "name?");
            break;
        }
    }
    client
        .ws
        .send(Message::Text(
            json!({
                "id": 9003,
                "method": "Page.handleJavaScriptDialog",
                "params": { "accept": true, "promptText": "ada" },
                "sessionId": session,
            })
            .to_string()
            .into(),
        ))
        .await
        .expect("answer prompt");

    // 3. Collect the Runtime.evaluate reply.
    loop {
        let frame = client
            .next_frame(Duration::from_secs(10))
            .await
            .expect("eval reply");
        if frame.get("id").and_then(Value::as_u64) == Some(9001) {
            assert_eq!(frame["result"]["result"]["value"], "true|ada");
            break;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn round57_cdp_runtime_guards_oversized_oid_args_get_properties_bindings_and_internal_params()
{
    let (mut client, _) = connect(axum::Router::new()).await;
    let session = page_at(&mut client, 1, "data:text/html,<!doctype html><p>r57</p>").await;
    let on = Some(session.as_str());
    client.run("Runtime.enable", json!({}), on).await;

    // 1. Client-forged __ditingContexts cannot spoof a non-existent execution context.
    let spoof = client
        .refusal(
            "Runtime.evaluate",
            json!({
                "expression": "1",
                "contextId": 999999,
                "__ditingContexts": [999999]
            }),
            on,
        )
        .await;
    assert!(
        spoof.contains("Cannot find context"),
        "expected context refusal, got {spoof}"
    );

    // 2. Oversized objectId (>1024 bytes) is rejected cleanly as unparseable handle.
    let huge_oid = "x".repeat(4096);
    let bad_oid = client
        .refusal("Runtime.releaseObject", json!({ "objectId": huge_oid }), on)
        .await;
    assert!(!bad_oid.is_empty(), "expected refusal on huge objectId");

    // 3. Runtime.callFunctionOn caps arguments length at 1024.
    let too_many_args: Vec<Value> = (0..1025).map(|i| json!({ "value": i })).collect();
    let eval_ctx = client
        .run("Runtime.evaluate", json!({ "expression": "({})" }), on)
        .await;
    let oid = eval_ctx["result"]["objectId"].as_str().unwrap().to_string();
    let arg_err = client
        .invalid(
            "Runtime.callFunctionOn",
            json!({
                "objectId": oid,
                "functionDeclaration": "function() { return 1; }",
                "arguments": too_many_args
            }),
            on,
        )
        .await;
    assert!(
        arg_err.contains("Invalid parameters"),
        "expected invalid params refusal, got {arg_err}"
    );

    // 4. Runtime.getProperties terminates on a Proxy with an infinite
    //    getPrototypeOf chain and never triggers getters while minting handles.
    let proxy_eval = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": r#"(() => {
                    window.__getterCalls = 0;
                    const inner = { ok: 1 };
                    const base = { nested: inner };
                    Object.defineProperty(base, 'trap', {
                        enumerable: true,
                        get() { window.__getterCalls++; return { sneaky: 1 }; }
                    });
                    function makeProxy() {
                        return new Proxy(base, {
                            getPrototypeOf() { return makeProxy(); }
                        });
                    }
                    return makeProxy();
                })()"#
            }),
            on,
        )
        .await;
    let proxy_oid = proxy_eval["result"]["objectId"].as_str().unwrap();
    let props = client
        .run(
            "Runtime.getProperties",
            json!({ "objectId": proxy_oid }),
            on,
        )
        .await;
    let prop_list = props["result"].as_array().expect("result array");
    assert!(prop_list.iter().any(|p| p["name"] == "nested"));
    let getter_calls = client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "window.__getterCalls", "returnByValue": true }),
            on,
        )
        .await;
    assert_eq!(getter_calls["result"]["value"], 0);

    // 5. Runtime.addBinding rejects empty and oversized names.
    let empty_bind = client
        .invalid("Runtime.addBinding", json!({ "name": "" }), on)
        .await;
    assert!(
        empty_bind.contains("Invalid binding name"),
        "got {empty_bind}"
    );
    let long_bind = client
        .invalid("Runtime.addBinding", json!({ "name": "a".repeat(300) }), on)
        .await;
    assert!(
        long_bind.contains("Invalid binding name"),
        "got {long_bind}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn round58_cdp_target_nav_input_trace_webmcp_autofill_hardening() {
    let (mut client, _) = connect(axum::Router::new()).await;
    let target = client
        .run("Target.createTarget", json!({ "url": "about:blank" }), None)
        .await["targetId"]
        .as_str()
        .unwrap()
        .to_string();
    let session = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": target, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    let on = Some(session.as_str());

    // 1. Recursive Target.sendMessageToTarget is depth-capped (no stack/task DoS).
    let mut nested = json!({
        "id": 99,
        "method": "Runtime.evaluate",
        "params": { "expression": "1+1", "returnByValue": true }
    })
    .to_string();
    for depth in 0..6 {
        nested = json!({
            "id": 100 + depth,
            "method": "Target.sendMessageToTarget",
            "params": { "sessionId": session, "message": nested }
        })
        .to_string();
    }
    let _ = client
        .run(
            "Target.sendMessageToTarget",
            json!({ "sessionId": session, "message": nested }),
            None,
        )
        .await;
    // The depth-exceeded error must surface inside Target.receivedMessageFromTarget.
    let mut saw_depth_err = false;
    while let Some(ev) = client.next_frame(Duration::from_millis(200)).await {
        if ev
            .to_string()
            .contains("Nested Target.sendMessageToTarget depth exceeded")
        {
            saw_depth_err = true;
            break;
        }
    }
    assert!(
        saw_depth_err,
        "expected nested Target.sendMessageToTarget depth error event"
    );
    // Direct check: oversized message (>8 MiB) is rejected with -32602.
    let huge_msg = "x".repeat(8 * 1024 * 1024 + 1);
    let msg_err = client
        .invalid(
            "Target.sendMessageToTarget",
            json!({ "sessionId": session, "message": huge_msg }),
            None,
        )
        .await;
    assert!(msg_err.contains("maximum size"), "got {msg_err}");

    // 2. Target.createBrowserContext rejects malformed proxyServer and enforces 64 cap.
    // (Private-IP SSRF checks are also unit-tested deterministically in `cdp::params`
    // without racing process-wide `allow_local_tests()`.)
    let mut bad_proxies: Vec<String> = vec![
        "http://127.0.0.1:8080\r\nX-Evil: 1".to_string(),
        "ftp://127.0.0.1:8080".to_string(),
        "127.0.0.1:8080/smuggled?a=1".to_string(),
        format!("http://{}.example:8080", "a".repeat(1024)),
    ];
    if !diting::diting_net::env_allows_private_network() {
        bad_proxies.extend([
            "http://127.0.0.1:8080".to_string(),
            "http://169.254.169.254:80".to_string(),
            "http://[::1]:8080".to_string(),
        ]);
    }
    for bad in &bad_proxies {
        let err = client
            .invalid(
                "Target.createBrowserContext",
                json!({ "proxyServer": bad }),
                None,
            )
            .await;
        assert!(err.contains("proxyServer"), "bad={bad} got {err}");
    }
    let mut created_ctxs = Vec::new();
    for _ in 0..64 {
        let id = client
            .run(
                "Target.createBrowserContext",
                json!({ "proxyServer": "http://proxy.example.com:8080" }),
                None,
            )
            .await["browserContextId"]
            .as_str()
            .unwrap()
            .to_string();
        created_ctxs.push(id);
    }
    let cap_err = client
        .refusal("Target.createBrowserContext", json!({}), None)
        .await;
    assert!(cap_err.contains("limit"), "got {cap_err}");
    for cid in created_ctxs {
        let _ = client
            .run(
                "Target.disposeBrowserContext",
                json!({ "browserContextId": cid }),
                None,
            )
            .await;
    }

    // 3. Target.setDiscoverTargets / Target.setAutoAttach reject >64 filter entries,
    //    and Target.createTarget rejects control characters in URL.
    let big_filter: Vec<Value> = (0..65).map(|_| json!({ "type": "page" })).collect();
    let disc_err = client
        .invalid(
            "Target.setDiscoverTargets",
            json!({ "discover": true, "filter": big_filter }),
            None,
        )
        .await;
    assert!(disc_err.contains("filter"), "got {disc_err}");
    let url_err = client
        .invalid(
            "Target.createTarget",
            json!({ "url": "https://example.com/\r\nfoo" }),
            None,
        )
        .await;
    assert!(url_err.contains("Invalid target URL"), "got {url_err}");

    // 4. Page.navigate rejects CRLF header injection in referrer.
    let ref_err = client
        .invalid(
            "Page.navigate",
            json!({ "url": "about:blank", "referrer": "https://a.test/\r\nX-Injected: 1" }),
            on,
        )
        .await;
    assert!(ref_err.contains("referrer"), "got {ref_err}");

    // 5. Page.createIsolatedWorld rejects oversized worldName (>256).
    let world_err = client
        .invalid(
            "Page.createIsolatedWorld",
            json!({ "frameId": target, "worldName": "w".repeat(300) }),
            on,
        )
        .await;
    assert!(world_err.contains("worldName"), "got {world_err}");

    // 6. Input.dispatchTouchEvent rejects >64 touch points.
    let too_many_pts: Vec<Value> = (0..65).map(|i| json!({ "x": i, "y": i })).collect();
    let touch_err = client
        .invalid(
            "Input.dispatchTouchEvent",
            json!({ "type": "touchStart", "touchPoints": too_many_pts }),
            on,
        )
        .await;
    assert!(touch_err.contains("touchPoints"), "got {touch_err}");

    // 7. Tracing.start rejects invalid transferMode; syncId >256 rejected.
    let mode_err = client
        .invalid(
            "Tracing.start",
            json!({ "transferMode": "BogusMode" }),
            None,
        )
        .await;
    assert!(mode_err.contains("transferMode"), "got {mode_err}");
    let _ = client.run("Tracing.start", json!({}), None).await;
    let sync_err = client
        .invalid(
            "Tracing.recordClockSyncMarker",
            json!({ "syncId": "s".repeat(300) }),
            None,
        )
        .await;
    assert!(sync_err.contains("syncId"), "got {sync_err}");
    let _ = client.run("Tracing.end", json!({}), None).await;

    // 8. WebMCP rejects oversized toolName / invocationId; Autofill rejects fieldId<=0 / non-object card.
    let wm_err = client
        .invalid(
            "WebMCP.invokeTool",
            json!({ "frameId": target, "toolName": "t".repeat(300) }),
            on,
        )
        .await;
    assert!(!wm_err.is_empty());
    let wm_cancel_err = client
        .invalid(
            "WebMCP.cancelInvocation",
            json!({ "invocationId": "i".repeat(300) }),
            on,
        )
        .await;
    assert!(!wm_cancel_err.is_empty());
    let af_id_err = client
        .invalid("Autofill.trigger", json!({ "fieldId": 0 }), on)
        .await;
    assert!(af_id_err.contains("fieldId"), "got {af_id_err}");
    let af_card_err = client
        .invalid(
            "Autofill.trigger",
            json!({ "fieldId": 1, "card": "not-an-object" }),
            on,
        )
        .await;
    assert!(af_card_err.contains("card"), "got {af_card_err}");
}

#[tokio::test]
async fn get_outer_html_include_shadow_dom_and_native_media_error() {
    let (mut client, _) = connect(axum::Router::new()).await;
    let session = page_at(
        &mut client,
        1,
        "data:text/html,<!doctype html><html><body><div id=\"host\"></div><div id=\"closed\"></div></body></html>",
    )
    .await;
    let on = Some(session.as_str());

    // Attach open + closed shadow roots and verify DOM.getOuterHTML({ includeShadowDOM: true })
    // serializes both via native Element.prototype.getHTML.
    let _ = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": "(() => { \
                    const o = document.getElementById('host').attachShadow({ mode: 'open' }); \
                    o.innerHTML = '<span>open-shadow<br></span>'; \
                    const c = document.getElementById('closed').attachShadow({ mode: 'closed' }); \
                    c.innerHTML = '<em>closed-shadow</em>'; \
                    return true; \
                })()",
                "returnByValue": true
            }),
            on,
        )
        .await;
    let doc = client
        .run(
            "DOM.getDocument",
            json!({ "depth": -1, "pierce": true }),
            on,
        )
        .await;
    let root_id = doc["root"]["nodeId"].as_i64().unwrap();
    let html = client
        .run(
            "DOM.getOuterHTML",
            json!({ "nodeId": root_id, "includeShadowDOM": true }),
            on,
        )
        .await;
    let s = html["outerHTML"].as_str().unwrap();
    assert!(
        s.contains("<template shadowrootmode=\"open\"><span>open-shadow<br></span></template>"),
        "got {s}"
    );
    assert!(
        s.contains("<template shadowrootmode=\"closed\"><em>closed-shadow</em></template>"),
        "got {s}"
    );

    // Verify native MediaError WebIDL + error dispatch through media_hook.js.
    let media_res = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": "(async () => { \
                    let ctorThrew = false; try { new MediaError(); } catch (e) { ctorThrew = e instanceof TypeError; } \
                    let invThrew = false; try { Object.getOwnPropertyDescriptor(MediaError.prototype, 'code').get.call({}); } catch (e) { invThrew = e instanceof TypeError; } \
                    const v = document.createElement('video'); \
                    const errPromise = new Promise(res => v.addEventListener('error', () => res({ \
                        inst: v.error instanceof MediaError, \
                        tag: Object.prototype.toString.call(v.error), \
                        code: v.error && v.error.code, \
                        msg: v.error && v.error.message, \
                    }))); \
                    v.src = 'unsupported://bad'; \
                    const ev = await errPromise; \
                    return { ctorThrew, invThrew, c4: MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED, ev }; \
                })()",
                "awaitPromise": true,
                "returnByValue": true
            }),
            on,
        )
        .await;
    let val = &media_res["result"]["value"];
    assert_eq!(val["ctorThrew"], json!(true), "val={val}");
    assert_eq!(val["invThrew"], json!(true), "val={val}");
    assert_eq!(val["c4"], json!(4), "val={val}");
    assert_eq!(val["ev"]["inst"], json!(true), "val={val}");
    assert_eq!(val["ev"]["tag"], json!("[object MediaError]"), "val={val}");
    assert_eq!(val["ev"]["code"], json!(4), "val={val}");
}

#[tokio::test]
async fn cdp_dom_and_ax_helpers_cache_non_enumerably_and_observer_survives_console_clobber() {
    let (mut client, _) = connect(axum::Router::new()).await;
    let session = page_at(
        &mut client,
        1,
        "data:text/html,<!doctype html><html><body><div id='box' data-v='1'>hello</div></body></html>",
    )
    .await;
    let on = Some(session.as_str());

    client.run("DOM.enable", json!({}), on).await;
    // Page clobbers console.debug before DOM.getDocument installs its observer.
    client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "console.debug = function() {}; true", "returnByValue": true }),
            on,
        )
        .await;

    let doc = client
        .run("DOM.getDocument", json!({ "depth": -1 }), on)
        .await;
    let root_id = doc["root"]["nodeId"].as_i64().unwrap();
    let q = client
        .run(
            "DOM.querySelector",
            json!({ "nodeId": root_id, "selector": "#box" }),
            on,
        )
        .await;
    let box_id = q["nodeId"].as_i64().unwrap();
    assert!(box_id > 0);

    // ResolveNode exercises `dom_call(..., as_handle = true)` with cached helper.
    let resolved = client
        .run("DOM.resolveNode", json!({ "nodeId": box_id }), on)
        .await;
    assert_eq!(resolved["object"]["subtype"], json!("node"));

    // Accessibility uses cached `__diting_cdp_dom_init` + `__diting_cdp_ax_init`.
    let ax = client
        .run("Accessibility.getFullAXTree", json!({}), on)
        .await;
    assert!(ax["nodes"].as_array().is_some_and(|a| !a.is_empty()));

    // M8: Unprivileged `Runtime.evaluate` must see `__diting_cdp === undefined`,
    // `__diting_webmcp === undefined`, and `__diting_objects === undefined`, and
    // neither `__diting_cdp_dom_init` nor `__diting_cdp_ax_init` nor `__diting_cdp_dom`
    // may live on writable `globalThis`.
    let probe = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": "(() => ({ \
                    cdpUndef: typeof globalThis.__diting_cdp === 'undefined', \
                    webmcpUndef: typeof globalThis.__diting_webmcp === 'undefined', \
                    objectsUndef: typeof globalThis.__diting_objects === 'undefined', \
                    notOnGlobal: !('__diting_cdp_dom_init' in globalThis) && !('__diting_cdp_ax_init' in globalThis) && !('__diting_cdp_dom' in globalThis) && !('__diting_objects' in globalThis) \
                }))()",
                "returnByValue": true
            }),
            on,
        )
        .await;
    let pv = &probe["result"]["value"];
    assert_eq!(pv["cdpUndef"], json!(true), "pv={pv}");
    assert_eq!(pv["webmcpUndef"], json!(true), "pv={pv}");
    assert_eq!(pv["objectsUndef"], json!(true), "pv={pv}");
    assert_eq!(pv["notOnGlobal"], json!(true), "pv={pv}");

    // Mutate attribute while console.debug is clobbered; DOM.attributeModified must still arrive.
    client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "document.getElementById('box').setAttribute('data-v', '2'); true" }),
            on,
        )
        .await;
    let events = client
        .events_until("DOM.attributeModified", Duration::from_secs(2))
        .await;
    let ev = events
        .iter()
        .find(|e| e["method"] == "DOM.attributeModified")
        .unwrap_or_else(|| panic!("missing DOM.attributeModified in {events:?}"));
    assert_eq!(ev["params"]["nodeId"], json!(box_id));
    assert_eq!(ev["params"]["name"], json!("data-v"));
    assert_eq!(ev["params"]["value"], json!("2"));
}
