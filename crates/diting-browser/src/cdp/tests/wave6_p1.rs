//! Wave 6 P1 regression tests covering:
//! 1. `Fetch.continueResponse` overriding `200` to `204` / `205` (`net::ERR_ABORTED`) while
//!    retaining the active Document and JS execution context.
//! 2. `Page.navigate` `302` redirect paused only at `Response` stage on the final hop and failed
//!    with `Fetch.failRequest` (`BlockedByClient` / `TimedOut`) under a single `requestId`.
//! 3. Async `<form method="POST" enctype="text/plain">` `307 -> 303 -> 200` mixed-redirect chain
//!    paused at `Response` stage (`probe=body\r\n`, per-hop `Content-Type`, `[307, 303, 200]`
//!    `ExtraInfo`, zero duplicates across `continueResponse`, `failRequest`, and `attachment`).
//! 4. `document.open()` resetting `globalThis._fileInputs` across DOM `_nid` reuse.

use axum::response::IntoResponse;

use super::*;

async fn send_only(client: &mut Client, id: u64, method: &str, params: Value, session: &str) {
    let msg = json!({ "id": id, "method": method, "params": params, "sessionId": session });
    client
        .ws
        .send(Message::Text(msg.to_string().into()))
        .await
        .expect("send");
}

async fn wait_reply(client: &mut Client, id: u64) -> Value {
    if let Some(pos) = client
        .events
        .iter()
        .position(|f| f.get("id").and_then(|v| v.as_u64()) == Some(id))
    {
        return client.events.remove(pos);
    }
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

fn header_ci<'a>(obj: &'a Value, name: &str) -> Option<&'a str> {
    obj.as_object()?
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .and_then(|(_, v)| v.as_str())
}

/// P1-1: `Fetch.continueResponse` overriding `200` to `204` or `205` aborts navigation
/// with `net::ERR_ABORTED` while retaining the live document and main-world context.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p1_1_overridden_204_and_205_retain_document_and_report_err_aborted() {
    let _net = crate::server::test_util::net_env_guard();
    let site = axum::Router::new()
        .route(
            "/origin",
            axum::routing::get(|| async {
                axum::response::Html(
                    "<!doctype html><html><body><div id='stay'>origin-alive</div></body></html>",
                )
            }),
        )
        .route(
            "/override-target",
            axum::routing::get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    "<!doctype html><html><body>should-not-commit</body></html>",
                )
            }),
        );

    let (mut client, addr) = connect(site).await;
    let (_, session) = open_owned_page(&mut client, 1).await;
    client.run("Page.enable", json!({}), Some(&session)).await;
    client
        .run("Network.enable", json!({}), Some(&session))
        .await;
    let origin_url = format!("http://{addr}/origin");
    client
        .run(
            "Page.navigate",
            json!({ "url": origin_url }),
            Some(&session),
        )
        .await;
    client.eval("window.__marker = 'retained';", &session).await;
    let ctx_before = main_context(&client);

    client
        .run(
            "Fetch.enable",
            json!({
                "patterns": [{
                    "urlPattern": "**/override-target*",
                    "requestStage": "Response"
                }]
            }),
            Some(&session),
        )
        .await;

    for (idx, code) in [204u16, 205u16].into_iter().enumerate() {
        client.events.clear();
        let nav_id = 700 + idx as u64;
        send_only(
            &mut client,
            nav_id,
            "Page.navigate",
            json!({ "url": format!("http://{addr}/override-target?code={code}") }),
            &session,
        )
        .await;

        let pause = loop {
            let f = client
                .next_frame(Duration::from_secs(15))
                .await
                .expect("Fetch.requestPaused");
            if f["method"] == "Fetch.requestPaused" {
                break f;
            }
            client.events.push(f);
        };
        let pid = pause["params"]["requestId"].as_str().unwrap().to_string();
        client
            .run(
                "Fetch.continueResponse",
                json!({
                    "requestId": pid,
                    "responseCode": code,
                    "responseHeaders": [
                        { "name": "Content-Type", "value": "text/html; charset=utf-8" }
                    ]
                }),
                Some(&session),
            )
            .await;

        let reply = wait_reply(&mut client, nav_id).await;
        assert_eq!(
            reply["result"]["errorText"],
            json!("net::ERR_ABORTED"),
            "code={code} reply={reply}"
        );
        assert_eq!(
            client.eval("location.href", &session).await,
            json!(origin_url)
        );
        assert_eq!(
            client.eval("window.__marker", &session).await,
            json!("retained")
        );
        let ctx_eval = client
            .run(
                "Runtime.evaluate",
                json!({
                    "contextId": ctx_before,
                    "expression": "document.getElementById('stay').textContent",
                    "returnByValue": true
                }),
                Some(&session),
            )
            .await;
        assert_eq!(ctx_eval["result"]["value"], json!("origin-alive"));
    }
}

