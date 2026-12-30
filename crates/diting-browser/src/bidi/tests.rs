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

    async fn pump_for(&mut self, dur: Duration) {
        let deadline = Instant::now() + dur;
        while let Some(rem) = deadline.checked_duration_since(Instant::now()) {
            if rem.is_zero() {
                break;
            }
            match tokio::time::timeout(rem, self.ws.next()).await {
                Ok(Some(Ok(WsMsg::Text(text)))) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&text) {
                        if v.get("type").and_then(Value::as_str) == Some("event") {
                            self.events.push(v);
                        } else if let Some(id) = v.get("id").and_then(Value::as_u64) {
                            self.responses.insert(id, v);
                        }
                    }
                }
                Ok(Some(Ok(WsMsg::Ping(p)))) => {
                    let _ = self.ws.send(WsMsg::Pong(p)).await;
                }
                _ => break,
            }
        }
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
            if rem.is_zero() {
                panic!(
                    "timed out waiting for BiDi event ({label}); seen since {since}: {:?}",
                    &self.events[since..]
                );
            }
            match tokio::time::timeout(rem, self.ws.next()).await {
                Ok(Some(Ok(WsMsg::Text(text)))) => {
                    let v: Value =
                        serde_json::from_str(&text).expect("BiDi WS frame must be valid JSON");
                    if v.get("type").and_then(Value::as_str) == Some("event") {
                        self.events.push(v.clone());
                        if pred(&v) {
                            return v;
                        }
                    } else if let Some(id) = v.get("id").and_then(Value::as_u64) {
                        self.responses.insert(id, v);
                    }
                }
                Ok(Some(Ok(WsMsg::Ping(payload)))) => {
                    let _ = self.ws.send(WsMsg::Pong(payload)).await;
                }
                Ok(Some(Ok(WsMsg::Pong(_)))) => {}
                Ok(other) => {
                    panic!("unexpected BiDi WS frame while waiting for {label}: {other:?}")
                }
                Err(_) => panic!(
                    "timed out waiting for BiDi event ({label}); seen since {since}: {:?}",
                    &self.events[since..]
                ),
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

async fn spawn_nav_events_fixture_server() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    diting::diting_net::client::set_allow_private_network(true);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let port = addr.port();
    let app = Router::new()
        .route(
            "/empty",
            get(|| async { Html("<!doctype html><html><body>empty</body></html>") }),
        )
        .route(
            "/dest",
            get(|| async { Html("<!doctype html><html><body>dest</body></html>") }),
        )
        .route(
            "/beforeunload",
            get(|| async {
                Html(
                    "<!doctype html><html><body><script>\
                     window.addEventListener('beforeunload', (e) => { e.preventDefault(); e.returnValue = ''; });\
                     </script>bu</body></html>",
                )
            }),
        )
        .route(
            "/redir-script",
            get(move || async move {
                Html(format!(
                    "<!doctype html><html><body><script>window.location='http://127.0.0.1:{port}/dest';</script></body></html>"
                ))
            }),
        )
        .route(
            "/redir-meta",
            get(move || async move {
                Html(format!(
                    "<!doctype html><html><head><meta http-equiv=\"refresh\" content=\"0;url=http://127.0.0.1:{port}/dest\"></head><body></body></html>"
                ))
            }),
        )
        .route(
            "/slow",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(4)).await;
                Html("<!doctype html><html><body>slow</body></html>")
            }),
        )
        .route(
            "/csp-meta-iframe",
            get(move || async move {
                Html(format!(
                    "<!doctype html><html><head>\
                     <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'self'\" />\
                     </head><body><iframe src=\"http://localhost:{port}/dest\"></iframe></body></html>"
                ))
            }),
        )
        .route(
            "/xfo-deny",
            get(|| async {
                (
                    [("x-frame-options", "DENY")],
                    Html("<!doctype html><html><body>denied</body></html>"),
                )
            }),
        )
        .route(
            "/xfo-parent",
            get(move || async move {
                Html(format!(
                    "<!doctype html><html><body><iframe src=\"http://127.0.0.1:{port}/xfo-deny\"></iframe></body></html>"
                ))
            }),
        )
        .route(
            "/coep-parent",
            get(move || async move {
                (
                    [("cross-origin-embedder-policy", "require-corp")],
                    Html(format!(
                        "<!doctype html><html><body><iframe src=\"http://localhost:{port}/dest\"></iframe></body></html>"
                    )),
                )
            }),
        )
        .route(
            "/with-iframe",
            get(move || async move {
                Html(format!(
                    "<!doctype html><html><body><iframe src=\"http://127.0.0.1:{port}/dest\"></iframe></body></html>"
                ))
            }),
        )
        .route(
            "/dl-attach",
            get(|| async {
                (
                    [
                        ("content-type", "text/plain"),
                        ("content-disposition", "attachment; filename=other.txt"),
                    ],
                    "hello-download",
                )
            }),
        )
        .route(
            "/dl-blank-page",
            get(move || async move {
                Html(format!(
                    "<!doctype html><html><body>\
                     <a id=\"lnk\" target=\"_blank\" href=\"http://127.0.0.1:{port}/dl-attach\">dl</a>\
                     </body></html>"
                ))
            }),
        );
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, task)
}

