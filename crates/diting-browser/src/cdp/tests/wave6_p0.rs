//! Wave 6 P0 regression tests covering:
//! 1. Repeated HTTP 401 auth challenge retry (`Fetch.authRequired` + `Fetch.continueWithAuth`).
//! 2. `ERR_CONNECTION_REFUSED` committing `chrome-error://chromewebdata/` and recovering.
//! 3. `Network.setCacheDisabled` per-target session aggregation without crossing targets,
//!    while same-context targets share the context HTTP cache.
//! 4. `Page.stopLoading` target-local abort of paused parser media without firing `load`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

async fn send_only(client: &mut Client, id: u64, method: &str, params: Value, session: &str) {
    let msg = json!({ "id": id, "method": method, "params": params, "sessionId": session });
    client
        .ws
        .send(Message::Text(msg.to_string().into()))
        .await
        .expect("send");
}

async fn next_event_matching(client: &mut Client, method: &str, within: Duration) -> Value {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        if let Some(pos) = client.events.iter().position(|e| e["method"] == method) {
            return client.events.remove(pos);
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            panic!("timed out waiting for event {method}");
        }
        let frame = client
            .next_frame(remaining)
            .await
            .unwrap_or_else(|| panic!("socket closed waiting for {method}"));
        if frame["method"] == method {
            return frame;
        }
        client.events.push(frame);
    }
}

async fn wait_reply(client: &mut Client, id: u64) -> Value {
    loop {
        let frame = client
            .next_frame(Duration::from_secs(30))
            .await
            .expect("the socket closed, or cdp timed out");
        if frame.get("id").and_then(|v| v.as_u64()) == Some(id) {
            return frame;
        }
        client.events.push(frame);
    }
}

/// P0-1: A second consecutive HTTP 401 challenge must emit a second
/// `Fetch.authRequired` and succeed once valid credentials are provided.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p0_1_second_401_auth_challenge_retry() {
    let _net = crate::server::test_util::net_env_guard();
    let expected = format!(
        "Basic {}",
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, "alice:secret")
    );
    let site = axum::Router::new()
        .route(
            "/",
            axum::routing::get(|| async { axum::response::Html("<html><body>ok</body></html>") }),
        )
        .route(
            "/auth",
            axum::routing::get(move |headers: axum::http::HeaderMap| {
                let expected = expected.clone();
                async move {
                    let got = headers
                        .get(axum::http::header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok());
                    if got == Some(expected.as_str()) {
                        (
                            axum::http::StatusCode::OK,
                            [(axum::http::header::CONTENT_TYPE, "text/plain")],
                            "authenticated-ok",
                        )
                            .into_response()
                    } else {
                        (
                            axum::http::StatusCode::UNAUTHORIZED,
                            [(
                                axum::http::header::WWW_AUTHENTICATE,
                                "Basic realm=\"wave6\"",
                            )],
                            "unauthorized",
                        )
                            .into_response()
                    }
                }
            }),
        );
    use axum::response::IntoResponse;

    let (mut client, addr) = connect(site).await;
    let session = page_at(&mut client, 1, &format!("http://{addr}/")).await;
    client
        .run(
            "Fetch.enable",
            json!({
                "patterns": [{ "urlPattern": "**/auth" }],
                "handleAuthRequests": true
            }),
            Some(&session),
        )
        .await;

    send_only(
        &mut client,
        600,
        "Runtime.evaluate",
        json!({
            "expression": format!("fetch('http://{addr}/auth').then(async r => r.status + ':' + await r.text())"),
            "awaitPromise": true,
            "returnByValue": true,
        }),
        &session,
    )
    .await;

    // Continue the initial request pause so the wire request hits /auth.
    let pause =
        next_event_matching(&mut client, "Fetch.requestPaused", Duration::from_secs(15)).await;
    let pause_id = pause["params"]["requestId"].as_str().unwrap().to_string();
    client
        .run(
            "Fetch.continueRequest",
            json!({ "requestId": pause_id }),
            Some(&session),
        )
        .await;

    // First 401 challenge -> supply wrong credentials.
    let auth1 =
        next_event_matching(&mut client, "Fetch.authRequired", Duration::from_secs(15)).await;
    let auth1_id = auth1["params"]["requestId"].as_str().unwrap().to_string();
    client
        .run(
            "Fetch.continueWithAuth",
            json!({
                "requestId": auth1_id,
                "authChallengeResponse": {
                    "response": "ProvideCredentials",
                    "username": "alice",
                    "password": "wrong"
                }
            }),
            Some(&session),
        )
        .await;

    // Second 401 challenge -> supply valid credentials.
    let auth2 =
        next_event_matching(&mut client, "Fetch.authRequired", Duration::from_secs(15)).await;
    let auth2_id = auth2["params"]["requestId"].as_str().unwrap().to_string();
    client
        .run(
            "Fetch.continueWithAuth",
            json!({
                "requestId": auth2_id,
                "authChallengeResponse": {
                    "response": "ProvideCredentials",
                    "username": "alice",
                    "password": "secret"
                }
            }),
            Some(&session),
        )
        .await;

    let reply = wait_reply(&mut client, 600).await;
    assert_eq!(
        reply["result"]["result"]["value"],
        json!("200:authenticated-ok"),
        "second auth round must succeed: {reply}"
    );
}

