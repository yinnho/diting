//! End-to-end W3C WebDriver BiDi integration tests over real loopback WebSockets
//! (`GET /session` standalone and Classic `POST /session` `webSocketUrl: true` upgrade).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::Html;
use axum::routing::get;
#[cfg(feature = "screenshot")]
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::{SinkExt as _, StreamExt as _};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tower::ServiceExt as _;

use super::routes_with_webdriver;

type WsConn = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct BidiTestClient {
    ws: WsConn,
    next_id: u64,
    events: Vec<Value>,
    responses: HashMap<u64, Value>,
}

impl BidiTestClient {
    async fn connect(url: &str) -> Self {
        let (ws, _) = tokio_tungstenite::connect_async(url)
            .await
            .expect("connect BiDi WebSocket");
        Self {
            ws,
            next_id: 0,
            events: Vec::new(),
            responses: HashMap::new(),
        }
    }

    async fn send(&mut self, method: &str, params: Value) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let frame = json!({ "id": id, "method": method, "params": params }).to_string();
        self.ws
            .send(WsMsg::Text(frame.into()))
            .await
            .expect("send BiDi frame");
        id
    }

    async fn pump_once(&mut self, timeout: Duration) -> Value {
        let deadline = Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            let raw = tokio::time::timeout(rem, self.ws.next())
                .await
                .expect("timed out waiting for BiDi WS frame")
                .expect("BiDi WS closed unexpectedly")
                .expect("BiDi WS read error");
            match raw {
                WsMsg::Text(text) => {
                    let v: Value =
                        serde_json::from_str(&text).expect("BiDi WS frame must be valid JSON");
                    if v.get("type").and_then(Value::as_str) == Some("event") {
                        self.events.push(v.clone());
                    } else if let Some(id) = v.get("id").and_then(Value::as_u64) {
                        self.responses.insert(id, v.clone());
                    }
                    return v;
                }
                WsMsg::Ping(payload) => {
                    let _ = self.ws.send(WsMsg::Pong(payload)).await;
                }
                WsMsg::Pong(_) => {}
                other => panic!("unexpected BiDi WS frame: {other:?}"),
            }
        }
    }

    async fn wait_response(&mut self, id: u64) -> Value {
        if let Some(resp) = self.responses.remove(&id) {
            return resp;
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            assert!(
                !rem.is_zero(),
                "timed out waiting for BiDi response id={id}"
            );
            self.pump_once(rem).await;
            if let Some(resp) = self.responses.remove(&id) {
                return resp;
            }
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.send(method, params).await;
        self.wait_response(id).await
    }

    async fn call_ok(&mut self, method: &str, params: Value) -> Value {
        let resp = self.call(method, params).await;
        assert_eq!(
            resp["type"], "success",
            "expected success for {method}, got: {resp}"
        );
        resp["result"].clone()
    }

    async fn call_err(&mut self, method: &str, params: Value) -> String {
        let resp = self.call(method, params).await;
        assert_eq!(
            resp["type"], "error",
            "expected error for {method}, got: {resp}"
        );
        resp["error"]
            .as_str()
            .expect("error frame missing string 'error'")
            .to_string()
    }

    fn event_mark(&self) -> usize {
        self.events.len()
    }

    async fn wait_event_since(
        &mut self,
        since: usize,
        label: &str,
        pred: impl Fn(&Value) -> bool,
    ) -> Value {
        if let Some(found) = self.events[since..].iter().find(|e| pred(e)) {
            return found.clone();
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            assert!(
                !rem.is_zero(),
                "timed out waiting for BiDi event ({label}); seen since {since}: {:?}",
                &self.events[since..]
            );
            let frame = self.pump_once(rem).await;
            if frame.get("type").and_then(Value::as_str) == Some("event") && pred(&frame) {
                return frame;
            }
        }
    }

    async fn close(mut self) {
        let _ = self.ws.close(None).await;
    }
}