#[tokio::test]
async fn bidi_e2e_navigation_events_history_blocking_and_downloads() {
    let (_app, addr, server) = spawn_bidi_server().await;
    let (faddr, fserver) = spawn_nav_events_fixture_server().await;
    let base = format!("http://{faddr}");
    let alt_base = format!("http://localhost:{}", faddr.port());

    let mut client = BidiTestClient::connect(&format!("ws://{addr}/session")).await;
    client
        .call_ok(
            "session.new",
            json!({"capabilities": {"alwaysMatch": {"unhandledPromptBehavior": {"beforeUnload": "ignore"}}}}),
        )
        .await;
    client
        .call_ok("session.subscribe", json!({"events": ["browsingContext"]}))
        .await;
    let tree = client.call_ok("browsingContext.getTree", json!({})).await;
    let cid = tree["contexts"][0]["context"]
        .as_str()
        .expect("context id")
        .to_string();

    // 1. beforeunload prompt: navigationStarted BEFORE userPromptOpened, dismiss -> navigationFailed, accept -> ok, close -> no deadlock.
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/beforeunload"), "wait": "complete"}),
        )
        .await;
    client
        .call_ok(
            "script.evaluate",
            json!({"expression": "1", "target": {"context": cid}, "awaitPromise": false, "userActivation": true}),
        )
        .await;
    let m1 = client.event_mark();
    let nav_dismiss_id = client
        .send(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/dest"), "wait": "none"}),
        )
        .await;
    let started_bu = client
        .wait_event_since(m1, "beforeunload navigationStarted", |e| {
            e["method"] == "browsingContext.navigationStarted" && e["params"]["context"] == cid
        })
        .await;
    let prompt_bu = client
        .wait_event_since(m1, "beforeunload userPromptOpened", |e| {
            e["method"] == "browsingContext.userPromptOpened"
                && e["params"]["type"] == "beforeunload"
        })
        .await;
    assert_eq!(prompt_bu["params"]["handler"], "ignore");
    client
        .call_ok(
            "browsingContext.handleUserPrompt",
            json!({"context": cid, "accept": false}),
        )
        .await;
    let failed_bu = client
        .wait_event_since(m1, "beforeunload navigationFailed", |e| {
            e["method"] == "browsingContext.navigationFailed"
                && e["params"]["navigation"] == started_bu["params"]["navigation"]
        })
        .await;
    assert_eq!(failed_bu["params"]["url"], format!("{base}/dest"));
    let _ = client.wait_response(nav_dismiss_id).await;

    // Closing a tab with an open beforeunload prompt must not deadlock on Context lane.
    let tab2 = client
        .call_ok("browsingContext.create", json!({"type": "tab"}))
        .await;
    let cid2 = tab2["context"].as_str().unwrap().to_string();
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid2, "url": format!("{base}/beforeunload"), "wait": "complete"}),
        )
        .await;
    client
        .call_ok(
            "script.evaluate",
            json!({"expression": "1", "target": {"context": cid2}, "awaitPromise": false, "userActivation": true}),
        )
        .await;
    let m_close = client.event_mark();
    let _nav_hang_id = client
        .send(
            "browsingContext.navigate",
            json!({"context": cid2, "url": format!("{base}/dest"), "wait": "none"}),
        )
        .await;
    client
        .wait_event_since(m_close, "tab2 beforeunload opened", |e| {
            e["method"] == "browsingContext.userPromptOpened" && e["params"]["context"] == cid2
        })
        .await;
    client
        .call_ok("browsingContext.close", json!({"context": cid2}))
        .await;

    // Accept beforeunload on cid so we can proceed cleanly.
    let m1b = client.event_mark();
    let nav_acc_id = client
        .send(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/empty"), "wait": "complete"}),
        )
        .await;
    let started_acc = client
        .wait_event_since(m1b, "accept navigationStarted", |e| {
            e["method"] == "browsingContext.navigationStarted" && e["params"]["context"] == cid
        })
        .await;
    client
        .wait_event_since(m1b, "accept userPromptOpened", |e| {
            e["method"] == "browsingContext.userPromptOpened" && e["params"]["context"] == cid
        })
        .await;
    client
        .call_ok(
            "browsingContext.handleUserPrompt",
            json!({"context": cid, "accept": true}),
        )
        .await;
    let acc_resp = client.wait_response(nav_acc_id).await;
    assert_eq!(acc_resp["type"], "success", "{acc_resp}");
    assert_eq!(
        acc_resp["result"]["navigation"],
        started_acc["params"]["navigation"]
    );

    // 2. Client-side redirect chain (script + meta http-equiv): 2 navigationStarted + navigationAborted.
    let m2 = client.event_mark();
    let r_script = client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/redir-script"), "wait": "none"}),
        )
        .await;
    client
        .wait_event_since(m2, "script redirect hop2 navigationStarted", |e| {
            e["method"] == "browsingContext.navigationStarted"
                && e["params"]["url"] == format!("{base}/dest")
        })
        .await;
    let aborted = client
        .wait_event_since(m2, "script redirect hop1 navigationAborted", |e| {
            e["method"] == "browsingContext.navigationAborted"
                && e["params"]["navigation"] == r_script["navigation"]
        })
        .await;
    assert_eq!(aborted["params"]["url"], format!("{base}/redir-script"));

    let m2b = client.event_mark();
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/redir-meta"), "wait": "complete"}),
        )
        .await;
    client
        .wait_event_since(m2b, "meta redirect hop1", |e| {
            e["method"] == "browsingContext.navigationStarted"
                && e["params"]["url"] == format!("{base}/redir-meta")
        })
        .await;
    client
        .wait_event_since(m2b, "meta redirect hop2", |e| {
            e["method"] == "browsingContext.navigationStarted"
                && e["params"]["url"] == format!("{base}/dest")
        })
        .await;

    // 3. Preempted slow navigation (test_with_new_navigation).
    let m3 = client.event_mark();
    let slow_nav = client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/slow"), "wait": "none"}),
        )
        .await;
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/empty"), "wait": "none"}),
        )
        .await;
    let preempted = client
        .wait_event_since(m3, "preempted slow navigationFailed", |e| {
            e["method"] == "browsingContext.navigationFailed"
                && e["params"]["navigation"] == slow_nav["navigation"]
        })
        .await;
    assert_eq!(preempted["params"]["url"], format!("{base}/slow"));

    // 4. Blocked iframes: CSP meta, X-Frame-Options DENY, COEP require-corp.
    for (path, expected_iframe_url) in [
        ("/csp-meta-iframe", format!("{alt_base}/dest")),
        ("/xfo-parent", format!("{base}/xfo-deny")),
        ("/coep-parent", format!("{alt_base}/dest")),
    ] {
        let mf = client.event_mark();
        client
            .call_ok(
                "browsingContext.navigate",
                json!({"context": cid, "url": format!("{base}{path}"), "wait": "complete"}),
            )
            .await;
        let failed = client
            .wait_event_since(mf, &format!("blocked iframe {path}"), |e| {
                e["method"] == "browsingContext.navigationFailed"
                    && e["params"]["url"] == expected_iframe_url
            })
            .await;
        let started = client
            .wait_event_since(mf, &format!("blocked iframe started {path}"), |e| {
                e["method"] == "browsingContext.navigationStarted"
                    && e["params"]["navigation"] == failed["params"]["navigation"]
            })
            .await;
        assert_eq!(started["params"]["context"], failed["params"]["context"]);
        assert_ne!(failed["params"]["context"], cid);
    }

    // 5. test_close_iframe: navigate(iframe, /slow, wait="none") then reload(top, wait="none").
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/with-iframe"), "wait": "complete"}),
        )
        .await;
    let t_ifr = client
        .call_ok("browsingContext.getTree", json!({"root": cid}))
        .await;
    let ifid = t_ifr["contexts"][0]["children"][0]["context"]
        .as_str()
        .expect("iframe context")
        .to_string();
    let m5 = client.event_mark();
    let if_slow = client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": ifid, "url": format!("{base}/slow"), "wait": "none"}),
        )
        .await;
    client
        .call_ok(
            "browsingContext.reload",
            json!({"context": cid, "wait": "none"}),
        )
        .await;
    let if_fail = client
        .wait_event_since(m5, "iframe reload navigationFailed", |e| {
            e["method"] == "browsingContext.navigationFailed"
                && e["params"]["context"] == ifid
                && e["params"]["navigation"] == if_slow["navigation"]
        })
        .await;
    assert_eq!(if_fail["params"]["url"], format!("{base}/slow"));

    // 6. historyUpdated (pushState/replaceState/back/forward + document.open in iframe).
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/empty"), "wait": "complete"}),
        )
        .await;
    let m6 = client.event_mark();
    client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "history.pushState(null, null, '#foo'); history.pushState(null, null, '#foo'); history.replaceState({}, null);",
                "target": {"context": cid},
                "awaitPromise": false
            }),
        )
        .await;
    client.pump_for(Duration::from_millis(60)).await;
    let hist_evs: Vec<&Value> = client.events[m6..]
        .iter()
        .filter(|e| e["method"] == "browsingContext.historyUpdated")
        .collect();
    let frag_evs: Vec<&Value> = client.events[m6..]
        .iter()
        .filter(|e| e["method"] == "browsingContext.fragmentNavigated")
        .collect();
    assert_eq!(hist_evs.len(), 3, "expected 3 historyUpdated: {hist_evs:?}");
    assert!(
        frag_evs.is_empty(),
        "expected 0 fragmentNavigated on pushState/replaceState: {frag_evs:?}"
    );

    // history.pushState x2 + back + forward -> 4 historyUpdated, 0 fragmentNavigated.
    let m6_bf = client.event_mark();
    client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "history.pushState({}, '', 't1.html'); history.pushState({}, '', 't2.html');",
                "target": {"context": cid},
                "awaitPromise": false
            }),
        )
        .await;
    client.pump_for(Duration::from_millis(40)).await;
    let bf_h1: Vec<&Value> = client.events[m6_bf..]
        .iter()
        .filter(|e| e["method"] == "browsingContext.historyUpdated")
        .collect();
    assert_eq!(
        bf_h1.len(),
        2,
        "expected 2 historyUpdated for pushState x2: {bf_h1:?}"
    );
    let m6_back = client.event_mark();
    client
        .call_ok(
            "script.evaluate",
            json!({"expression": "history.back();", "target": {"context": cid}, "awaitPromise": false}),
        )
        .await;
    client
        .wait_event_since(m6_back, "history.back historyUpdated", |e| {
            e["method"] == "browsingContext.historyUpdated"
                && e["params"]["url"] == format!("{base}/t1.html")
        })
        .await;
    let m6_fwd = client.event_mark();
    client
        .call_ok(
            "script.evaluate",
            json!({"expression": "history.forward();", "target": {"context": cid}, "awaitPromise": false}),
        )
        .await;
    client
        .wait_event_since(m6_fwd, "history.forward historyUpdated", |e| {
            e["method"] == "browsingContext.historyUpdated"
                && e["params"]["url"] == format!("{base}/t2.html")
        })
        .await;
    client.pump_for(Duration::from_millis(60)).await;
    let bf_h_all: Vec<&Value> = client.events[m6_bf..]
        .iter()
        .filter(|e| e["method"] == "browsingContext.historyUpdated")
        .collect();
    let bf_f_all: Vec<&Value> = client.events[m6_bf..]
        .iter()
        .filter(|e| e["method"] == "browsingContext.fragmentNavigated")
        .collect();
    assert_eq!(
        bf_h_all.len(),
        4,
        "expected 4 historyUpdated across push/back/forward: {bf_h_all:?}"
    );
    assert!(
        bf_f_all.is_empty(),
        "expected 0 fragmentNavigated: {bf_f_all:?}"
    );

    // document.open in dynamically created iframe.
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/empty"), "wait": "complete"}),
        )
        .await;
    let m6b = client.event_mark();
    client
        .call_ok(
            "script.callFunction",
            json!({
                "functionDeclaration": "() => { const f = document.createElement('iframe'); document.body.append(f); f.contentDocument.open(); return new Promise(r => { window.onhashchange = () => { f.contentDocument.open(); r(); }; window.location.hash = 'heya'; }); }",
                "target": {"context": cid},
                "awaitPromise": true
            }),
        )
        .await;
    let created_if = client
        .wait_event_since(m6b, "dynamic iframe contextCreated", |e| {
            e["method"] == "browsingContext.contextCreated" && e["params"]["parent"] == cid
        })
        .await;
    let dyn_ifid = created_if["params"]["context"]
        .as_str()
        .unwrap()
        .to_string();
    client.pump_for(Duration::from_millis(60)).await;
    let all_open_hists: Vec<&Value> = client.events[m6b..]
        .iter()
        .filter(|e| e["method"] == "browsingContext.historyUpdated")
        .collect();
    let hash_frags: Vec<&Value> = client.events[m6b..]
        .iter()
        .filter(|e| {
            e["method"] == "browsingContext.fragmentNavigated" && e["params"]["context"] == cid
        })
        .collect();
    assert_eq!(
        all_open_hists.len(),
        2,
        "expected exactly 2 historyUpdated (iframe only, no spurious top): {:?}",
        &client.events[m6b..]
    );
    assert_eq!(all_open_hists[0]["params"]["context"], dyn_ifid);
    assert_eq!(all_open_hists[0]["params"]["url"], format!("{base}/empty"));
    assert_eq!(all_open_hists[1]["params"]["context"], dyn_ifid);
    assert_eq!(all_open_hists[1]["params"]["url"], format!("{base}/empty"));
    assert_eq!(
        hash_frags.len(),
        1,
        "expected 1 fragmentNavigated: {hash_frags:?}"
    );
    assert_eq!(hash_frags[0]["params"]["url"], format!("{base}/empty#heya"));

    // 7a. download_will_begin: target="_blank" Content-Disposition: attachment.
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/dl-blank-page"), "wait": "complete"}),
        )
        .await;
    let m7a = client.event_mark();
    client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "document.getElementById('lnk').click()",
                "target": {"context": cid},
                "awaitPromise": true,
                "userActivation": true
            }),
        )
        .await;
    let dl_begin = client
        .wait_event_since(m7a, "blank downloadWillBegin", |e| {
            e["method"] == "browsingContext.downloadWillBegin" && e["params"]["context"] == cid
        })
        .await;
    let dl_nav = client
        .wait_event_since(m7a, "blank download navigationStarted", |e| {
            e["method"] == "browsingContext.navigationStarted"
                && e["params"]["context"] == cid
                && e["params"]["navigation"] == dl_begin["params"]["navigation"]
        })
        .await;
    assert_eq!(dl_begin["params"]["suggestedFilename"], "other.txt");
    assert_eq!(dl_nav["params"]["url"], format!("{base}/dl-attach"));
    client
        .wait_event_since(m7a, "blank downloadEnd", |e| {
            e["method"] == "browsingContext.downloadEnd"
                && e["params"]["download"] == dl_begin["params"]["download"]
        })
        .await;

    // 7b. download_will_begin: iframe.src = Content-Disposition: attachment.
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/with-iframe"), "wait": "complete"}),
        )
        .await;
    let t_dl_if = client
        .call_ok("browsingContext.getTree", json!({"root": cid}))
        .await;
    let dl_ifid = t_dl_if["contexts"][0]["children"][0]["context"]
        .as_str()
        .unwrap()
        .to_string();
    let m7b = client.event_mark();
    client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": format!("document.querySelector('iframe').src = '{base}/dl-attach';"),
                "target": {"context": cid},
                "awaitPromise": false
            }),
        )
        .await;
    let if_dl_nav = client
        .wait_event_since(m7b, "iframe download navigationStarted", |e| {
            e["method"] == "browsingContext.navigationStarted" && e["params"]["context"] == dl_ifid
        })
        .await;
    let if_dl_begin = client
        .wait_event_since(m7b, "iframe downloadWillBegin", |e| {
            e["method"] == "browsingContext.downloadWillBegin" && e["params"]["context"] == dl_ifid
        })
        .await;
    assert_eq!(if_dl_begin["params"]["suggestedFilename"], "other.txt");
    assert_eq!(
        if_dl_begin["params"]["navigation"],
        if_dl_nav["params"]["navigation"]
    );
    assert_eq!(if_dl_begin["params"]["url"], format!("{base}/dl-attach"));
    client
        .wait_event_since(m7b, "iframe downloadEnd", |e| {
            e["method"] == "browsingContext.downloadEnd"
                && e["params"]["download"] == if_dl_begin["params"]["download"]
        })
        .await;

    // 8. window.open with URL emits navigationStarted; about:blank?test does NOT.
    let m8 = client.event_mark();
    client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": format!("window.open('{base}/dest');"),
                "target": {"context": cid},
                "awaitPromise": false
            }),
        )
        .await;
    let pop_nav = client
        .wait_event_since(m8, "window.open URL navigationStarted", |e| {
            e["method"] == "browsingContext.navigationStarted"
                && e["params"]["url"] == format!("{base}/dest")
        })
        .await;
    assert_ne!(pop_nav["params"]["context"], cid);

    let m8b = client.event_mark();
    client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "window.open('about:blank?test');",
                "target": {"context": cid},
                "awaitPromise": false
            }),
        )
        .await;
    client.pump_for(Duration::from_millis(80)).await;
    let blank_pop_navs: Vec<&Value> = client.events[m8b..]
        .iter()
        .filter(|e| e["method"] == "browsingContext.navigationStarted")
        .collect();
    assert!(
        blank_pop_navs.is_empty(),
        "window.open('about:blank?test') must not emit navigationStarted: {blank_pop_navs:?}"
    );

    client.call_ok("session.end", json!({})).await;
    client.close().await;
    fserver.abort();
    server.abort();
}