/// P1-2: `Page.navigate` 302 redirect paused at `Response` stage on `/redirect-final`
/// and failed via `Fetch.failRequest` emits exactly one Document `requestId` across both hops.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p1_2_redirect_fail_request_at_response_stage_uses_single_request_id() {
    let _net = crate::server::test_util::net_env_guard();
    let site = axum::Router::new()
        .route(
            "/redirect-start",
            axum::routing::get(|| async {
                (
                    axum::http::StatusCode::FOUND,
                    [(axum::http::header::LOCATION, "/redirect-final")],
                    "",
                )
            }),
        )
        .route(
            "/redirect-final",
            axum::routing::get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    "<!doctype html><html><body>final</body></html>",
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
                    "urlPattern": "**/redirect-final",
                    "requestStage": "Response"
                }]
            }),
            Some(&session),
        )
        .await;

    for (idx, (reason, expected_err)) in [
        ("BlockedByClient", "net::ERR_BLOCKED_BY_CLIENT"),
        ("TimedOut", "net::ERR_TIMED_OUT"),
    ]
    .into_iter()
    .enumerate()
    {
        client.events.clear();
        let nav_id = 720 + idx as u64;
        let start_url = format!("http://{addr}/redirect-start");
        let final_url = format!("http://{addr}/redirect-final");
        send_only(
            &mut client,
            nav_id,
            "Page.navigate",
            json!({ "url": start_url }),
            &session,
        )
        .await;

        let mut collected = Vec::new();
        let pause = loop {
            let f = client
                .next_frame(Duration::from_secs(15))
                .await
                .expect("Fetch.requestPaused");
            if f["method"] == "Fetch.requestPaused" {
                collected.push(f.clone());
                break f;
            }
            collected.push(f);
        };
        let pid = pause["params"]["requestId"].as_str().unwrap().to_string();
        let net_id = pause["params"]["networkId"].as_str().unwrap().to_string();
        client
            .run(
                "Fetch.failRequest",
                json!({ "requestId": pid, "errorReason": reason }),
                Some(&session),
            )
            .await;

        let reply = wait_reply(&mut client, nav_id).await;
        assert_eq!(reply["result"]["errorText"], json!(expected_err));
        collected.extend(std::mem::take(&mut client.events));

        let doc_reqs: Vec<&Value> = collected
            .iter()
            .filter(|e| {
                e["method"] == "Network.requestWillBeSent" && e["params"]["type"] == "Document"
            })
            .collect();
        let unique_ids: std::collections::HashSet<&str> = doc_reqs
            .iter()
            .filter_map(|e| e["params"]["requestId"].as_str())
            .collect();
        assert_eq!(
            unique_ids.len(),
            1,
            "expected 1 Document requestId for {reason}, got {doc_reqs:?}"
        );
        let urls: Vec<&str> = doc_reqs
            .iter()
            .filter_map(|e| e["params"]["request"]["url"].as_str())
            .collect();
        assert_eq!(urls, vec![start_url.as_str(), final_url.as_str()]);

        let resp_extras: Vec<u64> = collected
            .iter()
            .filter(|e| {
                e["method"] == "Network.responseReceivedExtraInfo"
                    && e["params"]["requestId"] == net_id
            })
            .filter_map(|e| e["params"]["statusCode"].as_u64())
            .collect();
        assert_eq!(resp_extras, vec![302, 200]);

        let navigated = collected
            .iter()
            .rev()
            .find(|e| e["method"] == "Page.frameNavigated")
            .expect("error doc frameNavigated");
        assert_eq!(
            navigated["params"]["frame"]["url"],
            json!("chrome-error://chromewebdata/")
        );
        assert_eq!(
            navigated["params"]["frame"]["unreachableUrl"],
            json!(final_url)
        );
    }
}