/// P0-2: Navigating to an unreachable port (`ERR_CONNECTION_REFUSED`) must commit
/// `chrome-error://chromewebdata/` and recover cleanly on the next navigation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p0_2_connection_refused_commits_error_doc_and_recovers() {
    let _net = crate::server::test_util::net_env_guard();
    let site = axum::Router::new().route(
        "/ok",
        axum::routing::get(|| async {
            axum::response::Html("<html><body><div id='ok'>recovered</div></body></html>")
        }),
    );

    // Reserve and immediately release a loopback port so connecting to it refuses.
    let closed_port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };

    let (mut client, addr) = connect(site).await;
    let (_, session) = open_owned_page(&mut client, 1).await;
    client.run("Page.enable", json!({}), Some(&session)).await;

    let (reply, events) = client
        .with_events(
            "Page.navigate",
            json!({ "url": format!("http://127.0.0.1:{closed_port}/refused") }),
            Some(&session),
        )
        .await;
    assert_eq!(
        reply["errorText"],
        json!("net::ERR_CONNECTION_REFUSED"),
        "navigate should report ERR_CONNECTION_REFUSED: {reply}"
    );
    let navigated = events
        .iter()
        .find(|e| e["method"] == "Page.frameNavigated")
        .expect("Page.frameNavigated must fire for error document");
    assert_eq!(
        navigated["params"]["frame"]["url"],
        json!("chrome-error://chromewebdata/"),
        "error document must commit chrome-error://chromewebdata/"
    );
    let href = client.eval("window.location.href", &session).await;
    assert_eq!(href, json!("chrome-error://chromewebdata/"));

    // Recover cleanly on a subsequent navigation.
    let ok_reply = client
        .run(
            "Page.navigate",
            json!({ "url": format!("http://{addr}/ok") }),
            Some(&session),
        )
        .await;
    assert!(
        ok_reply["errorText"].is_null(),
        "recovery navigation should succeed: {ok_reply}"
    );
    let text = client
        .eval("document.getElementById('ok').textContent", &session)
        .await;
    assert_eq!(text, json!("recovered"));
}

/// P0-3: Same-context targets share HTTP cache, while `Network.setCacheDisabled`
/// aggregates across sessions on one target without disabling peer targets' cache.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p0_3_cache_disabled_aggregates_per_target_without_crossing_targets() {
    let _net = crate::server::test_util::net_env_guard();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = hits.clone();
    let site = axum::Router::new()
        .route(
            "/page",
            axum::routing::get(|| async { axum::response::Html("<html><body>p</body></html>") }),
        )
        .route(
            "/cached",
            axum::routing::get(move || {
                let hits = hits_clone.clone();
                async move {
                    let n = hits.fetch_add(1, Ordering::SeqCst) + 1;
                    (
                        [
                            (axum::http::header::CONTENT_TYPE, "text/plain"),
                            (axum::http::header::CACHE_CONTROL, "public, max-age=3600"),
                        ],
                        format!("hit-{n}"),
                    )
                }
            }),
        );

    let (mut client, addr) = connect(site).await;
    let ctx = client
        .run("Target.createBrowserContext", json!({}), None)
        .await["browserContextId"]
        .as_str()
        .unwrap()
        .to_string();

    let target_a = client
        .run(
            "Target.createTarget",
            json!({ "url": "about:blank", "browserContextId": ctx }),
            None,
        )
        .await["targetId"]
        .as_str()
        .unwrap()
        .to_string();
    let target_b = client
        .run(
            "Target.createTarget",
            json!({ "url": "about:blank", "browserContextId": ctx }),
            None,
        )
        .await["targetId"]
        .as_str()
        .unwrap()
        .to_string();

    let s1 = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": target_a, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    let s2 = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": target_a, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    let s3 = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": target_b, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();

    for s in [&s1, &s2, &s3] {
        client.run("Runtime.enable", json!({}), Some(s)).await;
        client.run("Network.enable", json!({}), Some(s)).await;
    }
    let page_url = format!("http://{addr}/page");
    client
        .run("Page.navigate", json!({ "url": page_url }), Some(&s1))
        .await;
    client
        .run("Page.navigate", json!({ "url": page_url }), Some(&s3))
        .await;

    // 1. Target A warms shared context HTTP cache -> hit-1.
    let v1 = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": format!("fetch('http://{addr}/cached').then(r => r.text())"),
                "awaitPromise": true,
                "returnByValue": true,
            }),
            Some(&s1),
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(v1, json!("hit-1"));
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // 2. Target B in the same context hits the shared HTTP cache -> hit-1.
    let v2 = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": format!("fetch('http://{addr}/cached').then(r => r.text())"),
                "awaitPromise": true,
                "returnByValue": true,
            }),
            Some(&s3),
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(v2, json!("hit-1"));
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // 3. Disable cache on s1 (target A): A misses (hit-2), B still hits cache (hits stays 2).
    client
        .run(
            "Network.setCacheDisabled",
            json!({ "cacheDisabled": true }),
            Some(&s1),
        )
        .await;
    let v3 = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": format!("fetch('http://{addr}/cached').then(r => r.text())"),
                "awaitPromise": true,
                "returnByValue": true,
            }),
            Some(&s1),
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(v3, json!("hit-2"));
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    let v4 = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": format!("fetch('http://{addr}/cached').then(r => r.text())"),
                "awaitPromise": true,
                "returnByValue": true,
            }),
            Some(&s3),
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(v4, json!("hit-1"));
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    // 4. Also disable on s2, then re-enable on s1: target A must STAY disabled until s2 re-enables.
    client
        .run(
            "Network.setCacheDisabled",
            json!({ "cacheDisabled": true }),
            Some(&s2),
        )
        .await;
    client
        .run(
            "Network.setCacheDisabled",
            json!({ "cacheDisabled": false }),
            Some(&s1),
        )
        .await;
    let v5 = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": format!("fetch('http://{addr}/cached').then(r => r.text())"),
                "awaitPromise": true,
                "returnByValue": true,
            }),
            Some(&s1),
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(v5, json!("hit-3"));
    assert_eq!(hits.load(Ordering::SeqCst), 3);

    // 5. Re-enable on s2: target A now hits the shared context cache again -> no new server hit.
    // While cacheDisabled was true, target A neither read nor overwrote the shared context cache
    // (Chromium LOAD_DISABLE_CACHE), so the original cached `hit-1` entry is still served.
    client
        .run(
            "Network.setCacheDisabled",
            json!({ "cacheDisabled": false }),
            Some(&s2),
        )
        .await;
    let v6 = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": format!("fetch('http://{addr}/cached').then(r => r.text())"),
                "awaitPromise": true,
                "returnByValue": true,
            }),
            Some(&s1),
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(v6, json!("hit-1"));
    assert_eq!(hits.load(Ordering::SeqCst), 3);
}