#[tokio::test]
async fn bidi_wave3_classic_window_sync_and_context_created_planned_nav() {
    diting::diting_net::client::set_allow_private_network(true);
    let fixture_app = Router::new()
        .route(
            "/blank-src",
            get(|| async { Html("<!doctype html><body><iframe src=''></iframe></body>") }),
        )
        .route(
            "/js-src",
            get(|| async {
                Html("<!doctype html><body><iframe src='javascript:void(0)'></iframe></body>")
            }),
        )
        .route(
            "/obj-blank",
            get(|| async {
                Html("<!doctype html><body><object type='text/html' data='about:blank'></object></body>")
            }),
        )
        .route(
            "/self-embed",
            get(|| async { Html("<!doctype html><body><div>foo</div></body>") }),
        );
    let flistener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let faddr = flistener.local_addr().unwrap();
    let fserver = tokio::spawn(async move {
        let _ = axum::serve(flistener, fixture_app).await;
    });
    let base = format!("http://{faddr}");

    let (app, addr, server) = spawn_bidi_server().await;
    let host = addr.to_string();
    let (st, created) = http_json(
        &app,
        "POST",
        "/session",
        Some(&host),
        Some(json!({ "capabilities": { "alwaysMatch": { "webSocketUrl": true } } })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let sid = created["value"]["sessionId"].as_str().unwrap().to_string();
    let ws_url = created["value"]["capabilities"]["webSocketUrl"]
        .as_str()
        .unwrap()
        .to_string();
    let mut client = BidiTestClient::connect(&ws_url).await;

    let tree0 = client.call_ok("browsingContext.getTree", json!({})).await;
    let top_cid = tree0["contexts"][0]["context"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. BiDi browsingContext.create must sync into Classic window/handles so
    // WPT `_restore_windows` closes leaked tabs.
    let tab2 = client
        .call_ok("browsingContext.create", json!({"type": "tab"}))
        .await;
    let tab2_id = tab2["context"].as_str().unwrap().to_string();
    let (hst, handles) = http_json(
        &app,
        "GET",
        &format!("/session/{sid}/window/handles"),
        Some(&host),
        None,
    )
    .await;
    assert_eq!(hst, StatusCode::OK);
    let hlist: Vec<&str> = handles["value"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        hlist.contains(&top_cid.as_str()) && hlist.contains(&tab2_id.as_str()),
        "Classic handles must contain BiDi-created tab: {hlist:?}"
    );

    // Switching to tab2 and closing it via Classic DELETE /window removes it from BiDi too.
    let (sst, _) = http_json(
        &app,
        "POST",
        &format!("/session/{sid}/window"),
        Some(&host),
        Some(json!({"handle": tab2_id})),
    )
    .await;
    assert_eq!(sst, StatusCode::OK);
    let (dst, _) = http_json(
        &app,
        "DELETE",
        &format!("/session/{sid}/window"),
        Some(&host),
        None,
    )
    .await;
    assert_eq!(dst, StatusCode::OK);
    let tree1 = client.call_ok("browsingContext.getTree", json!({})).await;
    assert_eq!(tree1["contexts"].as_array().unwrap().len(), 1);

    // 2. hasPlannedNavigation for <iframe src="">, javascript:, <object data="about:blank">.
    client
        .call_ok(
            "session.subscribe",
            json!({"events": ["browsingContext.contextCreated"]}),
        )
        .await;

    for (path, expect_planned) in [
        ("/blank-src", false),
        ("/js-src", true),
        ("/obj-blank", false),
    ] {
        let mark = client.event_mark();
        client
            .call_ok(
                "browsingContext.navigate",
                json!({"context": top_cid, "url": format!("{base}{path}"), "wait": "complete"}),
            )
            .await;
        let ev = client
            .wait_event_since(mark, &format!("contextCreated for {path}"), |e| {
                e["method"] == "browsingContext.contextCreated" && e["params"]["parent"] == top_cid
            })
            .await;
        assert_eq!(
            ev["params"]["hasPlannedNavigation"], expect_planned,
            "path={path} ev={ev}"
        );
    }

    // 3. Ancestor URL recursion check: top -> frame(same url) -> grandchild(same url) => false.
    let self_url = format!("{base}/self-embed");
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": top_cid, "url": self_url, "wait": "complete"}),
        )
        .await;
    client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "document.body.appendChild(document.createElement('iframe')); undefined;",
                "target": {"context": top_cid},
                "awaitPromise": false
            }),
        )
        .await;
    let tree_self = client
        .call_ok("browsingContext.getTree", json!({"root": top_cid}))
        .await;
    let child_id = tree_self["contexts"][0]["children"][0]["context"]
        .as_str()
        .unwrap()
        .to_string();
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": child_id, "url": self_url, "wait": "complete"}),
        )
        .await;
    let mark_anc = client.event_mark();
    client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "const f = document.createElement('iframe'); f.src = location.href + '#loop'; document.body.appendChild(f); undefined;",
                "target": {"context": child_id},
                "awaitPromise": false
            }),
        )
        .await;
    let anc_ev = client
        .wait_event_since(mark_anc, "ancestor-blocked iframe contextCreated", |e| {
            e["method"] == "browsingContext.contextCreated" && e["params"]["parent"] == child_id
        })
        .await;
    assert_eq!(anc_ev["params"]["hasPlannedNavigation"], false, "{anc_ev}");

    let _ = http_json(
        &app,
        "DELETE",
        &format!("/session/{sid}"),
        Some(&host),
        None,
    )
    .await;
    client.close().await;
    fserver.abort();
    server.abort();
}

#[tokio::test]
async fn bidi_wave3_navigate_iframe_settle_beforeunload_and_same_url_replace() {
    diting::diting_net::client::set_allow_private_network(true);
    let fixture_app = Router::new()
        .route(
            "/host",
            get(|| async {
                Html("<!doctype html><body><iframe src='/slow-child'></iframe></body>")
            }),
        )
        .route(
            "/slow-child",
            get(|| async {
                tokio::time::sleep(Duration::from_millis(120)).await;
                Html("<!doctype html><body><p>Child Ready</p></body>")
            }),
        )
        .route(
            "/bu-host",
            get(|| async { Html("<!doctype html><body><iframe src='/bu-child'></iframe></body>") }),
        )
        .route(
            "/bu-child",
            get(|| async {
                Html(
                    r#"<!doctype html><body><button id="act">Click</button>
                    <script>
                      window.addEventListener('beforeunload', function(e) { e.preventDefault(); });
                    </script></body>"#,
                )
            }),
        )
        .route(
            "/dest",
            get(|| async { Html("<!doctype html><body><h1>Landed</h1></body>") }),
        );
    let flistener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let faddr = flistener.local_addr().unwrap();
    let fserver = tokio::spawn(async move {
        let _ = axum::serve(flistener, fixture_app).await;
    });
    let base = format!("http://{faddr}");

    let (_app, addr, server) = spawn_bidi_server().await;
    let mut client = BidiTestClient::connect(&format!("ws://{addr}/session")).await;
    client
        .call_ok(
            "session.new",
            json!({
                "capabilities": {
                    "alwaysMatch": {
                        "unhandledPromptBehavior": { "beforeUnload": "ignore" }
                    }
                }
            }),
        )
        .await;
    let tree = client.call_ok("browsingContext.getTree", json!({})).await;
    let cid = tree["contexts"][0]["context"].as_str().unwrap().to_string();
    client
        .call_ok(
            "session.subscribe",
            json!({"events": ["browsingContext.load", "browsingContext.userPromptOpened"]}),
        )
        .await;

    // 1. wait="complete" with async iframe settles quickly (no 30s barrier hang).
    let t0 = Instant::now();
    let mark = client.event_mark();
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/host"), "wait": "complete"}),
        )
        .await;
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "iframe wait=complete should settle promptly, took {:?}",
        t0.elapsed()
    );
    client
        .wait_event_since(mark, "deferred top browsingContext.load", |e| {
            e["method"] == "browsingContext.load" && e["params"]["context"] == cid
        })
        .await;
    let tree_after = client
        .call_ok("browsingContext.getTree", json!({"root": cid}))
        .await;
    assert_eq!(
        tree_after["contexts"][0]["children"][0]["url"],
        format!("{base}/slow-child")
    );

    // 2. Navigating to the exact same URL replaces the current history entry.
    let len_before = client
        .call_ok(
            "script.evaluate",
            json!({"expression": "history.length", "target": {"context": cid}, "awaitPromise": false}),
        )
        .await["result"]["value"]
        .as_u64()
        .unwrap();
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/host"), "wait": "complete"}),
        )
        .await;
    let len_after = client
        .call_ok(
            "script.evaluate",
            json!({"expression": "history.length", "target": {"context": cid}, "awaitPromise": false}),
        )
        .await["result"]["value"]
        .as_u64()
        .unwrap();
    assert_eq!(
        len_after, len_before,
        "same-URL navigate must replace history"
    );

    // 3. beforeunload in child iframe pauses both child nav and top-level nav.
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/bu-host"), "wait": "complete"}),
        )
        .await;
    let bu_tree = client
        .call_ok("browsingContext.getTree", json!({"root": cid}))
        .await;
    let fid = bu_tree["contexts"][0]["children"][0]["context"]
        .as_str()
        .unwrap()
        .to_string();
    client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "document.getElementById('act').click(); true;",
                "target": {"context": fid},
                "awaitPromise": false,
                "userActivation": true
            }),
        )
        .await;

    // 3a. Dismissing beforeunload cancels child navigation.
    let m_bu1 = client.event_mark();
    let nav_child_id = client
        .send(
            "browsingContext.navigate",
            json!({"context": fid, "url": format!("{base}/dest"), "wait": "complete"}),
        )
        .await;
    let opened1 = client
        .wait_event_since(m_bu1, "child beforeunload prompt", |e| {
            e["method"] == "browsingContext.userPromptOpened"
        })
        .await;
    assert_eq!(opened1["params"]["context"], cid);
    assert_eq!(opened1["params"]["type"], "beforeunload");
    client
        .call_ok(
            "browsingContext.handleUserPrompt",
            json!({"context": cid, "accept": false}),
        )
        .await;
    let nav_child_resp = client.wait_response(nav_child_id).await;
    assert_eq!(nav_child_resp["type"], "error");
    assert_eq!(nav_child_resp["error"], "unknown error");

    // 3b. Accepting beforeunload allows top-level navigation to complete.
    let m_bu2 = client.event_mark();
    let nav_top_id = client
        .send(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/dest"), "wait": "complete"}),
        )
        .await;
    let opened2 = client
        .wait_event_since(m_bu2, "top nav child beforeunload prompt", |e| {
            e["method"] == "browsingContext.userPromptOpened"
        })
        .await;
    assert_eq!(opened2["params"]["context"], cid);
    client
        .call_ok(
            "browsingContext.handleUserPrompt",
            json!({"context": cid, "accept": true}),
        )
        .await;
    let nav_top_resp = client.wait_response(nav_top_id).await;
    assert_eq!(nav_top_resp["type"], "success", "{nav_top_resp}");

    client.call_ok("session.end", json!({})).await;
    client.close().await;
    fserver.abort();
    server.abort();
}