async fn spawn_bidi_server() -> (Router, SocketAddr, tokio::task::JoinHandle<()>) {
    let app = routes_with_webdriver();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app_clone = app.clone();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app_clone).await;
    });
    (app, addr, server)
}

async fn spawn_fixture_http_server() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    diting::diting_net::client::set_allow_private_network(true);
    let fixture_app = Router::new()
        .route(
            "/page1",
            get(|| async {
                Html(
                    r#"<!doctype html>
<html>
<head><meta charset="utf-8"><title>Page 1</title></head>
<body>
  <button id="btn">Go</button>
  <input id="inp" type="text">
  <script>console.log("page1-ready");</script>
</body>
</html>"#,
                )
            }),
        )
        .route(
            "/page2",
            get(|| async {
                Html(
                    r#"<!doctype html>
<html>
<head><meta charset="utf-8"><title>Page 2</title></head>
<body><h1>Page Two</h1></body>
</html>"#,
                )
            }),
        )
        .route(
            "/interactive",
            get(|| async {
                Html(
                    r#"<!doctype html>
<html>
<head><meta charset="utf-8"><title>Interactive</title></head>
<body>
  <button id="btn" style="position:absolute;left:10px;top:10px;width:120px;height:40px;">Click Me</button>
  <input id="inp" type="text" style="position:absolute;left:10px;top:80px;width:220px;height:32px;">
  <script>
    window.__clicks = 0;
    window.__keys = [];
    document.getElementById("btn").addEventListener("click", function() {
      window.__clicks += 1;
    });
    document.getElementById("inp").addEventListener("keydown", function(e) {
      window.__keys.push(e.key);
    });
  </script>
</body>
</html>"#,
                )
            }),
        )
        .route("/intercepted", get(|| async { "origin-fallback" }));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, fixture_app).await;
    });
    (addr, server)
}

