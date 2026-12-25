//! Playwright / CDP control-plane regression tests:
//! - `Browser.getWindowForTarget` / `Browser.getWindowBounds` / `Browser.setWindowBounds` / `Browser.setContentsSize`
//! - Full `browser.new_context()` -> `context.new_page()` handshake & cookie/storage isolation
//! - Multi-tab / popup (`window.open`, `<a target="_blank">`) target creation & auto-attach routing
//! - Multi-context `Browser.setDownloadBehavior` & `Page.setDownloadBehavior` + `DOM.setFileInputFiles`
//! - `Fetch.enable` (`continueRequest`/`fulfillRequest`/`failRequest`) + `Network.setExtraHTTPHeaders`

use super::*;

async fn wait_for_event(
    client: &mut Client,
    timeout: Duration,
    mut pred: impl FnMut(&Value) -> bool,
) -> Option<Value> {
    if let Some(pos) = client.events.iter().position(&mut pred) {
        return Some(client.events.remove(pos));
    }
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            return None;
        }
        let frame = client.next_frame(rem).await?;
        if pred(&frame) {
            return Some(frame);
        }
        client.events.push(frame);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn playwright_new_context_window_bounds_and_lifecycle() {
    let _net = crate::server::test_util::net_env_guard();
    let site = axum::Router::new().route(
        "/app",
        axum::routing::get(|| async {
            axum::response::Html(
                "<!doctype html><html><body><h1 id='h'>Ready</h1>\
                 <script>window.__resizes = 0; window.addEventListener('resize', () => { window.__resizes++; });</script>\
                 </body></html>",
            )
        }),
    );

    let (mut client, addr) = connect(site).await;
    let url = format!("http://{addr}/app");

    // 1. Create two isolated BrowserContexts (Playwright browser.new_context()).
    let ctx_a = client
        .run("Target.createBrowserContext", json!({}), None)
        .await["browserContextId"]
        .as_str()
        .unwrap()
        .to_string();
    let ctx_b = client
        .run("Target.createBrowserContext", json!({}), None)
        .await["browserContextId"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(ctx_a, ctx_b);

    // 2. Create one page target in each context and attach with flatten: true.
    let tid_a = client
        .run(
            "Target.createTarget",
            json!({ "url": "about:blank", "browserContextId": ctx_a }),
            None,
        )
        .await["targetId"]
        .as_str()
        .unwrap()
        .to_string();
    let tid_b = client
        .run(
            "Target.createTarget",
            json!({ "url": "about:blank", "browserContextId": ctx_b, "width": 900, "height": 640 }),
            None,
        )
        .await["targetId"]
        .as_str()
        .unwrap()
        .to_string();

    let sid_a = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": tid_a, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    let sid_b = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": tid_b, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();

    // 3. Browser.getWindowForTarget returns isolated windows per context and
    //    resolves omitted targetId from the attached page session.
    let win_a = client
        .run(
            "Browser.getWindowForTarget",
            json!({ "targetId": tid_a }),
            None,
        )
        .await;
    let win_a_from_session = client
        .run("Browser.getWindowForTarget", json!({}), Some(&sid_a))
        .await;
    assert_eq!(win_a["windowId"], win_a_from_session["windowId"]);

    let win_b = client
        .run(
            "Browser.getWindowForTarget",
            json!({ "targetId": tid_b }),
            None,
        )
        .await;
    let wid_a = win_a["windowId"].as_i64().unwrap();
    let wid_b = win_b["windowId"].as_i64().unwrap();
    assert_ne!(
        wid_a, wid_b,
        "distinct browser contexts must get distinct windowIds"
    );
    assert_eq!(win_b["bounds"]["width"], json!(900));
    assert_eq!(win_b["bounds"]["height"], json!(640));

    // Unknown targetId / windowId are refused.
    assert!(
        client
            .refusal(
                "Browser.getWindowForTarget",
                json!({ "targetId": "NONEXISTENT" }),
                None,
            )
            .await
            .contains("No target")
    );
    assert!(
        client
            .refusal(
                "Browser.getWindowBounds",
                json!({ "windowId": 99999 }),
                None
            )
            .await
            .contains("not found")
    );

    // Navigate page A and verify Browser.setWindowBounds persists and syncs viewport.
    client
        .run("Page.navigate", json!({ "url": url }), Some(&sid_a))
        .await;
    client
        .run(
            "Browser.setWindowBounds",
            json!({
                "windowId": wid_a,
                "bounds": { "left": 40, "top": 60, "width": 1024, "height": 768 }
            }),
            None,
        )
        .await;

    let got_a = client
        .run(
            "Browser.getWindowBounds",
            json!({ "windowId": wid_a }),
            None,
        )
        .await;
    assert_eq!(
        got_a["bounds"],
        json!({
            "left": 40,
            "top": 60,
            "width": 1024,
            "height": 768,
            "windowState": "normal"
        })
    );
    assert_eq!(
        client
            .eval("[window.innerWidth, window.innerHeight]", &sid_a)
            .await,
        json!([1024, 768]),
        "Browser.setWindowBounds must sync viewport width/height"
    );

    // Invalid state + geometry combo and negative dimensions are rejected (-32602).
    assert!(client
        .invalid(
            "Browser.setWindowBounds",
            json!({ "windowId": wid_a, "bounds": { "windowState": "maximized", "width": 800 } }),
            None,
        )
        .await
        .contains("cannot be combined"));
    assert!(
        client
            .invalid(
                "Browser.setWindowBounds",
                json!({ "windowId": wid_a, "bounds": { "width": -5 } }),
                None,
            )
            .await
            .contains("Invalid")
    );

    // Browser.setContentsSize also updates bounds & viewport.
    client
        .run(
            "Browser.setContentsSize",
            json!({ "windowId": wid_a, "width": 1110, "height": 710 }),
            None,
        )
        .await;
    assert_eq!(
        client
            .eval("[window.innerWidth, window.innerHeight]", &sid_a)
            .await,
        json!([1110, 710])
    );

    // 4. Emulation.setDeviceMetricsOverride pins viewport independently; clearing
    //    it restores the custom window bounds.
    client
        .run(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": 390,
                "height": 844,
                "deviceScaleFactor": 2,
                "mobile": true
            }),
            Some(&sid_a),
        )
        .await;
    assert_eq!(
        client
            .eval("[window.innerWidth, window.innerHeight]", &sid_a)
            .await,
        json!([390, 844])
    );
    client
        .run(
            "Emulation.clearDeviceMetricsOverride",
            json!({}),
            Some(&sid_a),
        )
        .await;
    assert_eq!(
        client
            .eval("[window.innerWidth, window.innerHeight]", &sid_a)
            .await,
        json!([1110, 710]),
        "clearing device metrics override must restore custom window bounds"
    );

    // 5. Cookie & localStorage isolation across ctx_a and ctx_b.
    client
        .run("Page.navigate", json!({ "url": url }), Some(&sid_b))
        .await;
    client
        .run(
            "Storage.setCookies",
            json!({
                "browserContextId": ctx_a,
                "cookies": [{ "name": "sid", "value": "alpha", "url": url }]
            }),
            None,
        )
        .await;
    client
        .eval("localStorage.setItem('who', 'ctx_a'); true", &sid_a)
        .await;
    client
        .eval("localStorage.setItem('who', 'ctx_b'); true", &sid_b)
        .await;

    let cookies_a = client
        .run(
            "Storage.getCookies",
            json!({ "browserContextId": ctx_a }),
            None,
        )
        .await;
    let cookies_b = client
        .run(
            "Storage.getCookies",
            json!({ "browserContextId": ctx_b }),
            None,
        )
        .await;
    assert_eq!(cookies_a["cookies"].as_array().unwrap().len(), 1);
    assert_eq!(cookies_b["cookies"].as_array().unwrap().len(), 0);
    assert_eq!(
        client.eval("localStorage.getItem('who')", &sid_a).await,
        json!("ctx_a")
    );
    assert_eq!(
        client.eval("localStorage.getItem('who')", &sid_b).await,
        json!("ctx_b")
    );

    // 6. Target.disposeBrowserContext cleanly tears down targets, sessions, and windows.
    client
        .run(
            "Target.disposeBrowserContext",
            json!({ "browserContextId": ctx_a }),
            None,
        )
        .await;
    client.assert_gone(&sid_a).await;
    assert!(
        client
            .refusal(
                "Browser.getWindowBounds",
                json!({ "windowId": wid_a }),
                None
            )
            .await
            .contains("not found")
    );
    // Context B survives unaffected.
    assert_eq!(
        client.eval("localStorage.getItem('who')", &sid_b).await,
        json!("ctx_b")
    );
    client
        .run(
            "Target.disposeBrowserContext",
            json!({ "browserContextId": ctx_b }),
            None,
        )
        .await;
    client.assert_gone(&sid_b).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn popup_window_open_and_target_blank_route_to_attachable_target() {
    let _net = crate::server::test_util::net_env_guard();
    let site = axum::Router::new()
        .route(
            "/opener",
            axum::routing::get(|| async {
                axum::response::Html(
                    "<!doctype html><html><body>\
                     <a id='lnk' href='/tab-dest' target='_blank'>Open Tab</a>\
                     </body></html>",
                )
            }),
        )
        .route(
            "/popup-dest",
            axum::routing::get(|| async {
                axum::response::Html(
                    "<!doctype html><html><head><title>PopupPage</title></head><body><div id='p'>Hello Popup</div></body></html>",
                )
            }),
        )
        .route(
            "/tab-dest",
            axum::routing::get(|| async {
                axum::response::Html(
                    "<!doctype html><html><head><title>BlankTab</title></head><body><div id='t'>Hello Blank Tab</div></body></html>",
                )
            }),
        );

    let (mut client, addr) = connect(site).await;
    client
        .run(
            "Target.setDiscoverTargets",
            json!({ "discover": true }),
            None,
        )
        .await;
    client
        .run(
            "Target.setAutoAttach",
            json!({ "autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true }),
            None,
        )
        .await;

    let opener_tid = client
        .run(
            "Target.createTarget",
            json!({ "url": format!("http://{addr}/opener") }),
            None,
        )
        .await["targetId"]
        .as_str()
        .unwrap()
        .to_string();
    let opener_sid = wait_for_event(&mut client, Duration::from_secs(5), |f| {
        f["method"] == "Target.attachedToTarget"
            && f["params"]["targetInfo"]["targetId"] == opener_tid
    })
    .await
    .expect("opener attachedToTarget")["params"]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    client.events.clear();

    // 1. Trigger window.open() popup.
    client
        .eval(
            &format!("window.open('http://{addr}/popup-dest', '_blank'); true"),
            &opener_sid,
        )
        .await;

    let created = wait_for_event(&mut client, Duration::from_secs(5), |f| {
        f["method"] == "Target.targetCreated" && f["params"]["targetInfo"]["openerId"] == opener_tid
    })
    .await
    .expect("Target.targetCreated with openerId for window.open");
    let popup_tid = created["params"]["targetInfo"]["targetId"]
        .as_str()
        .unwrap()
        .to_string();

    let attached = wait_for_event(&mut client, Duration::from_secs(5), |f| {
        f["method"] == "Target.attachedToTarget"
            && f["params"]["targetInfo"]["targetId"] == popup_tid
    })
    .await
    .expect("Target.attachedToTarget for popup");
    let popup_sid = attached["params"]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();

    // Wait briefly for background popup navigation to commit.
    let mut popup_text = Value::Null;
    for _ in 0..40 {
        popup_text = client
            .eval(
                "document.getElementById('p') ? document.getElementById('p').textContent : ''",
                &popup_sid,
            )
            .await;
        if popup_text == json!("Hello Popup") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(popup_text, json!("Hello Popup"));

    // Window lookup succeeds for popup target too.
    let popup_win = client
        .run(
            "Browser.getWindowForTarget",
            json!({ "targetId": popup_tid }),
            None,
        )
        .await;
    assert!(popup_win["windowId"].as_i64().unwrap_or(0) >= 1);

    // 2. Trigger <a target="_blank"> click popup.
    client.events.clear();
    client
        .eval("document.getElementById('lnk').click(); true", &opener_sid)
        .await;
    let tab_attached = wait_for_event(&mut client, Duration::from_secs(5), |f| {
        f["method"] == "Target.attachedToTarget"
            && f["params"]["targetInfo"]["openerId"] == opener_tid
    })
    .await
    .expect("Target.attachedToTarget for target=_blank");
    let tab_sid = tab_attached["params"]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();

    let mut tab_text = Value::Null;
    for _ in 0..40 {
        tab_text = client
            .eval(
                "document.getElementById('t') ? document.getElementById('t').textContent : ''",
                &tab_sid,
            )
            .await;
        if tab_text == json!("Hello Blank Tab") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(tab_text, json!("Hello Blank Tab"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn per_context_download_behavior_and_file_input_upload() {
    let _net = crate::server::test_util::net_env_guard();
    let site = axum::Router::new()
        .route(
            "/upload",
            axum::routing::get(|| async {
                axum::response::Html(
                    "<!doctype html><html><body>\
                     <input id='up' type='file' multiple>\
                     <a id='dl' href='/file.txt' download='report.txt'>Download</a>\
                     <script>\
                       window.__ev = [];\
                       const inp = document.getElementById('up');\
                       inp.addEventListener('input', () => window.__ev.push('input'));\
                       inp.addEventListener('change', () => window.__ev.push('change'));\
                     </script></body></html>",
                )
            }),
        )
        .route(
            "/file.txt",
            axum::routing::get(|| async {
                (
                    [
                        (axum::http::header::CONTENT_TYPE, "text/plain"),
                        (
                            axum::http::header::CONTENT_DISPOSITION,
                            "attachment; filename=\"report.txt\"",
                        ),
                    ],
                    "quarterly-metrics-ok",
                )
            }),
        );

    let (mut client, addr) = connect(site).await;
    let ctx_a = client
        .run("Target.createBrowserContext", json!({}), None)
        .await["browserContextId"]
        .as_str()
        .unwrap()
        .to_string();
    let ctx_b = client
        .run("Target.createBrowserContext", json!({}), None)
        .await["browserContextId"]
        .as_str()
        .unwrap()
        .to_string();

    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();

    // Configure two different download directories for ctx_a and ctx_b on the SAME socket.
    client
        .run(
            "Browser.setDownloadBehavior",
            json!({
                "behavior": "allow",
                "downloadPath": dir_a.path().to_string_lossy(),
                "browserContextId": ctx_a,
                "eventsEnabled": true
            }),
            None,
        )
        .await;
    client
        .run(
            "Browser.setDownloadBehavior",
            json!({
                "behavior": "allow",
                "downloadPath": dir_b.path().to_string_lossy(),
                "browserContextId": ctx_b,
                "eventsEnabled": true
            }),
            None,
        )
        .await;

    let tid_a = client
        .run(
            "Target.createTarget",
            json!({ "url": format!("http://{addr}/upload"), "browserContextId": ctx_a }),
            None,
        )
        .await["targetId"]
        .as_str()
        .unwrap()
        .to_string();
    let sid_a = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": tid_a, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    client.run("Page.enable", json!({}), Some(&sid_a)).await;
    client.run("DOM.enable", json!({}), Some(&sid_a)).await;

    // 1. Trigger download in ctx_a — must land in dir_a (not overwritten by ctx_b) and emit events + filePath.
    client.events.clear();
    client
        .eval("document.getElementById('dl').click(); true", &sid_a)
        .await;

    let begin = wait_for_event(&mut client, Duration::from_secs(5), |f| {
        f["method"] == "Browser.downloadWillBegin"
    })
    .await
    .expect("Browser.downloadWillBegin for ctx_a");
    assert_eq!(begin["params"]["suggestedFilename"], json!("report.txt"));

    let done = wait_for_event(&mut client, Duration::from_secs(5), |f| {
        f["method"] == "Browser.downloadProgress" && f["params"]["state"] == json!("completed")
    })
    .await
    .expect("Browser.downloadProgress completed");
    let saved_path = done["params"]["filePath"]
        .as_str()
        .expect("completed downloadProgress must carry filePath");
    assert_eq!(
        std::fs::read_to_string(saved_path).unwrap(),
        "quarterly-metrics-ok"
    );
    assert!(
        std::path::Path::new(saved_path).starts_with(std::fs::canonicalize(dir_a.path()).unwrap()),
        "ctx_a download must stay isolated in dir_a, got {saved_path}"
    );

    // 2. Page.setDownloadBehavior is accepted on page sessions too.
    assert_eq!(
        client
            .run(
                "Page.setDownloadBehavior",
                json!({ "behavior": "deny" }),
                Some(&sid_a),
            )
            .await,
        json!({})
    );

    // 3. DOM.setFileInputFiles populates real File bytes, MIME, lastModified & fires input+change.
    let upload_file = dir_a.path().join("sample.json");
    std::fs::write(&upload_file, b"{\"ok\":42}").unwrap();

    let doc = client.run("DOM.getDocument", json!({}), Some(&sid_a)).await;
    let root_id = doc["root"]["nodeId"].as_i64().unwrap();
    let input_id = client
        .run(
            "DOM.querySelector",
            json!({ "nodeId": root_id, "selector": "#up" }),
            Some(&sid_a),
        )
        .await["nodeId"]
        .as_i64()
        .unwrap();

    client
        .run(
            "DOM.setFileInputFiles",
            json!({
                "nodeId": input_id,
                "files": [upload_file.to_string_lossy()]
            }),
            Some(&sid_a),
        )
        .await;

    let file_info = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": "(async () => { const f = document.getElementById('up').files[0]; return { name: f.name, size: f.size, type: f.type, lastModified: f.lastModified, text: await f.text(), events: window.__ev }; })()",
                "awaitPromise": true,
                "returnByValue": true
            }),
            Some(&sid_a),
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(file_info["name"], json!("sample.json"));
    assert_eq!(file_info["size"], json!(9));
    assert_eq!(file_info["type"], json!("application/json"));
    assert!(file_info["lastModified"].as_i64().unwrap_or(0) > 0);
    assert_eq!(file_info["text"], json!("{\"ok\":42}"));
    assert_eq!(file_info["events"], json!(["input", "change"]));

    // Clearing with empty files array resets input.files cleanly.
    client
        .run(
            "DOM.setFileInputFiles",
            json!({ "nodeId": input_id, "files": [] }),
            Some(&sid_a),
        )
        .await;
    assert_eq!(
        client
            .eval("document.getElementById('up').files.length", &sid_a)
            .await,
        json!(0)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fetch_interception_and_network_extra_headers_playwright_route_pattern() {
    let _net = crate::server::test_util::net_env_guard();
    let site = axum::Router::new()
        .route(
            "/page",
            axum::routing::get(|| async {
                axum::response::Html("<!doctype html><html><body>OK</body></html>")
            }),
        )
        .route(
            "/echo",
            axum::routing::get(|headers: axum::http::HeaderMap| async move {
                let extra = headers
                    .get("x-agent-token")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let route_hdr = headers
                    .get("x-route-injected")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                axum::Json(json!({ "extra": extra, "route": route_hdr }))
            }),
        );

    let (mut client, addr) = connect(site).await;
    let (_, session) = open_owned_page(&mut client, 1).await;
    client
        .run("Network.enable", json!({}), Some(&session))
        .await;
    client
        .run(
            "Network.setExtraHTTPHeaders",
            json!({ "headers": { "X-Agent-Token": "tok-123" } }),
            Some(&session),
        )
        .await;
    client
        .run(
            "Page.navigate",
            json!({ "url": format!("http://{addr}/page") }),
            Some(&session),
        )
        .await;

    // 1. Extra HTTP header reaches backend on fetch().
    let direct = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": "fetch('/echo').then(r => r.json())",
                "awaitPromise": true,
                "returnByValue": true
            }),
            Some(&session),
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(direct["extra"], json!("tok-123"));

    // 2. Enable Fetch interception for /echo, /mocked, and /blocked.
    client
        .run(
            "Fetch.enable",
            json!({ "patterns": [{ "urlPattern": "*" }] }),
            Some(&session),
        )
        .await;

    // 2a. Fetch.continueRequest injecting a custom header.
    let eval_id = 7001u64;
    let msg = json!({
        "id": eval_id,
        "method": "Runtime.evaluate",
        "params": {
            "expression": "fetch('/echo').then(r => r.json())",
            "awaitPromise": true,
            "returnByValue": true
        },
        "sessionId": session
    });
    client
        .ws
        .send(Message::Text(msg.to_string().into()))
        .await
        .unwrap();

    let pause = wait_for_event(&mut client, Duration::from_secs(10), |f| {
        f["method"] == "Fetch.requestPaused"
    })
    .await
    .expect("Fetch.requestPaused for /echo");
    let pid = pause["params"]["requestId"].as_str().unwrap().to_string();
    client
        .run(
            "Fetch.continueRequest",
            json!({
                "requestId": pid,
                "headers": [
                    { "name": "X-Route-Injected", "value": "yes-route" },
                    { "name": "X-Agent-Token", "value": "tok-123" }
                ]
            }),
            Some(&session),
        )
        .await;

    let eval_reply = loop {
        let frame = client.next_frame(Duration::from_secs(10)).await.unwrap();
        if frame.get("id").and_then(Value::as_u64) == Some(eval_id) {
            break frame;
        }
        client.events.push(frame);
    };
    assert_eq!(
        eval_reply["result"]["result"]["value"]["route"],
        json!("yes-route")
    );
    assert_eq!(
        eval_reply["result"]["result"]["value"]["extra"],
        json!("tok-123")
    );

    // 2b. Fetch.fulfillRequest mocks a JSON response.
    use base64::Engine as _;
    let fulfill_id = 7002u64;
    client
        .ws
        .send(Message::Text(
            json!({
                "id": fulfill_id,
                "method": "Runtime.evaluate",
                "params": {
                    "expression": "fetch('/mocked').then(r => r.json())",
                    "awaitPromise": true,
                    "returnByValue": true
                },
                "sessionId": session
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let pause_mock = wait_for_event(&mut client, Duration::from_secs(10), |f| {
        f["method"] == "Fetch.requestPaused"
    })
    .await
    .expect("Fetch.requestPaused for /mocked");
    let mock_pid = pause_mock["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_string();
    let mock_body = base64::engine::general_purpose::STANDARD.encode(b"{\"mocked\":true}");
    client
        .run(
            "Fetch.fulfillRequest",
            json!({
                "requestId": mock_pid,
                "responseCode": 200,
                "responseHeaders": [{ "name": "Content-Type", "value": "application/json" }],
                "body": mock_body
            }),
            Some(&session),
        )
        .await;
    let mock_reply = loop {
        let frame = client.next_frame(Duration::from_secs(10)).await.unwrap();
        if frame.get("id").and_then(Value::as_u64) == Some(fulfill_id) {
            break frame;
        }
        client.events.push(frame);
    };
    assert_eq!(
        mock_reply["result"]["result"]["value"],
        json!({ "mocked": true })
    );

    // 2c. Fetch.failRequest aborts the request cleanly.
    let fail_id = 7003u64;
    client
        .ws
        .send(Message::Text(
            json!({
                "id": fail_id,
                "method": "Runtime.evaluate",
                "params": {
                    "expression": "fetch('/blocked').then(() => 'ok').catch(() => 'aborted')",
                    "awaitPromise": true,
                    "returnByValue": true
                },
                "sessionId": session
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let pause_fail = wait_for_event(&mut client, Duration::from_secs(10), |f| {
        f["method"] == "Fetch.requestPaused"
    })
    .await
    .expect("Fetch.requestPaused for /blocked");
    let fail_pid = pause_fail["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_string();
    client
        .run(
            "Fetch.failRequest",
            json!({ "requestId": fail_pid, "errorReason": "BlockedByClient" }),
            Some(&session),
        )
        .await;
    let fail_reply = loop {
        let frame = client.next_frame(Duration::from_secs(10)).await.unwrap();
        if frame.get("id").and_then(Value::as_u64) == Some(fail_id) {
            break frame;
        }
        client.events.push(frame);
    };
    assert_eq!(fail_reply["result"]["result"]["value"], json!("aborted"));
}

#[tokio::test]
async fn disconnect_disposes_owned_browser_contexts_past_64_limit() {
    let (mut probe, addr) = connect(axum::Router::new()).await;
    let ws_url = format!(
        "ws://{addr}/devtools/browser/{}",
        super::super::browser_id()
    );

    // Create and abandon > MAX_BROWSER_CONTEXTS (64) contexts across sequential
    // clients without calling Target.disposeBrowserContext. Every disconnect
    // must dispose the client's owned contexts so the 65th+ client succeeds.
    for i in 0..70u32 {
        let mut client = open_socket(&ws_url).await;
        let res = client
            .run("Target.createBrowserContext", json!({}), None)
            .await;
        let ctx_id = res["browserContextId"]
            .as_str()
            .unwrap_or_else(|| panic!("iteration {i} failed to allocate context: {res}"));
        assert!(!ctx_id.is_empty());
        drop(client);
    }

    // Confirm all 70 abandoned contexts are reclaimed promptly.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let list = probe
            .run("Target.getBrowserContexts", json!({}), None)
            .await;
        let ids = list["browserContextIds"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if ids.is_empty() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "leaked browser contexts after client disconnects: {ids:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Regression: `Page.bringToFront` must activate the target and restore
/// `document.visibilityState === "visible"` after another target became active.
#[tokio::test]
async fn page_bring_to_front_updates_visibility_state() {
    let (mut client, _addr) = connect(axum::Router::new()).await;
    let t1 = client
        .run("Target.createTarget", json!({ "url": "about:blank" }), None)
        .await["targetId"]
        .as_str()
        .unwrap()
        .to_string();
    let s1 = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": t1, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    let t2 = client
        .run("Target.createTarget", json!({ "url": "about:blank" }), None)
        .await["targetId"]
        .as_str()
        .unwrap()
        .to_string();
    let s2 = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": t2, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();

    // Creating t2 made t1 hidden.
    let v1_before = client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "document.visibilityState", "returnByValue": true }),
            Some(&s1),
        )
        .await["result"]["value"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(v1_before, "hidden");

    // Page.bringToFront on s1 restores s1 to visible and demotes s2 to hidden.
    client.run("Page.bringToFront", json!({}), Some(&s1)).await;
    let v1_after = client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "document.visibilityState", "returnByValue": true }),
            Some(&s1),
        )
        .await["result"]["value"]
        .as_str()
        .unwrap()
        .to_string();
    let v2_after = client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "document.visibilityState", "returnByValue": true }),
            Some(&s2),
        )
        .await["result"]["value"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(v1_after, "visible");
    assert_eq!(v2_after, "hidden");
}

/// Regression: CDP isolated worlds (Playwright `UtilityScript`) must be exempt
/// from host-page `Content-Security-Policy: script-src 'self'` eval blocks,
/// while the page's main world still enforces CSP eval disallowance.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn isolated_world_exempt_from_host_page_csp_eval_block() {
    use axum::response::IntoResponse;
    let _net = crate::server::test_util::net_env_guard();
    let app = axum::Router::new()
        .route(
            "/strict-csp",
            axum::routing::get(|| async {
                (
                    [(
                        axum::http::header::CONTENT_SECURITY_POLICY,
                        "default-src 'self'; script-src 'self'",
                    )],
                    axum::response::Html(
                        "<!doctype html><html><body><h1 id='h'>CSP-OK</h1><script src='/probe.js'></script></body></html>",
                    ),
                )
                    .into_response()
            }),
        )
        .route(
            "/probe.js",
            axum::routing::get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "application/javascript")],
                    "window.__mainEvalErr = (() => { try { return eval('1+1'); } catch (e) { return e.name; } })();",
                )
                    .into_response()
            }),
        );
    let (mut client, addr) = connect(app).await;
    let t = client
        .run("Target.createTarget", json!({ "url": "about:blank" }), None)
        .await["targetId"]
        .as_str()
        .unwrap()
        .to_string();
    let sid = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": t, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    client.run("Page.enable", json!({}), Some(&sid)).await;
    client.run("Runtime.enable", json!({}), Some(&sid)).await;
    client
        .run(
            "Page.navigate",
            json!({ "url": format!("http://{addr}/strict-csp") }),
            Some(&sid),
        )
        .await;
    let _ = client.next_event(Duration::from_millis(250)).await;

    // Host page script's `eval` must still be blocked by strict CSP.
    let main_eval = client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "window.__mainEvalErr", "returnByValue": true }),
            Some(&sid),
        )
        .await;
    assert_eq!(main_eval["result"]["value"], "EvalError", "{main_eval}");

    // Isolated world `Runtime.evaluate` and `Runtime.callFunctionOn` (exact
    // Playwright UtilityScript path) must bypass host-page `script-src` eval CSP.
    let world_ctx = client
        .run(
            "Page.createIsolatedWorld",
            json!({ "frameId": t, "worldName": "__playwright_utility_world__" }),
            Some(&sid),
        )
        .await["executionContextId"]
        .as_i64()
        .unwrap();
    let iso_eval = client
        .run(
            "Runtime.evaluate",
            json!({
                "contextId": world_ctx,
                "expression": "eval('document.getElementById(\"h\").textContent')",
                "returnByValue": true
            }),
            Some(&sid),
        )
        .await;
    assert_eq!(iso_eval["result"]["value"], "CSP-OK", "{iso_eval}");

    let iso_call = client
        .run(
            "Runtime.callFunctionOn",
            json!({
                "executionContextId": world_ctx,
                "functionDeclaration": "function() { return (new Function('return document.getElementById(\"h\").textContent'))(); }",
                "returnByValue": true
            }),
            Some(&sid),
        )
        .await;
    assert_eq!(iso_call["result"]["value"], "CSP-OK", "{iso_call}");

    // Isolated-world DOM membrane Proxies (`document` and `Element`) must unwrap
    // cleanly for native WebIDL APIs (MutationObserver, IntersectionObserver,
    // ResizeObserver, Range) that Playwright's InjectedScript calls inside its
    // utility world, while preserving `el.ownerDocument === document` identity.
    let iso_dom = client
        .run(
            "Runtime.evaluate",
            json!({
                "contextId": world_ctx,
                "expression": "(() => { const el = document.getElementById('h'); new MutationObserver(() => {}).observe(document, { childList: true, subtree: true }); new MutationObserver(() => {}).observe(el, { attributes: true }); new IntersectionObserver(() => {}).observe(el); new ResizeObserver(() => {}).observe(el); const r = document.createRange(); r.selectNode(el); const cn = el.childNodes; const all0 = document.all[0]; return { ownerEq: el.ownerDocument === document, rootEq: el.getRootNode() === document, rangeTxt: r.toString(), cnLen: cn.length, cn0Type: cn[0] && cn[0].nodeType, cn0Val: cn[0] && cn[0].nodeValue, all0Type: all0 && all0.nodeType }; })()",
                "returnByValue": true
            }),
            Some(&sid),
        )
        .await;
    assert_eq!(iso_dom["result"]["value"]["ownerEq"], true, "{iso_dom}");
    assert_eq!(iso_dom["result"]["value"]["rootEq"], true, "{iso_dom}");
    assert_eq!(
        iso_dom["result"]["value"]["rangeTxt"], "CSP-OK",
        "{iso_dom}"
    );
    assert_eq!(iso_dom["result"]["value"]["cnLen"], 1, "{iso_dom}");
    assert_eq!(iso_dom["result"]["value"]["cn0Type"], 3, "{iso_dom}");
    assert_eq!(iso_dom["result"]["value"]["cn0Val"], "CSP-OK", "{iso_dom}");
    assert_eq!(iso_dom["result"]["value"]["all0Type"], 1, "{iso_dom}");
}

#[tokio::test]
async fn isolated_world_full_membrane_bindings_resolve_node_and_child_iframe_isolation() {
    use axum::response::IntoResponse;
    let _net = crate::server::test_util::net_env_guard();
    let page_html = concat!(
        "<!doctype html><html><body>",
        "<h1 id=\"h\" data-k=\"v\">Main</h1>",
        "<form id=\"f\"><input id=\"inp\" name=\"user\" value=\"ok\"></form>",
        "<iframe id=\"fr\" srcdoc=\"<!doctype html><html><body>",
        "<h1 id='ch' style='color:rgb(40,50,60)'>Child</h1>",
        "<script>",
        "document.__childDocExp = 'CHILD_DOC';",
        "document.getElementById('ch').__childElExp = 'CHILD_EL';",
        "</script></body></html>\"></iframe>",
        "<script>",
        "window.__mainGlobalSecret = 'MAIN_WIN';",
        "document.__mainDocExp = 'MAIN_DOC';",
        "history.__mainHistExp = 'MAIN_HIST';",
        "document.getElementById('h').__mainElExp = 'MAIN_EL';",
        "document.getElementById('f').__mainFormExp = 'MAIN_FORM';",
        "document.querySelector = () => 'HIJACKED';",
        "Element.prototype.getAttribute = () => 'HIJACKED';",
        "</script></body></html>"
    );
    let app = axum::Router::new().route(
        "/",
        axum::routing::get(move || async move { axum::response::Html(page_html).into_response() }),
    );
    let (mut client, addr) = connect(app).await;
    let t = client
        .run("Target.createTarget", json!({ "url": "about:blank" }), None)
        .await["targetId"]
        .as_str()
        .unwrap()
        .to_string();
    let sid = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": t, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    client.run("Page.enable", json!({}), Some(&sid)).await;
    client.run("Runtime.enable", json!({}), Some(&sid)).await;
    client.run("DOM.enable", json!({}), Some(&sid)).await;
    client
        .run(
            "Page.navigate",
            json!({ "url": format!("http://{addr}/") }),
            Some(&sid),
        )
        .await;
    let _ = client.next_event(Duration::from_millis(250)).await;

    let iso_ctx = client
        .run(
            "Page.createIsolatedWorld",
            json!({ "frameId": t, "worldName": "audit_world" }),
            Some(&sid),
        )
        .await["executionContextId"]
        .as_i64()
        .unwrap();

    // Wave 1 + Wave 2: String(window), NodeFilter constants, top/parent/frames isolation,
    // tamper immunity, collection/traversal/event/MutationObserver identity & expando isolation,
    // reverse-leak prevention, form exotic properties, customElements === null.
    let res = client
        .run(
            "Runtime.evaluate",
            json!({
                "contextId": iso_ctx,
                "expression": r#"(() => {
                    document.__isoDocSecret = 99;
                    const h = document.getElementById('h');
                    const f = document.getElementById('f');
                    const inp = document.getElementById('inp');
                    let evOk = false;
                    h.addEventListener('x', function(e) {
                        evOk = (this === h && e.target === h && e.currentTarget === h && e.target.__mainElExp === undefined);
                    });
                    h.dispatchEvent(new CustomEvent('x', { detail: 7 }));
                    let docEvOk = false;
                    document.addEventListener('y', function(e) {
                        docEvOk = (this === document && e.target === document && e.currentTarget === document && e.target.__mainDocExp === undefined);
                    });
                    document.dispatchEvent(new Event('y'));
                    const tw = document.createTreeWalker(document.body, NodeFilter.SHOW_ELEMENT);
                    const twFirst = tw.nextNode();
                    return {
                        winStr: String(window),
                        winInstObj: window instanceof Object,
                        topEq: top === window && parent === window && frames === window,
                        customNull: window.customElements === null,
                        nfAccept: NodeFilter.FILTER_ACCEPT,
                        nfShowEl: NodeFilter.SHOW_ELEMENT,
                        qsTag: document.querySelector('#h').tagName,
                        getAttr: h.getAttribute('data-k'),
                        docExp: typeof document.__mainDocExp,
                        histExp: typeof history.__mainHistExp,
                        qsaEq: document.querySelectorAll('#h')[0] === h,
                        qsaLeak: typeof document.querySelectorAll('#h')[0].__mainElExp,
                        allEq: document.all['h'] === h && document.all('h') === h && typeof document.all === 'undefined',
                        formEq: f[0] === inp && f['user'] === inp && f.elements[0] === inp,
                        formLeak: typeof f.__mainFormExp,
                        twEq: twFirst === h && twFirst.__mainElExp === undefined,
                        docProtoQsEq: Document.prototype.querySelector.call(document, '#h') === h,
                        evOk,
                        docEvOk
                    };
                })()"#,
                "returnByValue": true
            }),
            Some(&sid),
        )
        .await;
    let v = &res["result"]["value"];
    assert_eq!(v["winStr"], "[object Window]", "{res}");
    assert_eq!(v["winInstObj"], true, "{res}");
    assert_eq!(v["topEq"], true, "{res}");
    assert_eq!(v["customNull"], true, "{res}");
    assert_eq!(v["nfAccept"], 1, "{res}");
    assert_eq!(v["nfShowEl"], 1, "{res}");
    assert_eq!(v["qsTag"], "H1", "{res}");
    assert_eq!(v["getAttr"], "v", "{res}");
    assert_eq!(v["docExp"], "undefined", "{res}");
    assert_eq!(v["histExp"], "undefined", "{res}");
    assert_eq!(v["qsaEq"], true, "{res}");
    assert_eq!(v["qsaLeak"], "undefined", "{res}");
    assert_eq!(v["allEq"], true, "{res}");
    assert_eq!(v["formEq"], true, "{res}");
    assert_eq!(v["formLeak"], "undefined", "{res}");
    assert_eq!(v["twEq"], true, "{res}");
    assert_eq!(v["docProtoQsEq"], true, "{res}");
    assert_eq!(v["evOk"], true, "{res}");
    assert_eq!(v["docEvOk"], true, "{res}");

    // Reverse leak check: isolated world's `document.__isoDocSecret` must not appear in main world.
    let rev = client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "typeof document.__isoDocSecret", "returnByValue": true }),
            Some(&sid),
        )
        .await;
    assert_eq!(rev["result"]["value"], "undefined", "{rev}");

    // P0-4: Runtime.addBinding({ executionContextName }) must NOT leak into main world.
    client
        .run(
            "Runtime.addBinding",
            json!({ "name": "__isoOnlyBind", "executionContextName": "audit_world" }),
            Some(&sid),
        )
        .await;
    let bind_main = client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "typeof window.__isoOnlyBind", "returnByValue": true }),
            Some(&sid),
        )
        .await;
    assert_eq!(bind_main["result"]["value"], "undefined", "{bind_main}");
    let bind_iso = client
        .run(
            "Runtime.evaluate",
            json!({ "contextId": iso_ctx, "expression": "typeof window.__isoOnlyBind", "returnByValue": true }),
            Some(&sid),
        )
        .await;
    assert_eq!(bind_iso["result"]["value"], "function", "{bind_iso}");

    // P0-5: DOM.resolveNode({ executionContextId: iso_ctx }) returns a membrane-wrapped handle.
    let doc_node = client
        .run("DOM.getDocument", json!({ "depth": 3 }), Some(&sid))
        .await;
    let root_nid = doc_node["root"]["nodeId"].as_i64().unwrap();
    let h_nid = client
        .run(
            "DOM.querySelector",
            json!({ "nodeId": root_nid, "selector": "#h" }),
            Some(&sid),
        )
        .await["nodeId"]
        .as_i64()
        .unwrap();
    let resolved = client
        .run(
            "DOM.resolveNode",
            json!({ "nodeId": h_nid, "executionContextId": iso_ctx }),
            Some(&sid),
        )
        .await;
    let oid = resolved["object"]["objectId"].as_str().unwrap().to_string();
    let cfo = client
        .run(
            "Runtime.callFunctionOn",
            json!({
                "objectId": oid,
                "functionDeclaration": "function() { return { eq: this === document.getElementById('h'), leak: typeof this.__mainElExp }; }",
                "returnByValue": true
            }),
            Some(&sid),
        )
        .await;
    assert_eq!(cfo["result"]["value"]["eq"], true, "{cfo}");
    assert_eq!(cfo["result"]["value"]["leak"], "undefined", "{cfo}");

    // P1-1 & P0-3: Child iframe world + isolated world checks (XPath, getRootNode,
    // HTMLDocument tag, CSSStyleDeclaration proto, per-frame membrane isolation).
    let ftree = client.run("Page.getFrameTree", json!({}), Some(&sid)).await;
    let child_fid = ftree["frameTree"]["childFrames"][0]["frame"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let child_iso = client
        .run(
            "Page.createIsolatedWorld",
            json!({ "frameId": child_fid, "worldName": "audit_world" }),
            Some(&sid),
        )
        .await["executionContextId"]
        .as_i64()
        .unwrap();
    let child_res = client
        .run(
            "Runtime.evaluate",
            json!({
                "contextId": child_iso,
                "expression": r#"(() => {
                    const ch = document.getElementById('ch');
                    const xp = document.evaluate('//h1', document, null, XPathResult.FIRST_ORDERED_NODE_TYPE, null).singleNodeValue;
                    return {
                        docTag: Object.prototype.toString.call(document),
                        rootEq: ch.getRootNode() === document,
                        xpathEq: xp === ch,
                        styleInst: ch.style instanceof CSSStyleDeclaration,
                        docLeak: typeof document.__childDocExp,
                        elLeak: typeof ch.__childElExp,
                        histLeak: typeof history.__mainHistExp,
                        docProtoQsEq: Document.prototype.querySelector.call(document, '#ch') === ch
                    };
                })()"#,
                "returnByValue": true
            }),
            Some(&sid),
        )
        .await;
    let cv = &child_res["result"]["value"];
    assert_eq!(cv["docTag"], "[object HTMLDocument]", "{child_res}");
    assert_eq!(cv["rootEq"], true, "{child_res}");
    assert_eq!(cv["xpathEq"], true, "{child_res}");
    assert_eq!(cv["styleInst"], true, "{child_res}");
    assert_eq!(cv["docLeak"], "undefined", "{child_res}");
    assert_eq!(cv["elLeak"], "undefined", "{child_res}");
    assert_eq!(cv["histLeak"], "undefined", "{child_res}");
    assert_eq!(cv["docProtoQsEq"], true, "{child_res}");
}