/// P0-4: `Page.stopLoading` is target-local, aborts paused parser media with
/// `canceled: true`, retires the paused interception ID, and transitions
/// `readyState` to `"complete"` without firing `load`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p0_4_stop_loading_is_target_local_and_aborts_paused_media() {
    let _net = crate::server::test_util::net_env_guard();
    let png_1x1: &'static [u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let site = axum::Router::new()
        .route(
            "/media-page",
            axum::routing::get(|| async {
                axum::response::Html(
                    "<html><head><script>window.__loadCount = 0; window.addEventListener('load', () => { window.__loadCount++; });</script></head><body><img src='/slow.png'></body></html>",
                )
            }),
        )
        .route(
            "/slow.png",
            axum::routing::get(move || async move {
                ([(axum::http::header::CONTENT_TYPE, "image/png")], png_1x1)
            }),
        );

    let (mut client, addr) = connect(site).await;
    let (_, session_a) = open_owned_page(&mut client, 1).await;
    let (_, session_b) = open_owned_page(&mut client, 10).await;

    for s in [&session_a, &session_b] {
        client.run("Page.enable", json!({}), Some(s)).await;
        client.run("Network.enable", json!({}), Some(s)).await;
    }

    // Intercept slow.png only on target A.
    client
        .run(
            "Fetch.enable",
            json!({ "patterns": [{ "urlPattern": "**/slow.png" }] }),
            Some(&session_a),
        )
        .await;

    let page_url = format!("http://{addr}/media-page");
    client
        .run(
            "Page.navigate",
            json!({ "url": page_url }),
            Some(&session_a),
        )
        .await;

    // Wait for slow.png to pause on target A.
    let pause =
        next_event_matching(&mut client, "Fetch.requestPaused", Duration::from_secs(15)).await;
    let paused_id = pause["params"]["requestId"].as_str().unwrap().to_string();
    assert_eq!(pause["sessionId"], json!(session_a));

    // Target A is interactive and has NOT fired load yet.
    assert_eq!(
        client.eval("document.readyState", &session_a).await,
        json!("interactive")
    );
    assert_eq!(
        client.eval("window.__loadCount", &session_a).await,
        json!(0)
    );

    // Peer target B navigates to the same page and loads to complete normally.
    client
        .run(
            "Page.navigate",
            json!({ "url": page_url }),
            Some(&session_b),
        )
        .await;
    // Wait briefly for B's async parser media to finish and fire load.
    let mut b_ready = Value::Null;
    let mut b_loads = Value::Null;
    for _ in 0..30 {
        b_ready = client.eval("document.readyState", &session_b).await;
        b_loads = client.eval("window.__loadCount", &session_b).await;
        if b_ready == json!("complete") && b_loads == json!(1) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(b_ready, json!("complete"));
    assert_eq!(b_loads, json!(1));

    // Clear recorded events before calling Page.stopLoading on target A.
    client.events.clear();
    client
        .run("Page.stopLoading", json!({}), Some(&session_a))
        .await;

    // Wait for Network.loadingFailed (canceled: true) on session A.
    let failed = next_event_matching(
        &mut client,
        "Network.loadingFailed",
        Duration::from_secs(10),
    )
    .await;
    assert_eq!(failed["sessionId"], json!(session_a));
    assert_eq!(failed["params"]["canceled"], json!(true));

    // Drain any trailing events briefly and ensure Page.loadEventFired did NOT fire on session A.
    while let Some(ev) = client.next_frame(Duration::from_millis(150)).await {
        client.events.push(ev);
    }
    let a_load_fired = client
        .events
        .iter()
        .any(|e| e["method"] == "Page.loadEventFired" && e["sessionId"] == json!(session_a));
    assert!(
        !a_load_fired,
        "Page.loadEventFired must not fire on stopped target A"
    );

    assert_eq!(
        client.eval("document.readyState", &session_a).await,
        json!("complete")
    );
    assert_eq!(
        client.eval("window.__loadCount", &session_a).await,
        json!(0)
    );

    // The paused interception ID must have been retired.
    let err_msg = client
        .refusal(
            "Fetch.continueRequest",
            json!({ "requestId": paused_id }),
            Some(&session_a),
        )
        .await;
    assert!(
        err_msg.contains("Invalid InterceptionId"),
        "expected Invalid InterceptionId, got: {err_msg}"
    );
}

