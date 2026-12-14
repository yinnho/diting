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
    assert!(attr_list
        .windows(2)
        .any(|w| w[0] == "data-k" && w[1] == "v1"));

    let html = client
        .run("DOM.getOuterHTML", json!({ "nodeId": btn_id }), on)
        .await;
    assert!(html["outerHTML"]
        .as_str()
        .unwrap()
        .contains("data-k=\"v1\""));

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
    assert!(style_arr
        .iter()
        .any(|p| p["name"] == "color" && p["value"].as_str().unwrap().contains("10")));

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
    assert!(list
        .iter()
        .any(|p| p["name"] == "a" && p["value"]["value"] == 42));
    assert!(list
        .iter()
        .any(|p| p["name"] == "b" && p["value"]["value"] == "hi"));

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
    assert!(got["cookies"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["name"] == "sid" && c["value"] == "xyz"));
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
    assert!(perf["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["name"] == "Nodes"));
    let schema = client.run("Schema.getDomains", json!({}), on).await;
    assert!(schema["domains"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["name"] == "Accessibility"));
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
        .send(Message::Text(eval_msg.to_string()))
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
            .to_string(),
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
            .to_string(),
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