async fn http_json(
    app: &Router,
    method: &str,
    uri: &str,
    host: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(h) = host {
        builder = builder.header("host", h);
    }
    let req = match body {
        Some(v) => builder
            .header("content-type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

#[tokio::test]
async fn bidi_standalone_session_lifecycle_subscribe_and_user_contexts() {
    let (_app, addr, server) = spawn_bidi_server().await;
    let mut client = BidiTestClient::connect(&format!("ws://{addr}/session")).await;

    // 1. session.status before session.new.
    let status = client.call_ok("session.status", json!({})).await;
    assert_eq!(status["ready"], true);

    // 2. session.new creates standalone session with initial about:blank context.
    let created = client
        .call_ok("session.new", json!({"capabilities": {}}))
        .await;
    assert_eq!(created["capabilities"]["browserName"], "diting");

    // 3. session.subscribe rejects unknown event names and accepts valid ones.
    let err = client
        .call_err("session.subscribe", json!({"events": ["bogus.event"]}))
        .await;
    assert_eq!(err, "invalid argument");

    let sub = client
        .call_ok(
            "session.subscribe",
            json!({"events": ["log.entryAdded", "browsingContext"]}),
        )
        .await;
    let sub_id = sub["subscription"].as_str().unwrap().to_string();

    // 4. browser.createUserContext / getUserContexts / removeUserContext.
    let uc = client.call_ok("browser.createUserContext", json!({})).await;
    let uc_id = uc["userContext"].as_str().unwrap().to_string();

    let ucs = client.call_ok("browser.getUserContexts", json!({})).await;
    assert_eq!(ucs["userContexts"].as_array().unwrap().len(), 2);

    client
        .call_ok("browser.removeUserContext", json!({"userContext": uc_id}))
        .await;

    // 5. session.unsubscribe by subscription id + session.end.
    client
        .call_ok("session.unsubscribe", json!({"subscriptions": [sub_id]}))
        .await;
    client.call_ok("session.end", json!({})).await;

    client.close().await;
    server.abort();
}

#[tokio::test]
async fn classic_webdriver_websocket_url_upgrade_streams_console_events() {
    let (app, addr, server) = spawn_bidi_server().await;

    let (status, created) = http_json(
        &app,
        "POST",
        "/session",
        Some(&addr.to_string()),
        Some(json!({"capabilities": {"alwaysMatch": {"webSocketUrl": true}}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let sid = created["value"]["sessionId"].as_str().unwrap().to_string();
    let ws_url = created["value"]["capabilities"]["webSocketUrl"]
        .as_str()
        .expect("webSocketUrl missing")
        .to_string();
    assert!(ws_url.ends_with(&format!("/session/{sid}")), "{ws_url}");

    let mut client = BidiTestClient::connect(&ws_url).await;
    client
        .call_ok("session.subscribe", json!({"events": ["log.entryAdded"]}))
        .await;

    let mark = client.event_mark();
    let (exec_status, _) = http_json(
        &app,
        "POST",
        &format!("/session/{sid}/execute/sync"),
        None,
        Some(json!({"script": "console.log('hello-from-classic'); return 1;", "args": []})),
    )
    .await;
    assert_eq!(exec_status, StatusCode::OK);

    let ev = client
        .wait_event_since(mark, "log.entryAdded", |e| e["method"] == "log.entryAdded")
        .await;
    assert_eq!(ev["params"]["text"], "hello-from-classic");

    // Closing WS must NOT destroy Classic-backed session.
    client.close().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (url_status, _) = http_json(&app, "GET", &format!("/session/{sid}/url"), None, None).await;
    assert_eq!(url_status, StatusCode::OK);

    // Classic DELETE /session/:sid tears down both sides.
    let (del_status, _) = http_json(&app, "DELETE", &format!("/session/{sid}"), None, None).await;
    assert_eq!(del_status, StatusCode::OK);
    server.abort();
}

#[tokio::test]
async fn bidi_e2e_standalone_navigation_locate_script_channel_screenshot_pdf_and_history() {
    let (_app, addr, server) = spawn_bidi_server().await;
    let (fixture_addr, fixture_server) = spawn_fixture_http_server().await;
    let page1_url = format!("http://{fixture_addr}/page1");
    let page2_url = format!("http://{fixture_addr}/page2");

    let mut client = BidiTestClient::connect(&format!("ws://{addr}/session")).await;

    // 1. session.status, session.new, session.subscribe, browsingContext.getTree.
    let status = client.call_ok("session.status", json!({})).await;
    assert_eq!(status["ready"], true);

    let created = client
        .call_ok("session.new", json!({"capabilities": {}}))
        .await;
    assert_eq!(created["capabilities"]["browserName"], "diting");

    client
        .call_ok(
            "session.subscribe",
            json!({"events": ["browsingContext", "log", "network", "script"]}),
        )
        .await;

    let tree = client.call_ok("browsingContext.getTree", json!({})).await;
    let cid = tree["contexts"][0]["context"]
        .as_str()
        .expect("initial context id")
        .to_string();

    // 2. Navigate to page 1 (wait: "complete") and verify lifecycle, console, and network events.
    let nav_mark = client.event_mark();
    let nav1 = client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": page1_url, "wait": "complete"}),
        )
        .await;
    assert_eq!(nav1["url"], page1_url);

    client
        .wait_event_since(nav_mark, "browsingContext.navigationStarted", |e| {
            e["method"] == "browsingContext.navigationStarted" && e["params"]["url"] == page1_url
        })
        .await;
    client
        .wait_event_since(nav_mark, "browsingContext.domContentLoaded", |e| {
            e["method"] == "browsingContext.domContentLoaded" && e["params"]["url"] == page1_url
        })
        .await;
    client
        .wait_event_since(nav_mark, "browsingContext.load", |e| {
            e["method"] == "browsingContext.load" && e["params"]["url"] == page1_url
        })
        .await;
    client
        .wait_event_since(nav_mark, "log.entryAdded(page1-ready)", |e| {
            e["method"] == "log.entryAdded" && e["params"]["text"] == "page1-ready"
        })
        .await;
    client
        .wait_event_since(nav_mark, "network.beforeRequestSent(page1)", |e| {
            e["method"] == "network.beforeRequestSent" && e["params"]["request"]["url"] == page1_url
        })
        .await;
    client
        .wait_event_since(nav_mark, "network.responseCompleted(page1)", |e| {
            e["method"] == "network.responseCompleted"
                && e["params"]["request"]["url"] == page1_url
                && e["params"]["response"]["status"] == 200
        })
        .await;

    // 3. browsingContext.locateNodes with css, xpath, and innerText.
    let css_res = client
        .call_ok(
            "browsingContext.locateNodes",
            json!({"context": cid, "locator": {"type": "css", "value": "#btn"}}),
        )
        .await;
    let btn_shared_id = css_res["nodes"][0]["sharedId"]
        .as_str()
        .expect("css locator missing sharedId")
        .to_string();
    assert_eq!(css_res["nodes"][0]["value"]["localName"], "button");

    let xpath_res = client
        .call_ok(
            "browsingContext.locateNodes",
            json!({"context": cid, "locator": {"type": "xpath", "value": "//button[@id='btn']"}}),
        )
        .await;
    assert_eq!(xpath_res["nodes"][0]["sharedId"], btn_shared_id);

    let text_res = client
        .call_ok(
            "browsingContext.locateNodes",
            json!({"context": cid, "locator": {"type": "innerText", "value": "Go"}}),
        )
        .await;
    assert_eq!(text_res["nodes"][0]["sharedId"], btn_shared_id);

    // 4. script.callFunction with { sharedId } + ChannelValue -> verify tagName & script.message.
    let ch_mark = client.event_mark();
    let call_res = client
        .call_ok(
            "script.callFunction",
            json!({
                "functionDeclaration": "(el, ch1) => { ch1({ ok: true, n: 42 }); return el.tagName; }",
                "target": { "context": cid },
                "arguments": [
                    { "sharedId": btn_shared_id },
                    { "type": "channel", "value": { "channel": "ch1" } }
                ],
                "awaitPromise": false
            }),
        )
        .await;
    assert_eq!(call_res["type"], "success");
    assert_eq!(call_res["result"]["type"], "string");
    assert_eq!(call_res["result"]["value"], "BUTTON");

    let ch_ev = client
        .wait_event_since(ch_mark, "script.message(ch1)", |e| {
            e["method"] == "script.message" && e["params"]["channel"] == "ch1"
        })
        .await;
    assert_eq!(ch_ev["params"]["data"]["type"], "object");
    let pairs = ch_ev["params"]["data"]["value"]
        .as_array()
        .expect("channel object value pairs");
    assert!(
        pairs
            .iter()
            .any(|p| p == &json!(["ok", {"type": "boolean", "value": true}])),
        "missing ok:true in channel payload: {ch_ev}"
    );
    assert!(
        pairs
            .iter()
            .any(|p| p == &json!(["n", {"type": "number", "value": 42}])),
        "missing n:42 in channel payload: {ch_ev}"
    );

    // 5. browsingContext.setViewport.
    client
        .call_ok(
            "browsingContext.setViewport",
            json!({"context": cid, "viewport": {"width": 640, "height": 480}}),
        )
        .await;
    let vp_eval = client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "window.innerWidth + 'x' + window.innerHeight",
                "target": { "context": cid },
                "awaitPromise": false
            }),
        )
        .await;
    assert_eq!(vp_eval["result"]["value"], "640x480");

    // 6. browsingContext.captureScreenshot (PNG magic bytes).
    #[cfg(feature = "screenshot")]
    {
        let shot = client
            .call_ok("browsingContext.captureScreenshot", json!({"context": cid}))
            .await;
        let b64 = shot["data"].as_str().expect("screenshot base64 data");
        let png_bytes = STANDARD.decode(b64).expect("decode PNG base64");
        assert!(
            png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            "screenshot did not start with PNG magic bytes"
        );
    }

    // 7. browsingContext.print (PDF header).
    #[cfg(all(feature = "screenshot", feature = "authoring"))]
    {
        let pdf = client
            .call_ok("browsingContext.print", json!({"context": cid}))
            .await;
        let b64 = pdf["data"].as_str().expect("pdf base64 data");
        let pdf_bytes = STANDARD.decode(b64).expect("decode PDF base64");
        assert!(
            pdf_bytes.starts_with(b"%PDF-"),
            "print output did not start with %PDF- header"
        );
    }

    // 8. Navigate to page 2 and exercise browsingContext.traverseHistory (-1, +1, -99).
    let nav2 = client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": page2_url, "wait": "complete"}),
        )
        .await;
    assert_eq!(nav2["url"], page2_url);

    client
        .call_ok(
            "browsingContext.traverseHistory",
            json!({"context": cid, "delta": -1}),
        )
        .await;
    let back_tree = client
        .call_ok("browsingContext.getTree", json!({"root": cid}))
        .await;
    assert_eq!(back_tree["contexts"][0]["url"], page1_url);

    client
        .call_ok(
            "browsingContext.traverseHistory",
            json!({"context": cid, "delta": 1}),
        )
        .await;
    let fwd_tree = client
        .call_ok("browsingContext.getTree", json!({"root": cid}))
        .await;
    assert_eq!(fwd_tree["contexts"][0]["url"], page2_url);

    let oob_err = client
        .call_err(
            "browsingContext.traverseHistory",
            json!({"context": cid, "delta": -99}),
        )
        .await;
    assert_eq!(oob_err, "no such history entry");

    // 9. session.end.
    client.call_ok("session.end", json!({})).await;
    client.close().await;
    fixture_server.abort();
    server.abort();
}

#[tokio::test]
async fn bidi_e2e_classic_websocket_url_handoff_and_input_actions() {
    let (app, addr, server) = spawn_bidi_server().await;
    let (fixture_addr, fixture_server) = spawn_fixture_http_server().await;
    let interactive_url = format!("http://{fixture_addr}/interactive");

    // 1. Classic POST /session requesting webSocketUrl upgrade.
    let (status, created) = http_json(
        &app,
        "POST",
        "/session",
        Some(&addr.to_string()),
        Some(json!({"capabilities": {"alwaysMatch": {"webSocketUrl": true}}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let sid = created["value"]["sessionId"]
        .as_str()
        .expect("classic sessionId")
        .to_string();
    let ws_url = created["value"]["capabilities"]["webSocketUrl"]
        .as_str()
        .expect("webSocketUrl capability")
        .to_string();
    assert!(ws_url.starts_with("ws://"), "{ws_url}");
    assert!(ws_url.ends_with(&format!("/session/{sid}")), "{ws_url}");

    // 2. Connect BiDi WS to that exact webSocketUrl and subscribe.
    let mut client = BidiTestClient::connect(&ws_url).await;
    client
        .call_ok(
            "session.subscribe",
            json!({"events": ["browsingContext", "log"]}),
        )
        .await;
    let tree = client.call_ok("browsingContext.getTree", json!({})).await;
    let cid = tree["contexts"][0]["context"]
        .as_str()
        .expect("context id")
        .to_string();

    // 3. Navigate via Classic HTTP POST /session/{sid}/url and observe BiDi load event.
    let nav_mark = client.event_mark();
    let (nav_status, _) = http_json(
        &app,
        "POST",
        &format!("/session/{sid}/url"),
        None,
        Some(json!({"url": interactive_url})),
    )
    .await;
    assert_eq!(nav_status, StatusCode::OK);
    client
        .wait_event_since(nav_mark, "browsingContext.load(interactive)", |e| {
            e["method"] == "browsingContext.load" && e["params"]["url"] == interactive_url
        })
        .await;

    // 4. Locate #btn and #inp via BiDi browsingContext.locateNodes.
    let btn_nodes = client
        .call_ok(
            "browsingContext.locateNodes",
            json!({"context": cid, "locator": {"type": "css", "value": "#btn"}}),
        )
        .await;
    let btn_sid = btn_nodes["nodes"][0]["sharedId"]
        .as_str()
        .expect("#btn sharedId")
        .to_string();

    let inp_nodes = client
        .call_ok(
            "browsingContext.locateNodes",
            json!({"context": cid, "locator": {"type": "css", "value": "#inp"}}),
        )
        .await;
    let inp_sid = inp_nodes["nodes"][0]["sharedId"]
        .as_str()
        .expect("#inp sharedId")
        .to_string();

    // 5. Perform synchronized pointer + keyboard actions via BiDi input.performActions.
    client
        .call_ok(
            "input.performActions",
            json!({
                "context": cid,
                "actions": [
                    {
                        "type": "pointer",
                        "id": "mouse",
                        "parameters": {"pointerType": "mouse"},
                        "actions": [
                            {"type": "pointerMove", "x": 0, "y": 0, "origin": {"type": "element", "element": {"sharedId": btn_sid}}},
                            {"type": "pointerDown", "button": 0},
                            {"type": "pointerUp", "button": 0},
                            {"type": "pointerMove", "x": 0, "y": 0, "origin": {"type": "element", "element": {"sharedId": inp_sid}}},
                            {"type": "pointerDown", "button": 0},
                            {"type": "pointerUp", "button": 0}
                        ]
                    },
                    {
                        "type": "key",
                        "id": "kbd",
                        "actions": [
                            {"type": "pause", "duration": 0},
                            {"type": "pause", "duration": 0},
                            {"type": "pause", "duration": 0},
                            {"type": "pause", "duration": 0},
                            {"type": "pause", "duration": 0},
                            {"type": "pause", "duration": 0},
                            {"type": "keyDown", "value": "a"},
                            {"type": "keyUp", "value": "a"},
                            {"type": "keyDown", "value": "b"},
                            {"type": "keyUp", "value": "b"},
                            {"type": "keyDown", "value": "\u{E007}"},
                            {"type": "keyUp", "value": "\u{E007}"}
                        ]
                    }
                ]
            }),
        )
        .await;
    client
        .call_ok("input.releaseActions", json!({"context": cid}))
        .await;

    // 6. Verify button click + typed text + keydown events via script.evaluate.
    let eval = client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "JSON.stringify({ clicks: window.__clicks, value: document.getElementById('inp').value, keys: window.__keys })",
                "target": {"context": cid},
                "awaitPromise": false
            }),
        )
        .await;
    let state: Value = serde_json::from_str(
        eval["result"]["value"]
            .as_str()
            .expect("JSON string from script.evaluate"),
    )
    .unwrap();
    assert_eq!(state["clicks"], 1, "button click did not land: {state}");
    assert_eq!(state["value"], "ab", "typed text did not land: {state}");
    assert_eq!(
        state["keys"],
        json!(["a", "b", "Enter"]),
        "keydown sequence mismatch: {state}"
    );

    // 7. Detaching BiDi WS must NOT destroy the Classic session.
    client.close().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (url_status, url_val) =
        http_json(&app, "GET", &format!("/session/{sid}/url"), None, None).await;
    assert_eq!(url_status, StatusCode::OK);
    assert_eq!(url_val["value"], interactive_url);

    // 8. Classic DELETE /session/{sid} destroys the session; subsequent GET fails with invalid session id.
    let (del_status, _) = http_json(&app, "DELETE", &format!("/session/{sid}"), None, None).await;
    assert_eq!(del_status, StatusCode::OK);

    let (dead_status, dead_val) =
        http_json(&app, "GET", &format!("/session/{sid}/url"), None, None).await;
    assert_eq!(dead_status, StatusCode::NOT_FOUND);
    assert_eq!(dead_val["value"]["error"], "invalid session id");

    fixture_server.abort();
    server.abort();
}

#[tokio::test]
async fn bidi_e2e_fast_lane_network_intercept_dialog_storage_and_security() {
    let (_app, addr, server) = spawn_bidi_server().await;
    let (fixture_addr, fixture_server) = spawn_fixture_http_server().await;
    let page1_url = format!("http://{fixture_addr}/page1");

    let mut client = BidiTestClient::connect(&format!("ws://{addr}/session")).await;
    client
        .call_ok(
            "session.new",
            json!({"capabilities": {"alwaysMatch": {"unhandledPromptBehavior": {"default": "ignore"}}}}),
        )
        .await;
    client
        .call_ok(
            "session.subscribe",
            json!({"events": ["network", "browsingContext"]}),
        )
        .await;
    let tree = client.call_ok("browsingContext.getTree", json!({})).await;
    let cid = tree["contexts"][0]["context"]
        .as_str()
        .expect("context id")
        .to_string();

    // Navigate to local HTTP page so relative fetch('/intercepted') resolves on http://127.0.0.1.
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": page1_url, "wait": "complete"}),
        )
        .await;

    // 1. Network intercept fast-lane (non-deadlock on the same WebSocket).
    let added = client
        .call_ok(
            "network.addIntercept",
            json!({
                "phases": ["beforeRequestSent"],
                "urlPatterns": [{"type": "pattern", "pathname": "/intercepted"}]
            }),
        )
        .await;
    let intercept_id = added["intercept"]
        .as_str()
        .expect("intercept id")
        .to_string();

    let net_mark = client.event_mark();
    let eval_fetch_id = client
        .send(
            "script.evaluate",
            json!({
                "expression": "fetch('/intercepted').then(r => r.text())",
                "target": {"context": cid},
                "awaitPromise": true
            }),
        )
        .await;

    let blocked = client
        .wait_event_since(net_mark, "blocked network.beforeRequestSent", |e| {
            e["method"] == "network.beforeRequestSent" && e["params"]["isBlocked"] == true
        })
        .await;
    let blocked_req_id = blocked["params"]["request"]["request"]
        .as_str()
        .expect("blocked request id")
        .to_string();

    client
        .call_ok(
            "network.provideResponse",
            json!({
                "request": blocked_req_id,
                "statusCode": 200,
                "headers": [
                    {"name": "content-type", "value": {"type": "string", "value": "text/plain"}}
                ],
                "body": {"type": "string", "value": "bidi-intercepted-ok"}
            }),
        )
        .await;

    let fetch_resp = client.wait_response(eval_fetch_id).await;
    assert_eq!(fetch_resp["type"], "success", "{fetch_resp}");
    assert_eq!(fetch_resp["result"]["type"], "success", "{fetch_resp}");
    assert_eq!(fetch_resp["result"]["result"]["type"], "string");
    assert_eq!(
        fetch_resp["result"]["result"]["value"],
        "bidi-intercepted-ok"
    );

    client
        .call_ok(
            "network.removeIntercept",
            json!({"intercept": intercept_id}),
        )
        .await;

    // 2. Dialog fast-lane (non-deadlock on the same WebSocket).
    let dlg_mark = client.event_mark();
    let eval_prompt_id = client
        .send(
            "script.evaluate",
            json!({
                "expression": "prompt('who?', 'default')",
                "target": {"context": cid},
                "awaitPromise": true
            }),
        )
        .await;

    let opened = client
        .wait_event_since(dlg_mark, "browsingContext.userPromptOpened", |e| {
            e["method"] == "browsingContext.userPromptOpened"
        })
        .await;
    assert_eq!(opened["params"]["type"], "prompt");
    assert_eq!(opened["params"]["message"], "who?");

    client
        .call_ok(
            "browsingContext.handleUserPrompt",
            json!({"context": cid, "accept": true, "userText": "diting-bidi"}),
        )
        .await;

    let closed = client
        .wait_event_since(dlg_mark, "browsingContext.userPromptClosed", |e| {
            e["method"] == "browsingContext.userPromptClosed"
        })
        .await;
    assert_eq!(closed["params"]["accepted"], true);
    assert_eq!(closed["params"]["userText"], "diting-bidi");

    let prompt_resp = client.wait_response(eval_prompt_id).await;
    assert_eq!(prompt_resp["type"], "success", "{prompt_resp}");
    assert_eq!(prompt_resp["result"]["type"], "success", "{prompt_resp}");
    assert_eq!(prompt_resp["result"]["result"]["type"], "string");
    assert_eq!(prompt_resp["result"]["result"]["value"], "diting-bidi");

    // 3. Multi-UserContext cookie isolation.
    let uc2_res = client.call_ok("browser.createUserContext", json!({})).await;
    let uc2 = uc2_res["userContext"]
        .as_str()
        .expect("new userContext id")
        .to_string();

    client
        .call_ok(
            "storage.setCookie",
            json!({
                "cookie": {
                    "name": "k",
                    "value": {"type": "string", "value": "v1"},
                    "domain": "example.test",
                    "path": "/"
                },
                "partition": {"type": "storageKey", "userContext": "default"}
            }),
        )
        .await;
    client
        .call_ok(
            "storage.setCookie",
            json!({
                "cookie": {
                    "name": "k",
                    "value": {"type": "string", "value": "v2"},
                    "domain": "example.test",
                    "path": "/"
                },
                "partition": {"type": "storageKey", "userContext": uc2}
            }),
        )
        .await;

    let def_cookies = client
        .call_ok(
            "storage.getCookies",
            json!({"partition": {"type": "storageKey", "userContext": "default"}}),
        )
        .await;
    let def_list = def_cookies["cookies"].as_array().unwrap();
    assert_eq!(def_list.len(), 1);
    assert_eq!(def_list[0]["name"], "k");
    assert_eq!(def_list[0]["value"]["value"], "v1");

    let uc2_cookies = client
        .call_ok(
            "storage.getCookies",
            json!({"partition": {"type": "storageKey", "userContext": uc2}}),
        )
        .await;
    let uc2_list = uc2_cookies["cookies"].as_array().unwrap();
    assert_eq!(uc2_list.len(), 1);
    assert_eq!(uc2_list[0]["name"], "k");
    assert_eq!(uc2_list[0]["value"]["value"], "v2");

    client
        .call_ok(
            "storage.deleteCookies",
            json!({
                "filter": {"name": "k"},
                "partition": {"type": "storageKey", "userContext": "default"}
            }),
        )
        .await;
    let def_after = client
        .call_ok(
            "storage.getCookies",
            json!({"partition": {"type": "storageKey", "userContext": "default"}}),
        )
        .await;
    assert!(def_after["cookies"].as_array().unwrap().is_empty());

    let uc2_still = client
        .call_ok(
            "storage.getCookies",
            json!({"partition": {"type": "storageKey", "userContext": uc2}}),
        )
        .await;
    assert_eq!(uc2_still["cookies"].as_array().unwrap().len(), 1);
    assert_eq!(uc2_still["cookies"][0]["value"]["value"], "v2");

    client
        .call_ok(
            "storage.deleteCookies",
            json!({
                "filter": {"name": "k"},
                "partition": {"type": "storageKey", "userContext": uc2}
            }),
        )
        .await;
    client
        .call_ok("browser.removeUserContext", json!({"userContext": uc2}))
        .await;

    // 4. Security & typed error codes.
    let file_err = client
        .call_err(
            "browsingContext.navigate",
            json!({"context": cid, "url": "file:///etc/passwd", "wait": "complete"}),
        )
        .await;
    assert_eq!(file_err, "unsupported operation");

    let frame_err = client
        .call_err(
            "browsingContext.activate",
            json!({"context": "nonexistent-ctx"}),
        )
        .await;
    assert_eq!(frame_err, "no such frame");

    let intercept_err = client
        .call_err(
            "network.removeIntercept",
            json!({"intercept": "nonexistent-intercept"}),
        )
        .await;
    assert_eq!(intercept_err, "no such intercept");

    let alert_err = client
        .call_err(
            "browsingContext.handleUserPrompt",
            json!({"context": cid, "accept": true}),
        )
        .await;
    assert_eq!(alert_err, "no such alert");

    // 5. session.end.
    client.call_ok("session.end", json!({})).await;
    client.close().await;
    fixture_server.abort();
    server.abort();
}