/// P0-5: Navigating to an unsafe port (`ERR_UNSAFE_PORT`) must commit
/// the error document, fire `Page.loadEventFired`, and recover cleanly.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p0_5_unsafe_port_navigation_commits_error_doc_and_recovers() {
    let _net = crate::server::test_util::net_env_guard();
    let site = axum::Router::new().route(
        "/ok",
        axum::routing::get(|| async {
            axum::response::Html("<html><body><div id='ok'>recovered-unsafe</div></body></html>")
        }),
    );

    let (mut client, addr) = connect(site).await;
    let (_, session) = open_owned_page(&mut client, 1).await;
    client.run("Page.enable", json!({}), Some(&session)).await;

    let unsafe_url = format!("http://{}:1/multi-page-transport-failure", addr.ip());
    let (reply, events) = client
        .with_events(
            "Page.navigate",
            json!({ "url": unsafe_url }),
            Some(&session),
        )
        .await;
    assert_eq!(reply["errorText"], json!("net::ERR_UNSAFE_PORT"));
    let navigated = events
        .iter()
        .find(|e| e["method"] == "Page.frameNavigated")
        .expect("Page.frameNavigated must fire for ERR_UNSAFE_PORT");
    assert_eq!(
        navigated["params"]["frame"]["url"],
        json!("chrome-error://chromewebdata/")
    );
    assert!(events.iter().any(|e| e["method"] == "Page.loadEventFired"));
    let doc_url = client.eval("document.URL", &session).await;
    assert_eq!(doc_url, json!("chrome-error://chromewebdata/"));

    let ok_reply = client
        .run(
            "Page.navigate",
            json!({ "url": format!("http://{addr}/ok") }),
            Some(&session),
        )
        .await;
    assert!(ok_reply["errorText"].is_null());
    assert_eq!(
        client
            .eval("document.getElementById('ok').textContent", &session)
            .await,
        json!("recovered-unsafe")
    );
}