/// P1-3: `<form method="POST" enctype="text/plain">` across `307 -> 303 -> 200` paused
/// at `Response` stage emits exact per-hop metadata before resolution and zero duplicates
/// on `continueResponse`, `failRequest`, and `Content-Disposition: attachment`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p1_3_mixed_redirect_form_text_plain_response_pause_continue_fail_and_attachment() {
    let _net = crate::server::test_util::net_env_guard();
    let site = axum::Router::new()
        .route(
            "/form",
            axum::routing::get(|q: axum::extract::Query<std::collections::HashMap<String, String>>| async move {
                let mode = q.get("mode").cloned().unwrap_or_default();
                axum::response::Html(format!(
                    "<!doctype html><html><body>\
                     <form id='f' method='POST' enctype='text/plain' action='/start?mode={mode}'>\
                       <input name='probe' value='body'>\
                     </form></body></html>"
                ))
            }),
        )
        .route(
            "/start",
            axum::routing::post(
                |q: axum::extract::Query<std::collections::HashMap<String, String>>,
                 headers: axum::http::HeaderMap,
                 body: String| async move {
                    let ct = headers
                        .get(axum::http::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    assert!(
                        ct.eq_ignore_ascii_case("text/plain"),
                        "hop 0 Content-Type must be text/plain, got {ct}"
                    );
                    assert_eq!(body, "probe=body\r\n");
                    let mode = q.get("mode").cloned().unwrap_or_default();
                    (
                        axum::http::StatusCode::TEMPORARY_REDIRECT,
                        [(axum::http::header::LOCATION, format!("/middle?mode={mode}"))],
                        "",
                    )
                },
            ),
        )
        .route(
            "/middle",
            axum::routing::post(
                |q: axum::extract::Query<std::collections::HashMap<String, String>>,
                 headers: axum::http::HeaderMap,
                 body: String| async move {
                    let ct = headers
                        .get(axum::http::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    assert!(
                        ct.eq_ignore_ascii_case("text/plain"),
                        "hop 1 (307) Content-Type must be text/plain, got {ct}"
                    );
                    assert_eq!(body, "probe=body\r\n");
                    let mode = q.get("mode").cloned().unwrap_or_default();
                    (
                        axum::http::StatusCode::SEE_OTHER,
                        [(axum::http::header::LOCATION, format!("/final?mode={mode}"))],
                        "",
                    )
                },
            ),
        )
        .route(
            "/final",
            axum::routing::get(
                |q: axum::extract::Query<std::collections::HashMap<String, String>>| async move {
                    if q.get("mode").map(String::as_str) == Some("attach") {
                        (
                            [
                                (axum::http::header::CONTENT_TYPE, "text/plain"),
                                (
                                    axum::http::header::CONTENT_DISPOSITION,
                                    "attachment; filename=\"probe.txt\"",
                                ),
                            ],
                            "attachment-bytes",
                        )
                            .into_response()
                    } else {
                        (
                            [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
                            "<!doctype html><html><body><div id='landed'>mixed-ok</div></body></html>",
                        )
                            .into_response()
                    }
                },
            ),
        );

    let (mut client, addr) = connect(site).await;
    let (_, session) = open_owned_page(&mut client, 1).await;
    client.run("Page.enable", json!({}), Some(&session)).await;
    client
        .run("Network.enable", json!({}), Some(&session))
        .await;
    client
        .run(
            "Browser.setDownloadBehavior",
            json!({ "behavior": "allow", "downloadPath": "/tmp", "eventsEnabled": true }),
            None,
        )
        .await;
    client
        .run(
            "Fetch.enable",
            json!({
                "patterns": [{
                    "urlPattern": "**/final*",
                    "requestStage": "Response"
                }]
            }),
            Some(&session),
        )
        .await;

    for (action, mode) in [
        ("continue", "html"),
        ("fail", "html"),
        ("continue", "attach"),
    ] {
        let form_url = format!("http://{addr}/form?mode={mode}");
        client
            .run("Page.navigate", json!({ "url": form_url }), Some(&session))
            .await;
        client.events.clear();
        // Re-announce the freshly committed document's main world: the
        // navigation's own `executionContextCreated` was just cleared.
        client
            .run("Runtime.disable", json!({}), Some(&session))
            .await;
        client
            .run("Runtime.enable", json!({}), Some(&session))
            .await;

        let start_url = format!("http://{addr}/start?mode={mode}");
        let middle_url = format!("http://{addr}/middle?mode={mode}");
        let final_url = format!("http://{addr}/final?mode={mode}");

        client
            .run(
                "Runtime.evaluate",
                json!({
                    "expression": "setTimeout(() => document.getElementById('f').submit(), 0);",
                    "returnByValue": true
                }),
                Some(&session),
            )
            .await;

        let mut pre_events = std::mem::take(&mut client.events);
        let pause = if let Some(pos) = pre_events
            .iter()
            .position(|e| e["method"] == "Fetch.requestPaused")
        {
            pre_events[pos].clone()
        } else {
            loop {
                let f = client
                    .next_frame(Duration::from_secs(15))
                    .await
                    .expect("waiting for Fetch.requestPaused on /final");
                pre_events.push(f.clone());
                if f["method"] == "Fetch.requestPaused" {
                    break f;
                }
            }
        };

        let pid = pause["params"]["requestId"].as_str().unwrap().to_string();
        let net_id = pause["params"]["networkId"].as_str().unwrap().to_string();

        // Verify pre-pause events already have all 3 hops in exact order.
        let pre_reqs: Vec<&Value> = pre_events
            .iter()
            .filter(|e| {
                e["method"] == "Network.requestWillBeSent" && e["params"]["requestId"] == net_id
            })
            .collect();
        assert_eq!(
            pre_reqs.len(),
            3,
            "pre-pause reqs ({action}/{mode}): {pre_events:?}"
        );
        assert_eq!(pre_reqs[0]["params"]["request"]["url"], json!(start_url));
        assert_eq!(pre_reqs[0]["params"]["request"]["method"], json!("POST"));
        assert_eq!(
            pre_reqs[0]["params"]["request"]["postData"],
            json!("probe=body\r\n")
        );
        assert_eq!(
            header_ci(&pre_reqs[0]["params"]["request"]["headers"], "content-type"),
            Some("text/plain")
        );
        assert_eq!(pre_reqs[1]["params"]["request"]["url"], json!(middle_url));
        assert_eq!(pre_reqs[1]["params"]["request"]["method"], json!("POST"));
        assert_eq!(
            pre_reqs[1]["params"]["request"]["postData"],
            json!("probe=body\r\n")
        );
        assert_eq!(
            header_ci(&pre_reqs[1]["params"]["request"]["headers"], "content-type"),
            Some("text/plain")
        );
        assert_eq!(pre_reqs[2]["params"]["request"]["url"], json!(final_url));
        assert_eq!(pre_reqs[2]["params"]["request"]["method"], json!("GET"));
        assert!(
            header_ci(&pre_reqs[2]["params"]["request"]["headers"], "content-type").is_none(),
            "303 GET hop must drop Content-Type"
        );

        let pre_req_extras: Vec<&Value> = pre_events
            .iter()
            .filter(|e| {
                e["method"] == "Network.requestWillBeSentExtraInfo"
                    && e["params"]["requestId"] == net_id
            })
            .collect();
        assert_eq!(pre_req_extras.len(), 3);
        assert_eq!(
            header_ci(&pre_req_extras[0]["params"]["headers"], "content-type"),
            Some("text/plain")
        );
        assert_eq!(
            header_ci(&pre_req_extras[1]["params"]["headers"], "content-type"),
            Some("text/plain")
        );
        assert!(header_ci(&pre_req_extras[2]["params"]["headers"], "content-type").is_none());

        let pre_resp_extras: Vec<u64> = pre_events
            .iter()
            .filter(|e| {
                e["method"] == "Network.responseReceivedExtraInfo"
                    && e["params"]["requestId"] == net_id
            })
            .filter_map(|e| e["params"]["statusCode"].as_u64())
            .collect();
        assert_eq!(pre_resp_extras, vec![307, 303, 200]);

        if action == "fail" {
            client
                .run(
                    "Fetch.failRequest",
                    json!({ "requestId": pid, "errorReason": "BlockedByClient" }),
                    Some(&session),
                )
                .await;
            let mut post_events = pre_events;
            loop {
                let Some(f) = client.next_frame(Duration::from_secs(10)).await else {
                    break;
                };
                let done = f["method"] == "Page.loadEventFired";
                post_events.push(f);
                if done {
                    break;
                }
            }
            post_events.extend(std::mem::take(&mut client.events));
            assert_eq!(
                post_events
                    .iter()
                    .filter(|e| e["method"] == "Network.requestWillBeSent"
                        && e["params"]["type"] == "Document")
                    .count(),
                3,
                "must not emit duplicate requestWillBeSent on fail"
            );
            let fn_ev = post_events
                .iter()
                .rev()
                .find(|e| e["method"] == "Page.frameNavigated")
                .expect("error doc frameNavigated on form fail");
            assert_eq!(
                fn_ev["params"]["frame"]["url"],
                json!("chrome-error://chromewebdata/")
            );
            assert_eq!(fn_ev["params"]["frame"]["unreachableUrl"], json!(final_url));
            let hist = client
                .run("Page.getNavigationHistory", json!({}), Some(&session))
                .await;
            let last_hist_url = hist["entries"]
                .as_array()
                .and_then(|a| a.last())
                .and_then(|e| e["url"].as_str())
                .unwrap_or("");
            assert_eq!(last_hist_url, final_url);
        } else if mode == "attach" {
            let ctx_before = pre_events
                .iter()
                .rev()
                .find(|e| e["method"] == "Runtime.executionContextCreated")
                .and_then(|e| e["params"]["context"]["id"].as_i64())
                .expect("an execution context was announced");
            client
                .run(
                    "Fetch.continueResponse",
                    json!({ "requestId": pid }),
                    Some(&session),
                )
                .await;
            let mut post_events = pre_events;
            loop {
                let Some(f) = client.next_frame(Duration::from_millis(400)).await else {
                    break;
                };
                post_events.push(f);
            }
            post_events.extend(std::mem::take(&mut client.events));
            assert_eq!(
                post_events
                    .iter()
                    .filter(|e| e["method"] == "Network.requestWillBeSent"
                        && e["params"]["type"] == "Document")
                    .count(),
                3,
                "attachment continue must not duplicate requestWillBeSent: {post_events:?}"
            );
            assert_eq!(
                client.eval("location.href", &session).await,
                json!(form_url)
            );
            let ctx_check = client
                .run(
                    "Runtime.evaluate",
                    json!({
                        "contextId": ctx_before,
                        "expression": "document.getElementById('f').tagName",
                        "returnByValue": true
                    }),
                    Some(&session),
                )
                .await;
            assert_eq!(ctx_check["result"]["value"], json!("FORM"));
        } else {
            client
                .run(
                    "Fetch.continueResponse",
                    json!({ "requestId": pid }),
                    Some(&session),
                )
                .await;
            let mut post_events = pre_events;
            loop {
                let Some(f) = client.next_frame(Duration::from_secs(10)).await else {
                    break;
                };
                let done = f["method"] == "Page.loadEventFired";
                post_events.push(f);
                if done {
                    break;
                }
            }
            post_events.extend(std::mem::take(&mut client.events));
            assert_eq!(
                post_events
                    .iter()
                    .filter(|e| e["method"] == "Network.requestWillBeSent"
                        && e["params"]["type"] == "Document")
                    .count(),
                3,
                "continueResponse must not duplicate requestWillBeSent"
            );
            assert_eq!(
                post_events
                    .iter()
                    .filter(|e| e["method"] == "Network.responseReceivedExtraInfo"
                        && e["params"]["requestId"] == net_id)
                    .count(),
                3,
                "continueResponse must not duplicate responseReceivedExtraInfo"
            );
            assert_eq!(
                client.eval("location.href", &session).await,
                json!(final_url)
            );
        }
    }
}

/// P1-4: `document.open()` clears `globalThis._fileInputs` so a fresh `<input type="file">`
/// assigned the same DOM `_nid` does not inherit stale files from the previous document.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p1_4_document_open_resets_file_input_nid_cache() {
    let _net = crate::server::test_util::net_env_guard();
    let site = axum::Router::new().route(
        "/file-page",
        axum::routing::get(|| async {
            axum::response::Html(
                "<!doctype html><html><body><input id='f' type='file'></body></html>",
            )
        }),
    );

    let (mut client, addr) = connect(site).await;
    let session = page_at(&mut client, 1, &format!("http://{addr}/file-page")).await;

    let tmp_path = std::env::temp_dir().join("diting_wave6_p1_upload_probe.txt");
    std::fs::write(&tmp_path, b"upload contents").expect("write temp file");

    let doc = client
        .run("DOM.getDocument", json!({ "depth": -1 }), Some(&session))
        .await;
    let root_id = doc["root"]["nodeId"].as_i64().unwrap();
    let input_id = client
        .run(
            "DOM.querySelector",
            json!({ "nodeId": root_id, "selector": "#f" }),
            Some(&session),
        )
        .await["nodeId"]
        .as_i64()
        .unwrap();

    client
        .run(
            "DOM.setFileInputFiles",
            json!({
                "nodeId": input_id,
                "files": [tmp_path.to_string_lossy()]
            }),
            Some(&session),
        )
        .await;
    assert_eq!(
        client
            .eval("document.getElementById('f').files[0].size", &session)
            .await,
        json!(15)
    );

    let after_open = client
        .eval(
            "(() => { document.open(); document.write('<!doctype html><html><body><input id=\"f\" type=\"file\"></body></html>'); document.close(); return document.getElementById('f').files.length; })()",
            &session,
        )
        .await;
    let _ = std::fs::remove_file(&tmp_path);
    assert_eq!(
        after_open,
        json!(0),
        "document.open() must clear stale _fileInputs entries"
    );
}

/// P1-5: Un-intercepted `<a download>` click keeps the committed document's `loaderId`
/// and emits `requestId != loaderId` so Playwright does not leave a pending frame
/// navigation barrier blocking subsequent locator actions on the page.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p1_5_unintercepted_anchor_download_keeps_current_loader_and_distinct_request_id() {
    let _net = crate::server::test_util::net_env_guard();
    let site = axum::Router::new()
        .route(
            "/download-page",
            axum::routing::get(|| async {
                axum::response::Html(
                    "<!doctype html><a id='dl' href='/download' download>download</a>",
                )
            }),
        )
        .route(
            "/download",
            axum::routing::get(|| async {
                (
                    [
                        (axum::http::header::CONTENT_TYPE, "text/plain"),
                        (
                            axum::http::header::CONTENT_DISPOSITION,
                            "attachment; filename=\"smoke-download.txt\"",
                        ),
                    ],
                    "download contents",
                )
            }),
        );

    let (mut client, addr) = connect(site).await;
    let (_, session) = open_owned_page(&mut client, 1).await;
    client.run("Page.enable", json!({}), Some(&session)).await;
    client
        .run("Network.enable", json!({}), Some(&session))
        .await;
    let dl_dir = std::env::temp_dir().join("diting_wave6_p1_dl_probe");
    let _ = std::fs::create_dir_all(&dl_dir);
    client
        .run(
            "Browser.setDownloadBehavior",
            json!({
                "behavior": "allow",
                "downloadPath": dl_dir.to_string_lossy(),
                "eventsEnabled": true
            }),
            None,
        )
        .await;

    let nav = client
        .run(
            "Page.navigate",
            json!({ "url": format!("http://{addr}/download-page") }),
            Some(&session),
        )
        .await;
    let committed_loader = nav["loaderId"].as_str().unwrap().to_string();
    client.events.clear();

    client
        .eval("document.getElementById('dl').click(); true", &session)
        .await;

    let mut events = std::mem::take(&mut client.events);
    loop {
        let Some(f) = client.next_frame(Duration::from_millis(300)).await else {
            break;
        };
        let done =
            f["method"] == "Browser.downloadProgress" && f["params"]["state"] == json!("completed");
        events.push(f);
        if done {
            break;
        }
    }

    let doc_req = events
        .iter()
        .find(|e| e["method"] == "Network.requestWillBeSent" && e["params"]["type"] == "Document")
        .expect("download Document requestWillBeSent");
    assert_eq!(doc_req["params"]["loaderId"], json!(committed_loader));
    assert_ne!(
        doc_req["params"]["requestId"],
        json!(committed_loader),
        "un-intercepted download must not hijack committed loaderId as requestId"
    );

    let tree = client
        .run("Page.getFrameTree", json!({}), Some(&session))
        .await;
    assert_eq!(
        tree["frameTree"]["frame"]["loaderId"],
        json!(committed_loader),
        "active document loaderId must remain unchanged after download"
    );
    let _ = std::fs::remove_dir_all(&dl_dir);
}