#[cfg(all(feature = "screenshot", feature = "authoring"))]
#[tokio::test]
async fn bidi_wave3_print_options_breaks_subsetting_and_child_frame() {
    diting::diting_net::client::set_allow_private_network(true);
    let fixture_app = Router::new()
        .route(
            "/ranges",
            get(|| async {
                Html(
                    "<!doctype html><style>div{page-break-after:always;}</style>\
                     <div>Page 1</div><div>Page 2</div><div>Page 3</div><div>Page 4</div>\
                     <div>Page 5</div><div>Page 6</div><div>Page 7</div><div>Page 8</div>\
                     <div>Page 9</div><div>Page 10</div>",
                )
            }),
        )
        .route(
            "/shrink",
            get(|| async {
                Html(
                    "<!doctype html><style>div{width:1200px;height:400px;}</style>\
                     <div>Block 1</div><div>Block 2</div><div>Block 3</div><div>Block 4</div>",
                )
            }),
        )
        .route(
            "/bg",
            get(|| async { Html("<!doctype html><style>:root{background-color:black;}</style>") }),
        )
        .route(
            "/with-iframe",
            get(|| async {
                Html("<!doctype html><body>Test<br/><iframe src='/sub'></iframe></body>")
            }),
        )
        .route(
            "/sub",
            get(|| async { Html("<!doctype html><body>Iframe</body>") }),
        );
    let flistener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let faddr = flistener.local_addr().unwrap();
    let fserver = tokio::spawn(async move {
        let _ = axum::serve(flistener, fixture_app).await;
    });
    let base = format!("http://{faddr}");

    let (_app, addr, server) = spawn_bidi_server().await;
    let mut client = BidiTestClient::connect(&format!("ws://{addr}/session")).await;
    client
        .call_ok("session.new", json!({"capabilities": {}}))
        .await;
    let tree = client.call_ok("browsingContext.getTree", json!({})).await;
    let cid = tree["contexts"][0]["context"].as_str().unwrap().to_string();

    // 1. pageRanges sorted + page-break-after + compact subsetted TTF.
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/ranges"), "wait": "complete"}),
        )
        .await;
    let res_ranges = client
        .call_ok(
            "browsingContext.print",
            json!({"context": cid, "pageRanges": ["-2", "9-", "7"]}),
        )
        .await;
    let b64_ranges = res_ranges["data"].as_str().unwrap();
    assert!(
        b64_ranges.len() < 400_000,
        "subsetted PDF base64 should stay compact (got {} B)",
        b64_ranges.len()
    );
    let pdf_ranges = STANDARD.decode(b64_ranges).unwrap();
    let pdf_ranges_s = String::from_utf8_lossy(&pdf_ranges);
    assert!(pdf_ranges_s.starts_with("%PDF-1.4\n"));
    assert!(
        pdf_ranges_s.contains("/Count 5"),
        "expected 5 selected pages for ['-2','9-','7']"
    );

    // 2. shrinkToFit true (1 page) vs false (2 pages).
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/shrink"), "wait": "complete"}),
        )
        .await;
    let pdf_fit = STANDARD
        .decode(
            client
                .call_ok(
                    "browsingContext.print",
                    json!({"context": cid, "shrinkToFit": true}),
                )
                .await["data"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
    assert!(
        String::from_utf8_lossy(&pdf_fit).contains("/Count 1"),
        "shrinkToFit=true should fit 4x(1200x400) blocks on 1 page"
    );
    let pdf_nofit = STANDARD
        .decode(
            client
                .call_ok(
                    "browsingContext.print",
                    json!({"context": cid, "shrinkToFit": false}),
                )
                .await["data"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
    assert!(
        String::from_utf8_lossy(&pdf_nofit).contains("/Count 2"),
        "shrinkToFit=false should paginate 4x(1200x400) blocks across 2 pages"
    );

    // 3. background=false vs background=true on 1pt x 1pt black root.
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/bg"), "wait": "complete"}),
        )
        .await;
    let pt1_cm = 2.54 / 72.0;
    let p_nobg = client
        .call_ok(
            "browsingContext.print",
            json!({
                "context": cid,
                "background": false,
                "margin": {"top": 0, "bottom": 0, "left": 0, "right": 0},
                "page": {"width": pt1_cm, "height": pt1_cm}
            }),
        )
        .await["data"]
        .as_str()
        .unwrap()
        .to_string();
    let p_bg = client
        .call_ok(
            "browsingContext.print",
            json!({
                "context": cid,
                "background": true,
                "margin": {"top": 0, "bottom": 0, "left": 0, "right": 0},
                "page": {"width": pt1_cm, "height": pt1_cm}
            }),
        )
        .await["data"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(
        p_nobg, p_bg,
        "background=true must differ from background=false"
    );

    // 4. Whole-page iframe print + direct child-frame print.
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/with-iframe"), "wait": "complete"}),
        )
        .await;
    let whole_pdf = STANDARD
        .decode(
            client
                .call_ok("browsingContext.print", json!({"context": cid}))
                .await["data"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
    assert!(whole_pdf.starts_with(b"%PDF-1.4\n"));
    let ft = client
        .call_ok("browsingContext.getTree", json!({"root": cid}))
        .await;
    let fid = ft["contexts"][0]["children"][0]["context"]
        .as_str()
        .unwrap()
        .to_string();
    let child_pdf = STANDARD
        .decode(
            client
                .call_ok("browsingContext.print", json!({"context": fid}))
                .await["data"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
    assert!(child_pdf.starts_with(b"%PDF-1.4\n"));
    assert!(
        String::from_utf8_lossy(&child_pdf).contains("beginbfchar"),
        "child-frame PDF should include vector text CMap"
    );

    client.call_ok("session.end", json!({})).await;
    client.close().await;
    fserver.abort();
    server.abort();
}

#[tokio::test]
async fn bidi_wave3_traverse_history_child_frames_and_fragments() {
    diting::diting_net::client::set_allow_private_network(true);
    let fixture_app = Router::new()
        .route(
            "/host",
            get(|| async {
                Html("<!doctype html><body><iframe id='a' src='/f1'></iframe><iframe id='b'></iframe></body>")
            }),
        )
        .route("/f1", get(|| async { Html("<!doctype html><body>F1</body>") }))
        .route("/f2", get(|| async { Html("<!doctype html><body>F2</body>") }))
        .route("/sib", get(|| async { Html("<!doctype html><body>Sib</body>") }));
    let flistener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let faddr = flistener.local_addr().unwrap();
    let fserver = tokio::spawn(async move {
        let _ = axum::serve(flistener, fixture_app).await;
    });
    let base = format!("http://{faddr}");

    let (_app, addr, server) = spawn_bidi_server().await;
    let mut client = BidiTestClient::connect(&format!("ws://{addr}/session")).await;
    client
        .call_ok("session.new", json!({"capabilities": {}}))
        .await;
    let tree = client.call_ok("browsingContext.getTree", json!({})).await;
    let cid = tree["contexts"][0]["context"].as_str().unwrap().to_string();

    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/host"), "wait": "complete"}),
        )
        .await;
    // Navigate #a -> /f2 (pushes joint history entry).
    client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": format!("document.getElementById('a').src = '{base}/f2';"),
                "target": {"context": cid},
                "awaitPromise": false
            }),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    // Navigate #b (initial about:blank) -> /sib (replaces, does NOT push!).
    client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": format!("document.getElementById('b').src = '{base}/sib';"),
                "target": {"context": cid},
                "awaitPromise": false
            }),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(120)).await;

    // delta=-1 must restore #a back to /f1 (proving #b replaced initial about:blank).
    client
        .call_ok(
            "browsingContext.traverseHistory",
            json!({"context": cid, "delta": -1}),
        )
        .await;
    let t_back = client
        .call_ok("browsingContext.getTree", json!({"root": cid}))
        .await;
    let urls_back: Vec<&str> = t_back["contexts"][0]["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["url"].as_str())
        .collect();
    assert!(
        urls_back.contains(&format!("{base}/f1").as_str()),
        "delta=-1 must restore #a to /f1, got {urls_back:?}"
    );

    // delta=+1 restores #a forward to /f2.
    client
        .call_ok(
            "browsingContext.traverseHistory",
            json!({"context": cid, "delta": 1}),
        )
        .await;
    let t_fwd = client
        .call_ok("browsingContext.getTree", json!({"root": cid}))
        .await;
    let urls_fwd: Vec<&str> = t_fwd["contexts"][0]["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["url"].as_str())
        .collect();
    assert!(
        urls_fwd.contains(&format!("{base}/f2").as_str()),
        "delta=+1 must restore #a to /f2, got {urls_fwd:?}"
    );

    // Combined main-frame fragment + iframe history traversal (delta=-2).
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/host#sec"), "wait": "complete"}),
        )
        .await;
    client
        .call_ok(
            "browsingContext.traverseHistory",
            json!({"context": cid, "delta": -2}),
        )
        .await;
    let t_both = client
        .call_ok("browsingContext.getTree", json!({"root": cid}))
        .await;
    assert_eq!(t_both["contexts"][0]["url"], format!("{base}/host"));
    let urls_both: Vec<&str> = t_both["contexts"][0]["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["url"].as_str())
        .collect();
    assert!(
        urls_both.contains(&format!("{base}/f1").as_str()),
        "delta=-2 must restore both top URL and #a to /f1, got {urls_both:?}"
    );

    client.call_ok("session.end", json!({})).await;
    client.close().await;
    fserver.abort();
    server.abort();
}

#[tokio::test]
async fn bidi_wave3b_cache_behavior_file_cancel_doc_open_and_iframe_network() {
    diting::diting_net::client::set_allow_private_network(true);
    let fixture_app = Router::new()
        .route(
            "/host",
            get(|| async { Html("<!doctype html><body><iframe src='/child'></iframe></body>") }),
        )
        .route(
            "/child",
            get(|| async { Html("<!doctype html><body>Child</body>") }),
        )
        .route(
            "/cached",
            get(|| async {
                (
                    [
                        ("content-type", "text/plain"),
                        ("cache-control", "max-age=3600"),
                    ],
                    "cached-body",
                )
            }),
        );
    let flistener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let faddr = flistener.local_addr().unwrap();
    let fserver = tokio::spawn(async move {
        let _ = axum::serve(flistener, fixture_app).await;
    });
    let base = format!("http://{faddr}");

    let (_app, addr, server) = spawn_bidi_server().await;
    let mut client = BidiTestClient::connect(&format!("ws://{addr}/session")).await;
    client
        .call_ok(
            "session.new",
            json!({"capabilities": {"alwaysMatch": {"unhandledPromptBehavior": {"file": "dismiss"}}}}),
        )
        .await;
    let tree = client.call_ok("browsingContext.getTree", json!({})).await;
    let cid = tree["contexts"][0]["context"].as_str().unwrap().to_string();

    // 1. unhandledPromptBehavior.file = dismiss -> trusted cancel event on detached <input type=file>.
    let cancel_res = client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "new Promise(r => { const p = document.createElement('input'); p.type = 'file'; p.addEventListener('cancel', e => r(e.isTrusted)); p.click(); })",
                "target": {"context": cid},
                "awaitPromise": true,
                "userActivation": true
            }),
        )
        .await;
    assert_eq!(
        cancel_res["result"],
        json!({"type": "boolean", "value": true}),
        "auto-dismissed file dialog must fire trusted cancel event"
    );

    // 2. Subscribe to load, domContentLoaded, and network events.
    client
        .call_ok(
            "session.subscribe",
            json!({"events": [
                "browsingContext.domContentLoaded",
                "browsingContext.load",
                "network.responseStarted",
                "network.responseCompleted"
            ]}),
        )
        .await;

    // 3. Navigate to /host with child iframe: iframe load precedes parent load,
    // and iframe network event carries child frame context.
    let nav_mark = client.events.len();
    let nav_res = client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/host"), "wait": "complete"}),
        )
        .await;
    let top_nav_id = nav_res["navigation"].as_str().unwrap().to_string();
    let ft = client
        .call_ok("browsingContext.getTree", json!({"root": cid}))
        .await;
    let fid = ft["contexts"][0]["children"][0]["context"]
        .as_str()
        .unwrap()
        .to_string();
    let loads: Vec<&str> = client.events[nav_mark..]
        .iter()
        .filter(|e| e["method"] == "browsingContext.load")
        .filter_map(|e| e["params"]["context"].as_str())
        .collect();
    assert_eq!(
        loads,
        vec![fid.as_str(), cid.as_str()],
        "child iframe load must arrive before parent load"
    );
    let child_net = client.events[nav_mark..].iter().find(|e| {
        e["method"] == "network.responseCompleted"
            && e["params"]["request"]["url"] == format!("{base}/child")
    });
    assert_eq!(
        child_net.and_then(|e| e["params"]["context"].as_str()),
        Some(fid.as_str()),
        "iframe network event must be attributed to child frame context"
    );

    // 4. document.open() / write() / close() emits [domContentLoaded, load] with top_nav_id.
    let reopen_mark = client.events.len();
    client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "document.open(); document.write('<h1>Replaced</h1>'); document.close();",
                "target": {"context": cid},
                "awaitPromise": true
            }),
        )
        .await;
    let load_ev = client
        .wait_event_since(reopen_mark, "document.open load", |e| {
            e["method"] == "browsingContext.load" && e["params"]["context"] == cid
        })
        .await;
    assert_eq!(load_ev["params"]["navigation"], json!(top_nav_id));
    let dcl_ev = client.events[reopen_mark..]
        .iter()
        .find(|e| {
            e["method"] == "browsingContext.domContentLoaded" && e["params"]["context"] == cid
        })
        .expect("document.open must emit domContentLoaded");
    assert_eq!(dcl_ev["params"]["navigation"], json!(top_nav_id));

    // 5. network.setCacheBehavior: default -> fromCache: true, bypass -> fromCache: false,
    // and newly created tab inherits global bypass.
    let cached_url = format!("{base}/cached?r=1");
    let m1 = client.events.len();
    client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": format!("fetch({cached_url:?}).then(r => r.text())"),
                "target": {"context": cid},
                "awaitPromise": true
            }),
        )
        .await;
    let r1 = client
        .wait_event_since(m1, "first cached fetch", |e| {
            e["method"] == "network.responseCompleted"
                && e["params"]["request"]["url"] == cached_url
        })
        .await;
    assert_eq!(r1["params"]["response"]["fromCache"], json!(false));

    let m2 = client.events.len();
    client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": format!("fetch({cached_url:?}).then(r => r.text())"),
                "target": {"context": cid},
                "awaitPromise": true
            }),
        )
        .await;
    let r2 = client
        .wait_event_since(m2, "second cached fetch", |e| {
            e["method"] == "network.responseCompleted"
                && e["params"]["request"]["url"] == cached_url
        })
        .await;
    assert_eq!(r2["params"]["response"]["fromCache"], json!(true));

    client
        .call_ok(
            "network.setCacheBehavior",
            json!({"cacheBehavior": "bypass"}),
        )
        .await;
    let tab2 = client
        .call_ok("browsingContext.create", json!({"type": "tab"}))
        .await["context"]
        .as_str()
        .unwrap()
        .to_string();
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": tab2, "url": format!("{base}/child"), "wait": "complete"}),
        )
        .await;
    let cached_url2 = format!("{base}/cached?r=2");
    for _ in 0..2 {
        let mb = client.events.len();
        client
            .call_ok(
                "script.evaluate",
                json!({
                    "expression": format!("fetch({cached_url2:?}).then(r => r.text())"),
                    "target": {"context": tab2},
                    "awaitPromise": true
                }),
            )
            .await;
        let rb = client
            .wait_event_since(mb, "bypassed fetch on new tab", |e| {
                e["method"] == "network.responseCompleted"
                    && e["params"]["request"]["url"] == cached_url2
            })
            .await;
        assert_eq!(rb["params"]["response"]["fromCache"], json!(false));
    }

    // 6. data: URL navigation reports protocol="data" and title-cased Content-Type header.
    let dm = client.events.len();
    let data_url = "data:text/html,<div>hi</div>";
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": data_url, "wait": "complete"}),
        )
        .await;
    let dr = client
        .wait_event_since(dm, "data url responseStarted", |e| {
            e["method"] == "network.responseStarted" && e["params"]["request"]["url"] == data_url
        })
        .await;
    assert_eq!(dr["params"]["response"]["protocol"], json!("data"));
    assert_eq!(dr["params"]["response"]["mimeType"], json!("text/html"));
    assert!(
        dr["params"]["response"]["headers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["name"] == "Content-Type" && h["value"]["value"] == "text/html"),
        "data: URL response must include Content-Type header"
    );

    client.call_ok("session.end", json!({})).await;
    client.close().await;
    fserver.abort();
    server.abort();
}