/// P0-6: Response-stage `Fetch.requestPaused` on a main document must emit
/// pre-pause `Network.requestWillBeSentExtraInfo` and
/// `Network.responseReceivedExtraInfo` (original status 200) before
/// `Fetch.requestPaused`, hold `Network.responseReceived` until
/// `Fetch.continueResponse`, and honor `responseCode` + `responseHeaders`
/// overrides without duplicating `Network.responseReceivedExtraInfo`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p0_6_document_response_stage_pause_emits_pre_pause_extra_info_and_honors_continue_response()
 {
    let _net = crate::server::test_util::net_env_guard();
    let site = axum::Router::new().route(
        "/resp-stage",
        axum::routing::get(|| async {
            (
                [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
                "<!doctype html><html><body>resp-stage-ok</body></html>",
            )
        }),
    );

    let (mut client, addr) = connect(site).await;
    let (_, session) = open_owned_page(&mut client, 1).await;
    client.run("Page.enable", json!({}), Some(&session)).await;
    client
        .run("Network.enable", json!({}), Some(&session))
        .await;
    client
        .run(
            "Fetch.enable",
            json!({
                "patterns": [{
                    "urlPattern": "**/resp-stage",
                    "requestStage": "Response"
                }]
            }),
            Some(&session),
        )
        .await;
    client.events.clear();

    let nav_id = 606u64;
    send_only(
        &mut client,
        nav_id,
        "Page.navigate",
        json!({ "url": format!("http://{addr}/resp-stage") }),
        &session,
    )
    .await;

    let mut pre_pause = Vec::new();
    let pause = loop {
        let frame = client
            .next_frame(Duration::from_secs(15))
            .await
            .expect("waiting for Fetch.requestPaused");
        if frame["method"] == "Fetch.requestPaused" {
            pre_pause.push(frame.clone());
            break frame;
        }
        pre_pause.push(frame);
    };
    let paused_id = pause["params"]["requestId"].as_str().unwrap().to_string();
    let network_id = pause["params"]["networkId"].as_str().unwrap().to_string();

    let req_extra_pre: Vec<&Value> = pre_pause
        .iter()
        .filter(|e| {
            e["method"] == "Network.requestWillBeSentExtraInfo"
                && e["params"]["requestId"] == network_id
        })
        .collect();
    let resp_extra_pre: Vec<&Value> = pre_pause
        .iter()
        .filter(|e| {
            e["method"] == "Network.responseReceivedExtraInfo"
                && e["params"]["requestId"] == network_id
        })
        .collect();
    let resp_pre: Vec<&Value> = pre_pause
        .iter()
        .filter(|e| {
            e["method"] == "Network.responseReceived" && e["params"]["requestId"] == network_id
        })
        .collect();

    assert_eq!(req_extra_pre.len(), 1, "{pre_pause:?}");
    assert_eq!(resp_extra_pre.len(), 1, "{pre_pause:?}");
    assert_eq!(resp_extra_pre[0]["params"]["statusCode"], json!(200));
    assert_eq!(resp_pre.len(), 0, "{pre_pause:?}");

    client
        .run(
            "Fetch.continueResponse",
            json!({
                "requestId": paused_id,
                "responseCode": 201,
                "responsePhrase": "Created",
                "responseHeaders": [
                    { "name": "content-type", "value": "text/html; charset=utf-8" },
                    { "name": "x-smoke-override", "value": "yes" }
                ]
            }),
            Some(&session),
        )
        .await;

    let nav_reply = if let Some(pos) = client
        .events
        .iter()
        .position(|f| f.get("id").and_then(|v| v.as_u64()) == Some(nav_id))
    {
        client.events.remove(pos)
    } else {
        wait_reply(&mut client, nav_id).await
    };
    assert!(nav_reply["result"]["errorText"].is_null(), "{nav_reply}");

    let mut all_events = pre_pause;
    all_events.extend(std::mem::take(&mut client.events));

    let resp_extra_all: Vec<&Value> = all_events
        .iter()
        .filter(|e| {
            e["method"] == "Network.responseReceivedExtraInfo"
                && e["params"]["requestId"] == network_id
        })
        .collect();
    let resp_all: Vec<&Value> = all_events
        .iter()
        .filter(|e| {
            e["method"] == "Network.responseReceived" && e["params"]["requestId"] == network_id
        })
        .collect();

    assert_eq!(resp_extra_all.len(), 1, "{all_events:?}");
    assert_eq!(resp_all.len(), 1, "{all_events:?}");
    assert_eq!(resp_all[0]["params"]["response"]["status"], json!(201));
    assert_eq!(resp_all[0]["params"]["hasExtraInfo"], json!(true));
    assert_eq!(
        resp_all[0]["params"]["response"]["headers"]["x-smoke-override"],
        json!("yes")
    );
}

/// P0-7: `Audits.enable` replays current-document issue storage per session
/// without leaking to peers, `<meta http-equiv="Content-Security-Policy">`
/// triggers live `ContentSecurityPolicyIssue` (`script-src-elem` + positive
/// `violatingNodeId`) before `Runtime.evaluate` resolves, and main-frame
/// navigation resets target Audits storage.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p0_7_audits_meta_csp_live_issue_and_per_session_replay() {
    let _net = crate::server::test_util::net_env_guard();
    let site = axum::Router::new()
        .route(
            "/quirks",
            axum::routing::get(|| async {
                axum::response::Html("<html><body>quirks</body></html>")
            }),
        )
        .route(
            "/csp",
            axum::routing::get(|| async {
                axum::response::Html(
                    "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'none'\"><body>csp</body>",
                )
            }),
        )
        .route(
            "/plain",
            axum::routing::get(|| async {
                axum::response::Html("<!doctype html><body>plain</body>")
            }),
        );

    let (mut client, addr) = connect(site).await;
    let target = client
        .run(
            "Target.createTarget",
            json!({ "url": format!("http://{addr}/quirks") }),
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

    // 1. Primary Audits.enable replays 1 QuirksModeIssue synchronously.
    let (_, evs1) = client
        .with_events("Audits.enable", json!({}), Some(&primary))
        .await;
    let primary_quirks: Vec<&Value> = evs1
        .iter()
        .filter(|e| e["method"] == "Audits.issueAdded" && e["sessionId"] == primary)
        .collect();
    assert_eq!(primary_quirks.len(), 1, "{evs1:?}");
    assert_eq!(
        primary_quirks[0]["params"]["issue"]["code"],
        json!("QuirksModeIssue")
    );

    // 2. Peer Audits.enable replays QuirksModeIssue ONLY to peer (not primary).
    let (_, evs2) = client
        .with_events("Audits.enable", json!({}), Some(&peer))
        .await;
    assert_eq!(
        evs2.iter()
            .filter(|e| e["method"] == "Audits.issueAdded" && e["sessionId"] == peer)
            .count(),
        1
    );
    assert_eq!(
        evs2.iter()
            .filter(|e| e["method"] == "Audits.issueAdded" && e["sessionId"] == primary)
            .count(),
        0,
        "peer Audits.enable must not emit duplicate events to primary: {evs2:?}"
    );
    client.run("Audits.disable", json!({}), Some(&peer)).await;

    // 3. Navigate to meta-CSP page and inject inline script -> live CSP issue arrives
    //    before Runtime.evaluate resolves on primary only.
    client
        .run(
            "Page.navigate",
            json!({ "url": format!("http://{addr}/csp") }),
            Some(&primary),
        )
        .await;
    let (eval_res, evs3) = client
        .with_events(
            "Runtime.evaluate",
            json!({
                "expression": "(() => { const s = document.createElement('script'); s.text = 'globalThis.__blocked = true'; document.body.appendChild(s); return globalThis.__blocked === true; })()",
                "returnByValue": true,
            }),
            Some(&primary),
        )
        .await;
    assert_eq!(eval_res["result"]["value"], json!(false));
    let csp_live: Vec<&Value> = evs3
        .iter()
        .filter(|e| e["method"] == "Audits.issueAdded" && e["sessionId"] == primary)
        .collect();
    assert_eq!(csp_live.len(), 1, "expected live CSP issue: {evs3:?}");
    let details = &csp_live[0]["params"]["issue"]["details"]["contentSecurityPolicyIssueDetails"];
    assert_eq!(details["violatedDirective"], json!("script-src-elem"));
    assert_eq!(details["isReportOnly"], json!(false));
    assert_eq!(
        details["contentSecurityPolicyViolationType"],
        json!("kInlineViolation")
    );
    assert!(details["violatingNodeId"].as_i64().unwrap_or(0) > 0);
    assert_eq!(
        evs3.iter()
            .filter(|e| e["method"] == "Audits.issueAdded" && e["sessionId"] == peer)
            .count(),
        0,
        "disabled peer must not receive live CSP issue"
    );

    // 4. Re-enabling Audits on peer replays only current document's CSP issue.
    let (_, evs4) = client
        .with_events("Audits.enable", json!({}), Some(&peer))
        .await;
    let peer_replay: Vec<&Value> = evs4
        .iter()
        .filter(|e| e["method"] == "Audits.issueAdded" && e["sessionId"] == peer)
        .collect();
    assert_eq!(peer_replay.len(), 1, "{evs4:?}");
    assert_eq!(
        peer_replay[0]["params"]["issue"]["code"],
        json!("ContentSecurityPolicyIssue")
    );

    // 5. Navigating to /plain clears target Audits storage.
    client
        .run(
            "Page.navigate",
            json!({ "url": format!("http://{addr}/plain") }),
            Some(&primary),
        )
        .await;
    let late = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": target, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    let (_, evs5) = client
        .with_events("Audits.enable", json!({}), Some(&late))
        .await;
    assert_eq!(
        evs5.iter()
            .filter(|e| e["method"] == "Audits.issueAdded" && e["sessionId"] == late)
            .count(),
        0,
        "navigation must clear target Audits storage: {evs5:?}"
    );
}

/// P0-8: `Page.getAppManifest` emits `Manifest` Network lifecycle events,
/// parses full W3C `manifest` fields (colors, display/orientation enums,
/// origin-relative `id`, redirects, `data:` URLs), validates `manifestId`,
/// and caches per document with invalidation on `<link>` `href`/`rel` changes
/// while preserving cache on `crossorigin` changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p0_8_page_get_app_manifest_lifecycle_and_cache() {
    let _net = crate::server::test_util::net_env_guard();
    let valid_hits = Arc::new(AtomicUsize::new(0));
    let invalid_hits = Arc::new(AtomicUsize::new(0));
    let vh = valid_hits.clone();
    let ih = invalid_hits.clone();

    let site = axum::Router::new()
        .route(
            "/valid/page",
            axum::routing::get(|| async {
                axum::response::Html(
                    "<!doctype html><link rel=\"manifest\" href=\"/manifests/app.webmanifest\">",
                )
            }),
        )
        .route(
            "/manifests/app.webmanifest",
            axum::routing::get(move || {
                let vh = vh.clone();
                async move {
                    vh.fetch_add(1, Ordering::SeqCst);
                    (
                        [(
                            axum::http::header::CONTENT_TYPE,
                            "application/manifest+json; charset=utf-8",
                        )],
                        r##"{"name":"Manifest Name","description":"Manifest Description","id":"./identity?x=1#ignored","start_url":"./start?x=2#fragment","scope":"./","display":"standalone","display_override":["fullscreen","browser","bogus"],"orientation":"portrait-primary","prefer_related_applications":true,"background_color":"#11223380","theme_color":"red","icons":[{"src":"icons/app.png","sizes":"16x16","type":"image/png"}],"shortcuts":[{"name":"Open","url":"./shortcut"}]}"##,
                    )
                }
            }),
        )
        .route(
            "/manifests/invalid.webmanifest",
            axum::routing::get(move || {
                let ih = ih.clone();
                async move {
                    ih.fetch_add(1, Ordering::SeqCst);
                    (
                        [(
                            axum::http::header::CONTENT_TYPE,
                            "application/manifest+json; charset=utf-8",
                        )],
                        r#"{"name":"#,
                    )
                }
            }),
        )
        .route(
            "/missing/page",
            axum::routing::get(|| async {
                axum::response::Html(
                    "<!doctype html><link rel=\"manifest\" href=\"/manifests/missing.webmanifest\">",
                )
            }),
        )
        .route(
            "/manifests/missing.webmanifest",
            axum::routing::get(|| async {
                (axum::http::StatusCode::NOT_FOUND, "missing manifest")
            }),
        )
        .route(
            "/redirect/page",
            axum::routing::get(|| async {
                axum::response::Html(
                    "<!doctype html><link rel=\"manifest\" href=\"/manifests/redirect.webmanifest\">",
                )
            }),
        )
        .route(
            "/manifests/redirect.webmanifest",
            axum::routing::get(|| async {
                (
                    axum::http::StatusCode::FOUND,
                    [(axum::http::header::LOCATION, "/final/final.webmanifest")],
                    "",
                )
            }),
        )
        .route(
            "/final/final.webmanifest",
            axum::routing::get(|| async {
                (
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "application/manifest+json; charset=utf-8",
                    )],
                    r#"{"id":"./identity","start_url":"./start","scope":"./"}"#,
                )
            }),
        );

    let (mut client, addr) = connect(site).await;
    let session = page_at(&mut client, 1, &format!("http://{addr}/valid/page")).await;
    client
        .run("Network.enable", json!({}), Some(&session))
        .await;
    client.events.clear();

    // Track A3 eagerly fetches `<link rel="manifest">` during page load
    // (WPT `resource-timing/initiator-type/link.html`); measure CDP
    // `Page.getAppManifest` fetches relative to post-navigation baseline.
    let base_hits = valid_hits.load(Ordering::SeqCst);

    // 1. First fetch emits Manifest Network lifecycle and parses full fields.
    let (res, evs) = client
        .with_events("Page.getAppManifest", json!({}), Some(&session))
        .await;
    let expected_url = format!("http://{addr}/manifests/app.webmanifest");
    assert_eq!(res["url"], json!(expected_url));
    assert_eq!(res["errors"], json!([]));
    assert_eq!(res["manifest"]["name"], json!("Manifest Name"));
    assert_eq!(
        res["manifest"]["id"],
        json!(format!("http://{addr}/identity?x=1"))
    );
    assert_eq!(
        res["manifest"]["startUrl"],
        json!(format!("http://{addr}/manifests/start?x=2#fragment"))
    );
    assert_eq!(
        res["manifest"]["scope"],
        json!(format!("http://{addr}/manifests/"))
    );
    assert_eq!(res["manifest"]["display"], json!("kStandalone"));
    assert_eq!(
        res["manifest"]["displayOverrides"],
        json!(["kFullscreen", "kBrowser"])
    );
    assert_eq!(res["manifest"]["orientation"], json!("PORTRAIT_PRIMARY"));
    assert_eq!(
        res["manifest"]["backgroundColor"],
        json!("rgba(17,34,51,0.5019607843137255)")
    );
    assert_eq!(res["manifest"]["themeColor"], json!("rgba(255,0,0,1)"));
    assert_eq!(valid_hits.load(Ordering::SeqCst), base_hits + 1);

    let req_ev = evs
        .iter()
        .find(|e| {
            e["method"] == "Network.requestWillBeSent"
                && e["params"]["type"] == "Manifest"
                && e["params"]["request"]["url"] == expected_url
        })
        .expect("Network.requestWillBeSent(Manifest) must fire");
    let req_id = req_ev["params"]["requestId"].as_str().unwrap();
    assert!(evs.iter().any(|e| {
        e["method"] == "Network.responseReceived"
            && e["params"]["requestId"] == req_id
            && e["params"]["type"] == "Manifest"
    }));
    assert!(evs.iter().any(|e| {
        e["method"] == "Network.loadingFinished" && e["params"]["requestId"] == req_id
    }));

    // 2. Matching manifestId reuses cache; mismatched manifestId errors & reuses cache.
    let expected_id = format!("http://{addr}/identity?x=1");
    let matched = client
        .run(
            "Page.getAppManifest",
            json!({ "manifestId": expected_id }),
            Some(&session),
        )
        .await;
    assert_eq!(matched["manifest"]["id"], json!(expected_id));
    assert_eq!(valid_hits.load(Ordering::SeqCst), base_hits + 1);

    let err_msg = client
        .refusal(
            "Page.getAppManifest",
            json!({ "manifestId": format!("{expected_id}-mismatch") }),
            Some(&session),
        )
        .await;
    assert!(
        err_msg.contains("does not match the input"),
        "expected mismatch error, got: {err_msg}"
    );
    assert_eq!(valid_hits.load(Ordering::SeqCst), base_hits + 1);

    // 3. Transient href change invalidates cache; crossorigin change preserves cache.
    client
        .eval(
            "(() => { const l = document.querySelector('link[rel~=manifest]'); const h = l.getAttribute('href'); l.setAttribute('href', '/manifests/invalid.webmanifest'); l.setAttribute('href', h); })()",
            &session,
        )
        .await;
    let (_, evs2) = client
        .with_events("Page.getAppManifest", json!({}), Some(&session))
        .await;
    assert_eq!(valid_hits.load(Ordering::SeqCst), base_hits + 2);
    assert!(evs2.iter().any(|e| {
        e["method"] == "Network.requestWillBeSent" && e["params"]["type"] == "Manifest"
    }));

    client
        .eval(
            "document.querySelector('link[rel~=manifest]').setAttribute('crossorigin', 'use-credentials')",
            &session,
        )
        .await;
    let _ = client
        .run("Page.getAppManifest", json!({}), Some(&session))
        .await;
    assert_eq!(
        valid_hits.load(Ordering::SeqCst),
        base_hits + 2,
        "crossorigin change must preserve manifest cache"
    );

    // 4. Critical parse failure omits `data` and is not cached.
    client
        .eval(
            "document.querySelector('link[rel~=manifest]').setAttribute('href', '/manifests/invalid.webmanifest')",
            &session,
        )
        .await;
    let inv1 = client
        .run("Page.getAppManifest", json!({}), Some(&session))
        .await;
    assert!(
        inv1.get("data").is_none(),
        "invalid manifest must omit data"
    );
    assert_eq!(inv1["errors"][0]["critical"], json!(1));
    let _ = client
        .run("Page.getAppManifest", json!({}), Some(&session))
        .await;
    assert_eq!(invalid_hits.load(Ordering::SeqCst), 2);

    // 5. Missing (404) manifest returns default startUrl and empty data.
    client
        .run(
            "Page.navigate",
            json!({ "url": format!("http://{addr}/missing/page") }),
            Some(&session),
        )
        .await;
    let missing = client
        .run("Page.getAppManifest", json!({}), Some(&session))
        .await;
    assert_eq!(
        missing["url"],
        json!(format!("http://{addr}/manifests/missing.webmanifest"))
    );
    assert_eq!(missing["data"], json!(""));
    assert_eq!(
        missing["manifest"]["startUrl"],
        json!(format!("http://{addr}/missing/page"))
    );

    // 6. Redirected manifest resolves against final URL.
    client
        .run(
            "Page.navigate",
            json!({ "url": format!("http://{addr}/redirect/page") }),
            Some(&session),
        )
        .await;
    let redir = client
        .run("Page.getAppManifest", json!({}), Some(&session))
        .await;
    assert_eq!(
        redir["url"],
        json!(format!("http://{addr}/final/final.webmanifest"))
    );
    assert_eq!(
        redir["manifest"]["startUrl"],
        json!(format!("http://{addr}/final/start"))
    );

    // 7. Data URL manifest: relative start_url/scope/icons cannot resolve
    //    against non-hierarchical `data:` base (Chromium semantics).
    let data_url = "data:application/manifest+json,%7B%22start_url%22%3A%22relative-start%22%2C%22scope%22%3A%22.%2F%22%2C%22icons%22%3A%5B%7B%22src%22%3A%22icon.png%22%7D%5D%7D";
    client
        .eval(
            &format!(
                "document.querySelector('link[rel~=manifest]').setAttribute('href', '{data_url}')"
            ),
            &session,
        )
        .await;
    let embedded = client
        .run("Page.getAppManifest", json!({}), Some(&session))
        .await;
    assert_eq!(embedded["url"], json!(data_url));
    assert_eq!(
        embedded["manifest"]["startUrl"],
        json!(format!("http://{addr}/redirect/page"))
    );
    assert_eq!(
        embedded["manifest"]["scope"],
        json!(format!("http://{addr}/redirect/"))
    );
    assert!(
        embedded["manifest"].get("icons").is_none(),
        "relative icon inside data: manifest must be omitted: {embedded}"
    );
}