#[tokio::test]
async fn bidi_round4_p0_2_download_and_screencast_sandbox() {
    let (_app, addr, server) = spawn_bidi_server().await;
    let mut client = BidiTestClient::connect(&format!("ws://{addr}/session")).await;
    client
        .call_ok("session.new", json!({"capabilities": {}}))
        .await;
    let tree = client.call_ok("browsingContext.getTree", json!({})).await;
    let cid = tree["contexts"][0]["context"].as_str().unwrap().to_string();

    let traversal = format!("{}/../etc", std::env::temp_dir().display());
    let nonexistent = "/definitely-nonexistent-diting-host-path-99999";

    if !diting::diting_net::client::allow_file_access() {
        // 1. browser.setDownloadBehavior rejects out-of-sandbox paths uniformly
        //    without creating directories or leaking host path existence.
        let mut dl_messages = Vec::new();
        for bad in ["/etc", traversal.as_str(), "~/.ssh", nonexistent] {
            let resp = client
                .call(
                    "browser.setDownloadBehavior",
                    json!({
                        "downloadBehavior": {
                            "type": "allowed",
                            "destinationFolder": bad
                        }
                    }),
                )
                .await;
            assert_eq!(resp["type"], "error", "path `{bad}` must fail: {resp}");
            assert_eq!(
                resp["error"], "invalid argument",
                "path `{bad}` must return invalid argument: {resp}"
            );
            dl_messages.push(resp["message"].as_str().unwrap_or("").to_string());
        }
        assert!(
            dl_messages.windows(2).all(|w| w[0] == w[1]),
            "rejected download paths must return uniform error messages: {dl_messages:?}"
        );
        assert!(
            !std::path::Path::new(nonexistent).exists(),
            "rejected path must not be created"
        );

        // 2. browsingContext.startScreencast rejects out-of-sandbox paths uniformly
        //    BEFORE any metadata probe (zero existence leak).
        let mut sc_messages = Vec::new();
        for bad in ["/etc", traversal.as_str(), "~/.ssh", nonexistent] {
            let resp = client
                .call(
                    "browsingContext.startScreencast",
                    json!({
                        "context": cid,
                        "destinationFolder": bad
                    }),
                )
                .await;
            assert_eq!(resp["type"], "error", "path `{bad}` must fail: {resp}");
            assert_eq!(
                resp["error"], "invalid argument",
                "path `{bad}` must return invalid argument: {resp}"
            );
            sc_messages.push(resp["message"].as_str().unwrap_or("").to_string());
        }
        assert!(
            sc_messages.windows(2).all(|w| w[0] == w[1]),
            "rejected screencast paths must return uniform error messages: {sc_messages:?}"
        );
    }

    // 3. Valid directory inside `std::env::temp_dir()` succeeds for both commands.
    let allowed_dir = std::env::temp_dir().join(format!(
        "diting-bidi-p02-ok-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&allowed_dir).unwrap();
    let allowed_str = allowed_dir.to_string_lossy().into_owned();

    client
        .call_ok(
            "browser.setDownloadBehavior",
            json!({
                "downloadBehavior": {
                    "type": "allowed",
                    "destinationFolder": allowed_str
                }
            }),
        )
        .await;

    let started = client
        .call_ok(
            "browsingContext.startScreencast",
            json!({
                "context": cid,
                "destinationFolder": allowed_str,
                "mimeType": "video/webm"
            }),
        )
        .await;
    let sc_id = started["screencast"].as_str().unwrap().to_string();
    let sc_path = started["path"].as_str().unwrap().to_string();
    assert!(
        sc_path.starts_with(&allowed_str),
        "screencast path `{sc_path}` should reside under `{allowed_str}`"
    );
    assert!(std::path::Path::new(&sc_path).is_file());

    let stopped = client
        .call_ok(
            "browsingContext.stopScreencast",
            json!({ "screencast": sc_id }),
        )
        .await;
    assert_eq!(stopped["path"], sc_path);
    assert!(std::fs::metadata(&sc_path).unwrap().len() > 30);

    let _ = std::fs::remove_dir_all(&allowed_dir);
    client.call_ok("session.end", json!({})).await;
    client.close().await;
    server.abort();
}

#[tokio::test]
async fn bidi_round4_p0_3_async_eval_csp_isolated_from_untrusted_page_timers() {
    diting::diting_net::client::set_allow_private_network(true);
    let fixture_app = Router::new()
        .route(
            "/strict-none",
            get(|| async {
                (
                    [
                        ("content-type", "text/html; charset=utf-8"),
                        ("content-security-policy", "script-src 'none'"),
                    ],
                    "<!doctype html><html><body>strict-none</body></html>",
                )
            }),
        )
        .route(
            "/nonce-timer",
            get(|| async {
                (
                    [
                        ("content-type", "text/html; charset=utf-8"),
                        ("content-security-policy", "script-src 'nonce-p03'"),
                    ],
                    concat!(
                        "<!doctype html><html><body><script nonce=\"p03\">",
                        "window.armAttack = function() {",
                        "  window.pwned = undefined; window.pwnedErr = '';",
                        "  window.spoofPwned = undefined; window.spoofErr = '';",
                        "  setTimeout(function() {",
                        "    try { window.pwned = eval('1 + 1'); } catch (e) { window.pwnedErr = String(e); }",
                        "  }, 10);",
                        "  setTimeout(function() {",
                        "    try { window.spoofPwned = eval('2 + 2'); } catch (e) { window.spoofErr = String(e); }",
                        "  }, 15);",
                        "};",
                        "//# sourceURL=<preload>\n",
                        "</script></body></html>"
                    ),
                )
            }),
        )
        .route(
            "/trusted-types",
            get(|| async {
                (
                    [
                        ("content-type", "text/html; charset=utf-8"),
                        (
                            "content-security-policy",
                            "require-trusted-types-for 'script'; script-src 'nonce-tt' 'unsafe-eval'",
                        ),
                    ],
                    concat!(
                        "<!doctype html><html><body><script nonce=\"tt\">",
                        "window.armTtAttack = function() {",
                        "  window.ttPwned = undefined; window.ttErr = '';",
                        "  setTimeout(function() {",
                        "    try { window.ttPwned = eval('3 + 3'); } catch (e) { window.ttErr = String(e); }",
                        "  }, 10);",
                        "};",
                        "</script></body></html>"
                    ),
                )
            }),
        );
    let flistener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let faddr = flistener.local_addr().unwrap();
    let fserver = tokio::spawn(async move {
        let _ = axum::serve(flistener, fixture_app).await;
    });
    let base = format!("http://{faddr}");

    let (_app, addr, server) = spawn_bidi_server().await;
    let mut client = BidiTestClient::connect(&format!("ws://{addr}/session")).await;
    client
        .call_ok("session.new", json!({"capabilities": {}}))
        .await;
    let tree = client.call_ok("browsingContext.getTree", json!({})).await;
    let cid = tree["contexts"][0]["context"].as_str().unwrap().to_string();

    // 1. On `Content-Security-Policy: script-src 'none'`, async BiDi
    //    `script.evaluate` and `script.callFunction` (`awaitPromise: true`)
    //    running `eval()` / `new Function()` inside promises and timers succeed.
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/strict-none"), "wait": "complete"}),
        )
        .await;
    for expr in [
        "Promise.resolve().then(() => eval('1 + 1'))",
        "new Promise(r => setTimeout(() => r(eval('1 + 1')), 10))",
        "new Promise(r => setTimeout(() => r(new Function('return eval(\"1 + 1\")')()), 10))",
    ] {
        let ev = client
            .call_ok(
                "script.evaluate",
                json!({
                    "expression": expr,
                    "target": {"context": cid},
                    "awaitPromise": true
                }),
            )
            .await;
        assert_eq!(
            ev["result"],
            json!({"type": "number", "value": 2}),
            "async BiDi script.evaluate failed on script-src 'none' for `{expr}`: {ev}"
        );
    }
    let cf = client
        .call_ok(
            "script.callFunction",
            json!({
                "functionDeclaration": "async () => { await new Promise(r => setTimeout(r, 10)); return eval('1 + 1'); }",
                "target": {"context": cid},
                "awaitPromise": true
            }),
        )
        .await;
    assert_eq!(cf["result"], json!({"type": "number", "value": 2}), "{cf}");

    // 2. On a page with `script-src 'nonce-p03'`, arm an untrusted page timer
    //    (even with spoofed `//# sourceURL=<preload>`) that fires DURING an
    //    in-flight BiDi `awaitPromise: true` evaluation: BiDi's own async eval
    //    succeeds, while the concurrent page timer MUST be blocked by CSP.
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/nonce-timer"), "wait": "complete"}),
        )
        .await;
    let res = client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "window.armAttack(); new Promise(r => setTimeout(() => r(eval('40 + 2')), 80))",
                "target": {"context": cid},
                "awaitPromise": true
            }),
        )
        .await;
    assert_eq!(
        res["result"],
        json!({"type": "number", "value": 42}),
        "BiDi own async eval must succeed: {res}"
    );

    let check = client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "JSON.stringify({pwned: window.pwned, pwnedErr: window.pwnedErr, spoofPwned: window.spoofPwned, spoofErr: window.spoofErr})",
                "target": {"context": cid},
                "awaitPromise": false
            }),
        )
        .await;
    let snap: Value = serde_json::from_str(check["result"]["value"].as_str().unwrap()).unwrap();
    assert!(
        snap.get("pwned").is_none() || snap["pwned"].is_null(),
        "untrusted page timer MUST NOT bypass CSP during BiDi await: {snap}"
    );
    assert!(
        snap["pwnedErr"]
            .as_str()
            .unwrap_or("")
            .contains("EvalError"),
        "expected EvalError on blocked page timer: {snap}"
    );
    assert!(
        snap.get("spoofPwned").is_none() || snap["spoofPwned"].is_null(),
        "spoofed //# sourceURL=<preload> page timer MUST NOT bypass CSP: {snap}"
    );
    assert!(
        snap["spoofErr"]
            .as_str()
            .unwrap_or("")
            .contains("EvalError"),
        "expected EvalError on spoofed sourceURL page timer: {snap}"
    );

    // 3. Trusted Types (`require-trusted-types-for 'script'`): BiDi async eval
    //    succeeds while a concurrent untrusted page timer's `eval()` is blocked.
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/trusted-types"), "wait": "complete"}),
        )
        .await;
    let tt_res = client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "window.armTtAttack(); new Promise(r => setTimeout(() => r(eval('10 + 5')), 80))",
                "target": {"context": cid},
                "awaitPromise": true
            }),
        )
        .await;
    assert_eq!(tt_res["result"], json!({"type": "number", "value": 15}));
    let tt_check = client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "JSON.stringify({ttPwned: window.ttPwned, ttErr: window.ttErr})",
                "target": {"context": cid},
                "awaitPromise": false
            }),
        )
        .await;
    let tt_snap: Value =
        serde_json::from_str(tt_check["result"]["value"].as_str().unwrap()).unwrap();
    assert!(
        tt_snap.get("ttPwned").is_none() || tt_snap["ttPwned"].is_null(),
        "untrusted page timer MUST NOT bypass Trusted Types during BiDi await: {tt_snap}"
    );
    assert!(
        !tt_snap["ttErr"].as_str().unwrap_or("").is_empty(),
        "expected Trusted Types EvalError on blocked page timer: {tt_snap}"
    );

    // 4. Rejecting/canceling an awaiting BiDi evaluation leaves CSP 100% intact.
    client
        .call_ok(
            "browsingContext.navigate",
            json!({"context": cid, "url": format!("{base}/nonce-timer"), "wait": "complete"}),
        )
        .await;
    let rej = client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "new Promise((_, reject) => setTimeout(() => reject(new Error('abort')), 10))",
                "target": {"context": cid},
                "awaitPromise": true
            }),
        )
        .await;
    assert_eq!(rej["type"], "exception", "{rej}");
    client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "window.armAttack(); new Promise(r => setTimeout(r, 60))",
                "target": {"context": cid},
                "awaitPromise": true
            }),
        )
        .await;
    let after = client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "JSON.stringify({pwned: window.pwned, pwnedErr: window.pwnedErr})",
                "target": {"context": cid},
                "awaitPromise": false
            }),
        )
        .await;
    let after_snap: Value =
        serde_json::from_str(after["result"]["value"].as_str().unwrap()).unwrap();
    assert!(
        after_snap.get("pwned").is_none() || after_snap["pwned"].is_null(),
        "CSP must remain intact after rejected/canceled BiDi await: {after_snap}"
    );
    assert!(
        after_snap["pwnedErr"]
            .as_str()
            .unwrap_or("")
            .contains("EvalError"),
        "expected EvalError after rejected BiDi await: {after_snap}"
    );

    client.call_ok("session.end", json!({})).await;
    client.close().await;
    fserver.abort();
    server.abort();
}

#[tokio::test]
async fn p1_12_early_disconnect_during_session_new_pre_session_cap_and_bounded_outbox() {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use tokio::sync::{Mutex, RwLock, mpsc};

    use super::MAX_BIDI_CLIENTS;
    use super::hub::{
        BIDI_OUTBOX_CAPACITY, BidiClient, BidiClientPermit, BidiHub, BidiHubState, try_send_outbox,
    };

    // 1. Deterministic early disconnect during `session.new`: dropping `inbox`
    //    while `handle_new` awaits `create_bidi_context` must roll back cleanly
    //    with 0 leaked sessions/contexts in `BidiHub`.
    let hub: BidiHub = Arc::new(Mutex::new(BidiHubState::default()));
    let (outbox, inbox) = mpsc::channel(BIDI_OUTBOX_CAPACITY);
    let socket_sid = Arc::new(RwLock::new(None));
    let hub_c = hub.clone();
    let sid_c = socket_sid.clone();
    let new_task = tokio::spawn(async move {
        super::session_domain::handle_new(&hub_c, 1, &sid_c, &outbox, &json!({})).await
    });
    // Drop receiver immediately to simulate abrupt WS disconnect mid-session.new.
    drop(inbox);
    let res = tokio::time::timeout(Duration::from_secs(10), new_task)
        .await
        .expect("handle_new must finish promptly on disconnect")
        .expect("task join");
    assert!(
        res.is_err(),
        "handle_new must return Err when WS disconnects early"
    );
    tokio::time::sleep(Duration::from_millis(80)).await;
    {
        let g = hub.lock().await;
        assert!(
            g.sessions.is_empty(),
            "early disconnect during session.new must leave 0 leaked sessions"
        );
        assert_eq!(
            g.total_contexts(),
            0,
            "early disconnect during session.new must leave 0 leaked contexts"
        );
    }
    assert!(socket_sid.read().await.is_none());

    // 2. Real WS early-disconnect loop + pre-session `MAX_BIDI_CLIENTS` cap
    //    (including verification that attaching via `session.new` does not double-count).
    let live_hub: BidiHub = Arc::new(Mutex::new(BidiHubState::default()));
    let app = crate::webdriver::routes_with_bidi(live_hub.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    for _ in 0..3 {
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/session"))
            .await
            .expect("connect standalone BiDi WS");
        let _ = ws
            .send(WsMsg::Text(
                json!({"id": 1, "method": "session.new", "params": {}})
                    .to_string()
                    .into(),
            ))
            .await;
        // Drop TCP/WS immediately without awaiting response.
        drop(ws);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let (sessions_n, ctx_n, ws_n) = {
            let g = live_hub.lock().await;
            (
                g.sessions.len(),
                g.total_contexts(),
                g.active_ws_clients.load(Ordering::Acquire),
            )
        };
        if sessions_n == 0 && ctx_n == 0 && ws_n == 0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "early-disconnect BiDi WS leaked state: sessions={sessions_n}, contexts={ctx_n}, ws={ws_n}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Reserve MAX_BIDI_CLIENTS - 1 permits so 1 pre-session WS fills the cap.
    let mut held_permits = Vec::with_capacity(MAX_BIDI_CLIENTS - 1);
    {
        let g = live_hub.lock().await;
        for _ in 0..(MAX_BIDI_CLIENTS - 1) {
            held_permits.push(
                BidiClientPermit::try_acquire(&g, MAX_BIDI_CLIENTS)
                    .expect("permit within MAX_BIDI_CLIENTS"),
            );
        }
    }
    let mut pre_ws = BidiTestClient::connect(&format!("ws://{addr}/session")).await;
    // Wait until the pre-session WS has claimed the final slot.
    assert_eq!(
        live_hub
            .lock()
            .await
            .active_ws_clients
            .load(Ordering::Acquire),
        MAX_BIDI_CLIENTS
    );
    // Next pre-session WS must be rejected with HTTP 503 Service Unavailable.
    match tokio_tungstenite::connect_async(format!("ws://{addr}/session")).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
            assert_eq!(
                resp.status(),
                StatusCode::SERVICE_UNAVAILABLE,
                "pre-session WS beyond MAX_BIDI_CLIENTS must return 503"
            );
        }
        other => panic!("expected HTTP 503 when MAX_BIDI_CLIENTS reached, got {other:?}"),
    }
    // Promoting that pre-session WS via `session.new` must NOT double-count it.
    pre_ws.call_ok("session.new", json!({})).await;
    assert_eq!(
        live_hub
            .lock()
            .await
            .active_ws_clients
            .load(Ordering::Acquire),
        MAX_BIDI_CLIENTS,
        "attaching a pre-session WS to a session must not double-count active_ws_clients"
    );
    pre_ws.call_ok("session.end", json!({})).await;
    pre_ws.close().await;
    drop(held_permits);
    let wait_zero = Instant::now() + Duration::from_secs(3);
    while live_hub
        .lock()
        .await
        .active_ws_clients
        .load(Ordering::Acquire)
        != 0
    {
        assert!(
            Instant::now() < wait_zero,
            "active_ws_clients did not return to 0"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 3. Bounded per-client outbox backpressure: filling without draining must
    //    drop overflow cleanly without blocking or OOM.
    let (tx, mut rx) = mpsc::channel::<String>(4);
    let client = BidiClient {
        outbox: tx,
        subscriptions: HashMap::new(),
    };
    let mut delivered = 0usize;
    let mut dropped = 0usize;
    for i in 0..20 {
        if try_send_outbox(&client.outbox, format!("ev-{i}")) {
            delivered += 1;
        } else {
            dropped += 1;
        }
    }
    assert_eq!(delivered, 4, "bounded outbox must accept up to capacity");
    assert_eq!(
        dropped, 16,
        "overflow frames must drop cleanly without blocking"
    );
    let mut drained = Vec::new();
    while let Ok(f) = rx.try_recv() {
        drained.push(f);
    }
    assert_eq!(drained, vec!["ev-0", "ev-1", "ev-2", "ev-3"]);

    server.abort();
}

#[tokio::test]
async fn p1_13_remove_user_context_cleans_screencasts_child_frames_headers_and_collectors() {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex as StdMutex};
    use tokio::sync::Mutex;

    use super::hub::{BidiChildFrame, BidiHub, BidiHubState};
    use super::screencast::BidiScreencast;

    let hub: BidiHub = Arc::new(Mutex::new(BidiHubState::default()));
    let app = crate::webdriver::routes_with_bidi(hub.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut client = BidiTestClient::connect(&format!("ws://{addr}/session")).await;
    let new_res = client.call_ok("session.new", json!({})).await;
    let sid = new_res["sessionId"].as_str().unwrap().to_string();

    client
        .call_ok(
            "session.subscribe",
            json!({"events": ["browsingContext.contextDestroyed", "script.realmDestroyed"]}),
        )
        .await;

    let uc_res = client.call_ok("browser.createUserContext", json!({})).await;
    let uc_id = uc_res["userContext"].as_str().unwrap().to_string();
    let ctx_res = client
        .call_ok(
            "browsingContext.create",
            json!({"type": "tab", "userContext": uc_id}),
        )
        .await;
    let uc_cid = ctx_res["context"].as_str().unwrap().to_string();

    // Set extra headers scoped to both `uc_id` and `uc_cid`, and register a
    // data collector scoped to `uc_id`.
    client
        .call_ok(
            "network.setExtraHeaders",
            json!({
                "headers": [{"name": "x-uc", "value": {"type": "string", "value": "1"}}],
                "userContexts": [uc_id],
            }),
        )
        .await;
    client
        .call_ok(
            "network.setExtraHeaders",
            json!({
                "headers": [{"name": "x-ctx", "value": {"type": "string", "value": "2"}}],
                "contexts": [uc_cid],
            }),
        )
        .await;
    let base_collectors = super::network::active_collector_count();
    let col_res = client
        .call_ok(
            "network.addDataCollector",
            json!({
                "dataTypes": ["response"],
                "maxEncodedDataSize": 1024,
                "userContexts": [uc_id],
            }),
        )
        .await;
    let col_id = col_res["collector"].as_str().unwrap().to_string();
    assert_eq!(
        super::network::active_collector_count(),
        base_collectors + 1
    );
    assert!(super::network::has_collector_created_seq(&col_id));

    // Attach a synthetic child frame and active screencast task to `uc_cid`.
    let sc_stop = Arc::new(AtomicBool::new(false));
    let (sc_probe_tx, sc_probe_rx) = tokio::sync::oneshot::channel::<()>();
    let sc_task = tokio::spawn(async move {
        let _hold = sc_probe_tx;
        std::future::pending::<()>().await;
    });
    {
        let mut g = hub.lock().await;
        let sess = g.sessions.get_mut(&sid).unwrap();
        sess.extras.child_frames.insert(
            "child-uc-1".to_string(),
            BidiChildFrame {
                frame_id: "child-uc-1".to_string(),
                parent_context_id: uc_cid.clone(),
                top_context_id: uc_cid.clone(),
                user_context: uc_id.clone(),
                url: "about:blank".to_string(),
                realm_id: "realm-child-uc-1".to_string(),
                sandbox_realms: HashMap::new(),
                pending_nav: None,
            },
        );
        sess.extras
            .child_frame_last_nav
            .insert("child-uc-1".to_string(), "nav-1".to_string());
        sess.extras
            .http_cache_mirror
            .insert(uc_id.clone(), HashMap::new());
        sess.extras.screencasts.insert(
            "sc-uc-1".to_string(),
            BidiScreencast {
                context_id: uc_cid.clone(),
                engine_session: "eng-uc".to_string(),
                path: PathBuf::from("/tmp/sc-uc-1.webm"),
                canon_path: PathBuf::from("/tmp/sc-uc-1.webm"),
                mime_type: "video/webm".to_string(),
                target_width: None,
                target_height: None,
                fps: 10,
                stop_flag: Arc::clone(&sc_stop),
                frames: Arc::new(StdMutex::new(Vec::new())),
                task: Some(sc_task),
            },
        );
    }

    let mark = client.event_mark();
    client
        .call_ok("browser.removeUserContext", json!({"userContext": uc_id}))
        .await;

    // Must emit BOTH `script.realmDestroyed` (child + top) and `browsingContext.contextDestroyed`
    // carrying the destroyed child frame tree.
    let _child_realm_ev = client
        .wait_event_since(mark, "child realmDestroyed", |e| {
            e["method"] == "script.realmDestroyed" && e["params"]["realm"] == "realm-child-uc-1"
        })
        .await;
    let ctx_destroyed = client
        .wait_event_since(mark, "uc contextDestroyed", |e| {
            e["method"] == "browsingContext.contextDestroyed" && e["params"]["context"] == uc_cid
        })
        .await;
    assert_eq!(
        ctx_destroyed["params"]["children"][0]["context"],
        json!("child-uc-1")
    );

    // Screencast task must be aborted and all maps cleaned up.
    assert!(sc_stop.load(Ordering::Acquire));
    assert!(
        tokio::time::timeout(Duration::from_secs(1), sc_probe_rx)
            .await
            .expect("screencast task must abort on removeUserContext")
            .is_err()
    );
    assert_eq!(super::network::active_collector_count(), base_collectors);
    assert!(!super::network::has_collector_created_seq(&col_id));
    {
        let g = hub.lock().await;
        let sess = g.sessions.get(&sid).unwrap();
        assert!(sess.extras.screencasts.is_empty());
        assert!(!sess.extras.child_frames.contains_key("child-uc-1"));
        assert!(!sess.extras.child_frame_last_nav.contains_key("child-uc-1"));
        assert!(!sess.extras.extra_headers_by_uc.contains_key(&uc_id));
        assert!(!sess.extras.extra_headers_by_ctx.contains_key(&uc_cid));
        assert!(!sess.extras.http_cache_mirror.contains_key(&uc_id));
        assert!(!sess.extras.data_collectors.contains_key(&col_id));
    }

    client.call_ok("session.end", json!({})).await;
    client.close().await;
    server.abort();
}

#[tokio::test]
async fn p1_14_session_close_cleans_collectors_and_enforces_64mib_fifo_eviction() {
    use std::sync::Arc;
    use tokio::sync::Mutex;

    use super::hub::{BidiHub, BidiHubState};
    use super::network::{
        MAX_COLLECTED_DATA_TOTAL_BYTES, active_collector_count, has_collector_created_seq,
        has_intercept_order, store_collected_data_locked,
    };

    let hub: BidiHub = Arc::new(Mutex::new(BidiHubState::default()));
    let app = crate::webdriver::routes_with_bidi(hub.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let baseline = active_collector_count();
    let mut client = BidiTestClient::connect(&format!("ws://{addr}/session")).await;
    let new_res = client.call_ok("session.new", json!({})).await;
    let sid = new_res["sessionId"].as_str().unwrap().to_string();

    // Register 2 data collectors (max 16 MiB each) + 1 network intercept.
    let c1 = client
        .call_ok(
            "network.addDataCollector",
            json!({"dataTypes": ["response"], "maxEncodedDataSize": 16 * 1024 * 1024}),
        )
        .await["collector"]
        .as_str()
        .unwrap()
        .to_string();
    let c2 = client
        .call_ok(
            "network.addDataCollector",
            json!({"dataTypes": ["response"], "maxEncodedDataSize": 16 * 1024 * 1024}),
        )
        .await["collector"]
        .as_str()
        .unwrap()
        .to_string();
    let i1 = client
        .call_ok(
            "network.addIntercept",
            json!({"phases": ["beforeRequestSent"]}),
        )
        .await["intercept"]
        .as_str()
        .unwrap()
        .to_string();

    assert_eq!(active_collector_count(), baseline + 2);
    assert!(has_collector_created_seq(&c1));
    assert!(has_collector_created_seq(&c2));
    assert!(has_intercept_order(&i1));

    // Insert six 15 MiB bodies (90 MiB total > 64 MiB cap): 4 fit (60 MiB),
    // and the 5th & 6th must FIFO-evict `req-1` and `req-2` in order.
    const CHUNK: usize = 15 * 1024 * 1024;
    {
        let mut g = hub.lock().await;
        let sess = g.sessions.get_mut(&sid).unwrap();
        let cid = sess.context_order[0].clone();
        for idx in 1..=6usize {
            let body = vec![b'a' + (idx as u8); CHUNK];
            store_collected_data_locked(
                sess,
                &format!("req-{idx}"),
                &cid,
                "default",
                "response",
                body,
            );
        }
        assert!(
            sess.extras.collected_data_bytes <= MAX_COLLECTED_DATA_TOTAL_BYTES,
            "aggregate collected_data_bytes {} exceeded 64 MiB cap {}",
            sess.extras.collected_data_bytes,
            MAX_COLLECTED_DATA_TOTAL_BYTES
        );
        assert_eq!(sess.extras.collected_data_bytes, 4 * CHUNK);
        assert!(!sess.extras.collected_data.contains_key("response:req-1"));
        assert!(!sess.extras.collected_data.contains_key("response:req-2"));
        for idx in 3..=6usize {
            assert!(
                sess.extras
                    .collected_data
                    .contains_key(&format!("response:req-{idx}")),
                "expected FIFO-retained entry response:req-{idx}"
            );
        }
    }

    // Disconnecting the standalone WS WITHOUT calling `removeDataCollector` or
    // `removeIntercept` must invoke `close_bidi_session` and return
    // `ACTIVE_COLLECTOR_COUNT`, `collector_created_seq`, and `intercept_orders`
    // back to baseline cleanly.
    client.close().await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while hub.lock().await.sessions.contains_key(&sid) {
        assert!(
            Instant::now() < deadline,
            "standalone BiDi session did not close"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        active_collector_count(),
        baseline,
        "close_bidi_session must decrement ACTIVE_COLLECTOR_COUNT back to baseline"
    );
    assert!(!has_collector_created_seq(&c1));
    assert!(!has_collector_created_seq(&c2));
    assert!(!has_intercept_order(&i1));

    server.abort();
}

#[tokio::test]
async fn p2_5a_create_user_context_enforces_per_session_cap() {
    use std::sync::Arc;
    use tokio::sync::Mutex;

    use super::hub::{BidiHub, BidiHubState, MAX_BIDI_USER_CONTEXTS_PER_SESSION};

    let hub: BidiHub = Arc::new(Mutex::new(BidiHubState::default()));
    let app = crate::webdriver::routes_with_bidi(hub.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut client = BidiTestClient::connect(&format!("ws://{addr}/session")).await;
    let _ = client.call_ok("session.new", json!({})).await;

    // Session starts with 1 ("default"); creating MAX-1 additional contexts fills the cap.
    let mut created = Vec::with_capacity(MAX_BIDI_USER_CONTEXTS_PER_SESSION - 1);
    for _ in 0..(MAX_BIDI_USER_CONTEXTS_PER_SESSION - 1) {
        let res = client.call_ok("browser.createUserContext", json!({})).await;
        created.push(res["userContext"].as_str().unwrap().to_string());
    }

    // Exceeding the cap must return an error without leaking a registry entry.
    let err_id = client.send("browser.createUserContext", json!({})).await;
    let err_resp = client.wait_response(err_id).await;
    assert_eq!(err_resp["type"], "error", "{err_resp}");
    assert_eq!(err_resp["error"], "unknown error", "{err_resp}");

    // Removing one user context must allow creating another.
    let removed_uc = created.pop().unwrap();
    client
        .call_ok(
            "browser.removeUserContext",
            json!({ "userContext": removed_uc }),
        )
        .await;
    let replacement = client.call_ok("browser.createUserContext", json!({})).await;
    assert!(replacement["userContext"].as_str().is_some());

    client.call_ok("session.end", json!({})).await;
    client.close().await;
    server.abort();
}

#[tokio::test]
async fn p2_5b_popup_loop_capped_per_session_without_starving_siblings() {
    use std::sync::{Arc, Mutex as StdMutex};
    use tokio::sync::{Mutex, Notify, watch};

    use super::hub::{
        BidiContextSlot, BidiHub, BidiHubState, DEFAULT_USER_CONTEXT, MAX_BIDI_CONTEXTS_PER_SESSION,
    };

    let hub: BidiHub = Arc::new(Mutex::new(BidiHubState::default()));
    let app = crate::webdriver::routes_with_bidi(hub.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut c1 = BidiTestClient::connect(&format!("ws://{addr}/session")).await;
    let s1 = c1.call_ok("session.new", json!({})).await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    let c1_ctx = c1.call_ok("browsingContext.getTree", json!({})).await["contexts"][0]["context"]
        .as_str()
        .unwrap()
        .to_string();

    let mut c2 = BidiTestClient::connect(&format!("ws://{addr}/session")).await;
    let _s2 = c2.call_ok("session.new", json!({})).await["sessionId"]
        .as_str()
        .unwrap()
        .to_string();

    // Pre-fill c1 to `MAX_BIDI_CONTEXTS_PER_SESSION - 1` contexts so a `window.open()` loop
    // has room for exactly 1 more real popup before hitting the per-session cap.
    let mut synthetic_ids = Vec::new();
    {
        let mut g = hub.lock().await;
        let sess = g.sessions.get_mut(&s1).unwrap();
        let to_add = MAX_BIDI_CONTEXTS_PER_SESSION.saturating_sub(sess.contexts.len() + 1);
        for i in 0..to_add {
            let cid = format!("synth-ctx-{i}");
            let (tx, _rx) = watch::channel(false);
            sess.contexts.insert(
                cid.clone(),
                BidiContextSlot {
                    context_id: cid.clone(),
                    engine_session: format!("synth-eng-{i}"),
                    user_context: DEFAULT_USER_CONTEXT.to_string(),
                    url: "about:blank".to_string(),
                    title: String::new(),
                    realm_id: format!("realm-synth-{i}"),
                    sandbox_realms: HashMap::new(),
                    nav_commit_in_flight: Arc::new(tx),
                    nav_barrier: Arc::new(Notify::new()),
                    pending_fetches: Arc::new(StdMutex::new(HashMap::new())),
                    pending_dialog: Arc::new(StdMutex::new(None)),
                    fetch_armed: false,
                    pressed_keys: Vec::new(),
                    pressed_buttons: Vec::new(),
                    push_task: None,
                    dialog_task: None,
                    fetch_task: None,
                    meta: Default::default(),
                },
            );
            sess.context_order.push(cid.clone());
            synthetic_ids.push(cid);
        }
    }

    // Subscribe on c1 and fire a burst of 6 `window.open()` calls from page JS.
    c1.call_ok(
        "session.subscribe",
        json!({ "events": ["browsingContext.contextCreated"] }),
    )
    .await;
    let eval_res = c1
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "for (let i = 0; i < 6; i++) { window.open('about:blank'); } true",
                "target": { "context": c1_ctx },
                "awaitPromise": false
            }),
        )
        .await;
    assert_eq!(eval_res["type"], "success", "{eval_res}");

    // Wait briefly for the first (and only permitted) popup to commit.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let len = hub.lock().await.sessions[&s1].contexts.len();
        if len >= MAX_BIDI_CONTEXTS_PER_SESSION {
            break;
        }
        assert!(Instant::now() < deadline, "expected 1 popup to reach cap");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    let c1_count = hub.lock().await.sessions[&s1].contexts.len();
    assert_eq!(
        c1_count, MAX_BIDI_CONTEXTS_PER_SESSION,
        "popup loop must stop at MAX_BIDI_CONTEXTS_PER_SESSION"
    );

    // Explicit `browsingContext.create` on c1 must also be rejected at the per-session cap.
    let over_id = c1
        .send("browsingContext.create", json!({ "type": "tab" }))
        .await;
    let over_resp = c1.wait_response(over_id).await;
    assert_eq!(over_resp["type"], "error", "{over_resp}");
    assert_eq!(over_resp["error"], "unknown error", "{over_resp}");

    // Sibling session c2 must NOT be starved by c1 hitting its per-session cap.
    let c2_tab = c2
        .call_ok("browsingContext.create", json!({ "type": "tab" }))
        .await;
    assert!(c2_tab["context"].as_str().is_some(), "{c2_tab}");

    // Remove synthetic placeholders before clean session teardown.
    {
        let mut g = hub.lock().await;
        if let Some(sess) = g.sessions.get_mut(&s1) {
            for cid in &synthetic_ids {
                sess.contexts.remove(cid);
                sess.context_order.retain(|x| x != cid);
            }
        }
    }

    c1.call_ok("session.end", json!({})).await;
    c2.call_ok("session.end", json!({})).await;
    c1.close().await;
    c2.close().await;
    server.abort();
}

#[tokio::test]
async fn p2_5c_handles_hidden_from_global_this_and_immune_to_poisoning() {
    let app = routes_with_webdriver();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut client = BidiTestClient::connect(&format!("ws://{addr}/session")).await;
    let _ = client.call_ok("session.new", json!({})).await;
    let ctx = client.call_ok("browsingContext.getTree", json!({})).await["contexts"][0]["context"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. `globalThis.__diting_bidi_handles` must NOT exist in main world or sandbox.
    for target in [
        json!({ "context": ctx }),
        json!({ "context": ctx, "sandbox": "iso" }),
    ] {
        let check = client
            .call_ok(
                "script.evaluate",
                json!({
                    "expression": "JSON.stringify({\
                        undef: globalThis.__diting_bidi_handles === undefined,\
                        inGlobal: '__diting_bidi_handles' in globalThis,\
                        inOwnNames: Object.getOwnPropertyNames(globalThis).includes('__diting_bidi_handles')\
                    })",
                    "target": target,
                    "awaitPromise": false
                }),
            )
            .await;
        let parsed: Value =
            serde_json::from_str(check["result"]["value"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["undef"], true, "{parsed}");
        assert_eq!(parsed["inGlobal"], false, "{parsed}");
        assert_eq!(parsed["inOwnNames"], false, "{parsed}");
    }

    // 2. Allocate root handles in main world and sandbox.
    let main_eval = client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "({ secret: 42 })",
                "target": { "context": ctx },
                "awaitPromise": false,
                "resultOwnership": "root"
            }),
        )
        .await;
    let main_handle = main_eval["result"]["handle"].as_str().unwrap().to_string();

    let iso_eval = client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": "({ secret: 99 })",
                "target": { "context": ctx, "sandbox": "iso" },
                "awaitPromise": false,
                "resultOwnership": "root"
            }),
        )
        .await;
    let iso_handle = iso_eval["result"]["handle"].as_str().unwrap().to_string();

    // 3. Adversarial page poisons `globalThis.__diting_bidi_handles` and `Map.prototype`.
    let poison_expr = format!(
        "globalThis.__diting_bidi_handles = new Map([[{m}, {{ secret: -1 }}], [{i}, {{ secret: -2 }}]]);\
         Map.prototype.get = function() {{ return {{ secret: -999 }}; }};\
         Map.prototype.has = function() {{ return false; }};\
         Map.prototype.delete = function() {{ return false; }};\
         true",
        m = serde_json::to_string(&main_handle).unwrap(),
        i = serde_json::to_string(&iso_handle).unwrap(),
    );
    client
        .call_ok(
            "script.evaluate",
            json!({
                "expression": poison_expr,
                "target": { "context": ctx },
                "awaitPromise": false
            }),
        )
        .await;

    // 4. Both main-world and sandbox handles still resolve cleanly from hidden `wdReg`.
    let main_call = client
        .call_ok(
            "script.callFunction",
            json!({
                "functionDeclaration": "(obj) => obj.secret",
                "arguments": [{ "handle": main_handle }],
                "target": { "context": ctx },
                "awaitPromise": false
            }),
        )
        .await;
    assert_eq!(main_call["result"]["value"], 42, "{main_call}");

    let iso_call = client
        .call_ok(
            "script.callFunction",
            json!({
                "functionDeclaration": "(obj) => obj.secret",
                "arguments": [{ "handle": iso_handle }],
                "target": { "context": ctx, "sandbox": "iso" },
                "awaitPromise": false
            }),
        )
        .await;
    assert_eq!(iso_call["result"]["value"], 99, "{iso_call}");

    // Cross-realm handle isolation still holds.
    let cross_id = client
        .send(
            "script.callFunction",
            json!({
                "functionDeclaration": "(obj) => obj.secret",
                "arguments": [{ "handle": iso_handle }],
                "target": { "context": ctx },
                "awaitPromise": false
            }),
        )
        .await;
    let cross_resp = client.wait_response(cross_id).await;
    assert_eq!(cross_resp["type"], "error", "{cross_resp}");
    assert_eq!(cross_resp["error"], "no such handle", "{cross_resp}");

    // 5. `script.disown` releases handles cleanly despite poisoned `Map.prototype.delete`.
    client
        .call_ok(
            "script.disown",
            json!({ "handles": [main_handle], "target": { "context": ctx } }),
        )
        .await;
    let after_main = client
        .send(
            "script.callFunction",
            json!({
                "functionDeclaration": "(obj) => obj.secret",
                "arguments": [{ "handle": main_handle }],
                "target": { "context": ctx },
                "awaitPromise": false
            }),
        )
        .await;
    let after_main_resp = client.wait_response(after_main).await;
    assert_eq!(
        after_main_resp["error"], "no such handle",
        "{after_main_resp}"
    );

    client
        .call_ok(
            "script.disown",
            json!({ "handles": [iso_handle], "target": { "context": ctx, "sandbox": "iso" } }),
        )
        .await;
    let after_iso = client
        .send(
            "script.callFunction",
            json!({
                "functionDeclaration": "(obj) => obj.secret",
                "arguments": [{ "handle": iso_handle }],
                "target": { "context": ctx, "sandbox": "iso" },
                "awaitPromise": false
            }),
        )
        .await;
    let after_iso_resp = client.wait_response(after_iso).await;
    assert_eq!(
        after_iso_resp["error"], "no such handle",
        "{after_iso_resp}"
    );

    client.call_ok("session.end", json!({})).await;
    client.close().await;
    server.abort();
}