/// P0-9: `IdleDetector` + `Emulation.setIdleOverride` / `clearIdleOverride`:
/// initial `[null, null, null]`, `start()` -> `["active", "unlocked"]` + `change`,
/// override transitions, multi-session last-writer & detach persistence, child
/// iframe isolation, `history.pushState` preservation, cross-document reset,
/// sibling target isolation, and invalid param validation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p0_9_emulation_idle_override_and_detector() {
    let _net = crate::server::test_util::net_env_guard();
    let site = axum::Router::new()
        .route(
            "/page1",
            axum::routing::get(|| async {
                axum::response::Html(
                    "<!doctype html><body><iframe id='sub' src='/child'></iframe></body>",
                )
            }),
        )
        .route(
            "/child",
            axum::routing::get(|| async {
                axum::response::Html("<!doctype html><body>child</body>")
            }),
        )
        .route(
            "/page2",
            axum::routing::get(|| async {
                axum::response::Html("<!doctype html><body>page2</body>")
            }),
        );

    let (mut client, addr) = connect(site).await;
    let target_a = client
        .run(
            "Target.createTarget",
            json!({ "url": format!("http://{addr}/page1") }),
            None,
        )
        .await["targetId"]
        .as_str()
        .unwrap()
        .to_string();
    let primary = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": target_a, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    let peer = client
        .run(
            "Target.attachToTarget",
            json!({ "targetId": target_a, "flatten": true }),
            None,
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    client.run("Page.enable", json!({}), Some(&primary)).await;
    client
        .run("Runtime.enable", json!({}), Some(&primary))
        .await;

    // 1. Initial detector state & start() -> ["active", "unlocked"] + 1 change event.
    let init = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": r#"(async () => {
                    const d = new IdleDetector();
                    const initial = [d.userState, d.screenState, d.onchange];
                    globalThis.__idleEvents = [];
                    d.addEventListener('change', () => {
                        globalThis.__idleEvents.push([d.userState, d.screenState]);
                    });
                    await d.start();
                    globalThis.__d = d;
                    return { initial, afterStart: [d.userState, d.screenState], events: globalThis.__idleEvents };
                })()"#,
                "awaitPromise": true,
                "returnByValue": true,
            }),
            Some(&primary),
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(init["initial"], json!([null, null, null]));
    assert_eq!(init["afterStart"], json!(["active", "unlocked"]));
    assert_eq!(init["events"], json!([["active", "unlocked"]]));

    // 2. setIdleOverride(false, false) -> ["idle", "locked"] + change event.
    client
        .run(
            "Emulation.setIdleOverride",
            json!({ "isUserActive": false, "isScreenUnlocked": false }),
            Some(&primary),
        )
        .await;
    let after_set = client
        .eval(
            "[globalThis.__d.userState, globalThis.__d.screenState, globalThis.__idleEvents.length]",
            &primary,
        )
        .await;
    assert_eq!(after_set, json!(["idle", "locked", 2]));

    // 3. Peer session last-writer wins (with extra ignored key) & persists after detach.
    client
        .run(
            "Emulation.setIdleOverride",
            json!({ "isUserActive": true, "isScreenUnlocked": false, "ignoredExtra": true }),
            Some(&peer),
        )
        .await;
    client
        .run(
            "Target.detachFromTarget",
            json!({ "sessionId": peer }),
            None,
        )
        .await;
    let after_peer = client
        .eval(
            "[globalThis.__d.userState, globalThis.__d.screenState, globalThis.__idleEvents.length]",
            &primary,
        )
        .await;
    assert_eq!(after_peer, json!(["active", "locked", 3]));

    // 4. Child iframe is isolated from main-frame override.
    let tree = client
        .run("Page.getFrameTree", json!({}), Some(&primary))
        .await;
    let child_fid = tree["frameTree"]["childFrames"][0]["frame"]["id"]
        .as_str()
        .expect("child frame present")
        .to_string();
    let child_ctx = client
        .run(
            "Page.createIsolatedWorld",
            json!({ "frameId": child_fid, "worldName": "" }),
            Some(&primary),
        )
        .await["executionContextId"]
        .as_i64()
        .unwrap();
    let child_state = client
        .run(
            "Runtime.evaluate",
            json!({
                "contextId": child_ctx,
                "expression": "(async () => { const d = new IdleDetector(); await d.start(); return [d.userState, d.screenState]; })()",
                "awaitPromise": true,
                "returnByValue": true,
            }),
            Some(&primary),
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(child_state, json!(["active", "unlocked"]));

    // 5. Sibling target is isolated.
    let (_, other_session) = open_owned_page(&mut client, 20).await;
    let other_state = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": "(async () => { const d = new IdleDetector(); await d.start(); return [d.userState, d.screenState]; })()",
                "awaitPromise": true,
                "returnByValue": true,
            }),
            Some(&other_session),
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(other_state, json!(["active", "unlocked"]));

    // 6. clearIdleOverride (with extra ignored key) restores ["active", "unlocked"].
    client
        .run(
            "Emulation.clearIdleOverride",
            json!({ "ignoredExtra": true }),
            Some(&primary),
        )
        .await;
    let after_clear = client
        .eval(
            "[globalThis.__d.userState, globalThis.__d.screenState, globalThis.__idleEvents.length]",
            &primary,
        )
        .await;
    assert_eq!(after_clear, json!(["active", "unlocked", 4]));

    // 7. Same-document pushState preserves override; cross-document navigation resets it.
    client
        .run(
            "Emulation.setIdleOverride",
            json!({ "isUserActive": false, "isScreenUnlocked": false }),
            Some(&primary),
        )
        .await;
    let after_push = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": "(async () => { history.pushState({}, '', '/page1#same'); const d = new IdleDetector(); await d.start(); return [d.userState, d.screenState]; })()",
                "awaitPromise": true,
                "returnByValue": true,
            }),
            Some(&primary),
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(after_push, json!(["idle", "locked"]));

    client
        .run(
            "Page.navigate",
            json!({ "url": format!("http://{addr}/page2") }),
            Some(&primary),
        )
        .await;
    let after_nav = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": "(async () => { const d = new IdleDetector(); await d.start(); return [d.userState, d.screenState]; })()",
                "awaitPromise": true,
                "returnByValue": true,
            }),
            Some(&primary),
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(after_nav, json!(["active", "unlocked"]));

    // 8. Invalid params fail with -32602 ("Invalid").
    for bad in [
        json!({}),
        json!({ "isUserActive": true }),
        json!({ "isScreenUnlocked": true }),
        json!({ "isUserActive": null, "isScreenUnlocked": true }),
        json!({ "isUserActive": "true", "isScreenUnlocked": true }),
    ] {
        let msg = client
            .invalid("Emulation.setIdleOverride", bad, Some(&primary))
            .await;
        assert!(
            msg.contains("Invalid"),
            "expected Invalid error, got: {msg}"
        );
    }
}
