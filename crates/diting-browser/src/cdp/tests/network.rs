//! `Network.setBlockedURLs` and `setExtraHTTPHeaders`: a blocked URL is
//! never requested, and the headers reach the wire.

use super::*;

/// `/page/{n}` pulls a stylesheet, a script and an image of its number;
/// `/echo` answers with the `x-probe` header it was sent. Every path
/// requested is appended to the log.
///
/// The routes take the whole segment after the slash as their name —
/// `"1.css"`, not `1`. A path parameter is a whole segment; one followed
/// by a suffix (`/sheet/:n.css`) matches `/sheet/1.css` only with `n` as
/// `"1.css"`, and a `u32` extractor answers 400 before the handler runs.
#[derive(Clone, Default)]
struct Site(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl Site {
    fn hits(&self, path: &str) -> usize {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|hit| hit.as_str() == path)
            .count()
    }

    fn log(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

async fn site_page(
    axum::extract::State(site): axum::extract::State<Site>,
    axum::extract::Path(n): axum::extract::Path<u32>,
) -> axum::response::Html<String> {
    site.0.lock().unwrap().push("/page".into());
    axum::response::Html(format!(
        "<html><head><link rel=\"stylesheet\" href=\"/sheet/{n}.css\"></head>\
         <body style=\"margin:0\"><img src=\"/pixel/{n}.png\" width=20 height=20>\
         <div id=s>no</div><script src=\"/script/{n}.js\"></script></body></html>"
    ))
}

async fn site_pixel(
    axum::extract::State(site): axum::extract::State<Site>,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> impl axum::response::IntoResponse {
    site.0.lock().unwrap().push(format!("/pixel/{name}"));
    (
        [(axum::http::header::CONTENT_TYPE, "image/png")],
        PIXEL.to_vec(),
    )
}

async fn site_sheet(
    axum::extract::State(site): axum::extract::State<Site>,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> impl axum::response::IntoResponse {
    site.0.lock().unwrap().push(format!("/sheet/{name}"));
    (
        [(axum::http::header::CONTENT_TYPE, "text/css")],
        "#s{color:rgb(7,8,9)}",
    )
}

async fn site_script(
    axum::extract::State(site): axum::extract::State<Site>,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> impl axum::response::IntoResponse {
    site.0.lock().unwrap().push(format!("/script/{name}"));
    (
        [(axum::http::header::CONTENT_TYPE, "text/javascript")],
        "document.getElementById('s').textContent += 'js'",
    )
}

async fn site_echo(
    axum::extract::State(site): axum::extract::State<Site>,
    headers: axum::http::HeaderMap,
) -> axum::response::Html<String> {
    site.0.lock().unwrap().push("/echo".into());
    let probe = headers
        .get("x-probe")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("none");
    axum::response::Html(format!("<html><body id=b>{probe}</body></html>"))
}

/// Answers, but names another origin than the page's: a CORS refusal
/// whose header is there and wrong.
async fn site_mismatch() -> impl axum::response::IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, "text/plain"),
            (
                axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
                "http://example.test",
            ),
        ],
        "x",
    )
}

/// A 1×1 png.
static PIXEL: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==")
        .expect("1x1 png")
});

fn site() -> (axum::Router, Site) {
    let log = Site::default();
    let router = axum::Router::new()
        .route("/page/{n}", axum::routing::get(site_page))
        .route("/pixel/{name}", axum::routing::get(site_pixel))
        .route("/sheet/{name}", axum::routing::get(site_sheet))
        .route("/script/{name}", axum::routing::get(site_script))
        .route("/echo", axum::routing::get(site_echo))
        .route("/mismatch", axum::routing::get(site_mismatch))
        .with_state(log.clone());
    (router, log)
}

async fn await_hits(site: &Site, path: &str, count: usize) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while site.hits(path) < count {
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    true
}

#[tokio::test]
async fn create_target_loads_its_initial_url_once() {
    let _net = crate::server::test_util::net_env_guard();
    let (router, site) = site();
    let (mut client, addr) = connect(router).await;
    let origin = format!("http://{addr}");
    let created = client
        .run(
            "Target.createTarget",
            json!({ "url": format!("{origin}/page/9") }),
            None,
        )
        .await;
    let target = created["targetId"].as_str().unwrap().to_string();
    assert_eq!(
        site.hits("/page"),
        1,
        "create-time navigation repeated: {:?}",
        site.log()
    );
    client
        .run("Target.closeTarget", json!({ "targetId": target }), None)
        .await;
}

#[tokio::test]
async fn blocked_urls_never_reach_the_wire_and_extra_headers_do() {
    let _net = crate::server::test_util::net_env_guard();
    let (router, site) = site();
    let (mut client, addr) = connect(router).await;
    let origin = format!("http://{addr}");
    let session = page_at(&mut client, 1, &format!("{origin}/page/1")).await;
    let on = Some(session.as_str());
    // The script's text and the stylesheet's colour: what each left on
    // the page.
    let shown = "document.getElementById('s').textContent";
    // The colour needs the style engine, which the `screenshot` feature
    // brings; the wire does not.
    #[cfg(feature = "screenshot")]
    let color = "getComputedStyle(document.getElementById('s')).color";
    for path in ["/sheet/1.css", "/script/1.js"] {
        assert!(
            await_hits(&site, path, 1).await,
            "{path} was never requested: {:?}",
            site.log()
        );
    }
    assert_eq!(client.eval(shown, &session).await, "nojs");
    #[cfg(feature = "screenshot")]
    assert_eq!(client.eval(color, &session).await, "rgb(7, 8, 9)");

    // An image, a stylesheet and a script, blocked: none is requested, and
    // the page shows the two it was to change.
    client.run("Network.enable", json!({}), on).await;
    client
        .run(
            "Network.setBlockedURLs",
            json!({ "urls": ["*/pixel/2.png", "*/script/2.js", "*/sheet/2.css"] }),
            on,
        )
        .await;
    client
        .run(
            "Page.navigate",
            json!({ "url": format!("{origin}/page/2") }),
            on,
        )
        .await;
    let text = client.eval(shown, &session).await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(
        (
            site.hits("/pixel/2.png"),
            site.hits("/sheet/2.css"),
            site.hits("/script/2.js"),
        ),
        (0, 0, 0),
        "a blocked resource was requested: {:?}",
        site.log()
    );
    assert_eq!(text, "no");
    #[cfg(feature = "screenshot")]
    assert_eq!(client.eval(color, &session).await, "rgb(0, 0, 0)");

    // Unblocked, the next page is its whole self.
    client
        .run("Network.setBlockedURLs", json!({ "urls": [] }), on)
        .await;
    client
        .run(
            "Page.navigate",
            json!({ "url": format!("{origin}/page/3") }),
            on,
        )
        .await;
    assert!(
        await_hits(&site, "/script/3.js", 1).await,
        "an unblocked script was not requested: {:?}",
        site.log()
    );
    assert_eq!(client.eval(shown, &session).await, "nojs");
    #[cfg(feature = "screenshot")]
    assert_eq!(client.eval(color, &session).await, "rgb(7, 8, 9)");

    client
        .run(
            "Network.setExtraHTTPHeaders",
            json!({ "headers": { "X-Probe": "sent" } }),
            on,
        )
        .await;
    client
        .run(
            "Page.navigate",
            json!({ "url": format!("{origin}/echo") }),
            on,
        )
        .await;
    assert_eq!(
        client
            .eval("document.getElementById('b').textContent", &session)
            .await,
        "sent"
    );
    client
        .run("Network.setExtraHTTPHeaders", json!({ "headers": {} }), on)
        .await;
    client
        .run(
            "Page.navigate",
            json!({ "url": format!("{origin}/echo?again") }),
            on,
        )
        .await;
    assert_eq!(
        client
            .eval("document.getElementById('b').textContent", &session)
            .await,
        "none"
    );
}

/// What `events` says of `method`: the params of the first such event.
fn event_params<'a>(events: &'a [Value], method: &str) -> Option<&'a Value> {
    events
        .iter()
        .find(|event| event["method"] == method)
        .map(|event| &event["params"])
}

fn position_of(events: &[Value], method: &str) -> Option<usize> {
    events.iter().position(|event| event["method"] == method)
}

#[tokio::test]
async fn a_navigation_is_told_as_its_requests_before_frame_navigated() {
    let _net = crate::server::test_util::net_env_guard();
    let (router, _site) = site();
    let (mut client, addr) = connect(router).await;
    let origin = format!("http://{addr}");
    let (_, session) = open_owned_page(&mut client, 1).await;
    let on = Some(session.as_str());
    client.run("Page.enable", json!({}), on).await;
    client.run("Network.enable", json!({}), on).await;
    client.events.clear();
    let reply = client
        .run(
            "Page.navigate",
            json!({ "url": format!("{origin}/echo") }),
            on,
        )
        .await;
    let events = std::mem::take(&mut client.events);
    let sent = event_params(&events, "Network.requestWillBeSent")
        .unwrap_or_else(|| panic!("no requestWillBeSent in {events:?}"));
    assert_eq!(sent["type"], "Document");
    assert_eq!(sent["request"]["url"], format!("{origin}/echo"));
    assert_eq!(sent["request"]["method"], "GET");
    // Chrome's invariant, and what Playwright's `page.goto` matches the
    // navigation's document by: the document request's id is the loader id.
    assert_eq!(sent["requestId"], reply["loaderId"]);
    assert_eq!(sent["requestId"], sent["loaderId"]);
    let received = event_params(&events, "Network.responseReceived").expect("responseReceived");
    assert_eq!(received["response"]["status"], 200);
    assert_eq!(received["response"]["mimeType"], "text/html");
    assert_eq!(received["requestId"], sent["requestId"]);
    let finished = event_params(&events, "Network.loadingFinished").expect("loadingFinished");
    assert_eq!(finished["requestId"], sent["requestId"]);
    // Playwright looks for the document's request when the frame
    // navigates: it has to be there already.
    let navigated = position_of(&events, "Page.frameNavigated").expect("frameNavigated");
    for method in [
        "Network.requestWillBeSent",
        "Network.responseReceived",
        "Network.loadingFinished",
    ] {
        assert!(
            position_of(&events, method).unwrap() < navigated,
            "{method} came after frameNavigated"
        );
    }
    assert_eq!(sent["loaderId"], received["loaderId"]);
    let navigated_params =
        event_params(&events, "Page.frameNavigated").expect("frameNavigated params");
    assert_eq!(navigated_params["frame"]["loaderId"], sent["requestId"]);
}

#[tokio::test]
async fn a_request_the_page_makes_between_commands_is_pushed() {
    let _net = crate::server::test_util::net_env_guard();
    let (router, site) = site();
    let (mut client, addr) = connect(router).await;
    let origin = format!("http://{addr}");
    let session = page_at(&mut client, 1, &format!("{origin}/echo")).await;
    let on = Some(session.as_str());
    client.run("Network.enable", json!({}), on).await;
    client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "fetch('/echo?later'); 1" }),
            on,
        )
        .await;
    client.events.clear();
    // Nothing is sent from here: the page's own fetch finishes on the
    // idle page, and its rows are pushed.
    let seen = client
        .events_until("Network.loadingFinished", Duration::from_secs(5))
        .await;
    let sent = seen
        .iter()
        .find(|event| {
            event["method"] == "Network.requestWillBeSent"
                && event["params"]["request"]["url"]
                    .as_str()
                    .is_some_and(|url| url.ends_with("/echo?later"))
        })
        .unwrap_or_else(|| panic!("the fetch was not told: {seen:?}; log {:?}", site.log()));
    assert_eq!(sent["params"]["type"], "Fetch");
    assert_eq!(sent["sessionId"], session);
    assert!(position_of(&seen, "Network.responseReceived").is_some());
}

#[tokio::test]
async fn a_session_without_network_is_told_nothing() {
    let _net = crate::server::test_util::net_env_guard();
    let (router, _site) = site();
    let (mut client, addr) = connect(router).await;
    let origin = format!("http://{addr}");
    let (_, session) = open_owned_page(&mut client, 1).await;
    let on = Some(session.as_str());
    client.events.clear();
    client
        .run(
            "Page.navigate",
            json!({ "url": format!("{origin}/echo") }),
            on,
        )
        .await;
    let events = std::mem::take(&mut client.events);
    assert!(
        events.iter().all(|event| !event["method"]
            .as_str()
            .unwrap_or("")
            .starts_with("Network.")),
        "Network events without Network.enable: {events:?}"
    );
}

/// The `requestId` of the response `events` carries for a URL ending in
/// `suffix`.
fn request_id_of(events: &[Value], suffix: &str) -> String {
    events
        .iter()
        .filter(|event| event["method"] == "Network.responseReceived")
        .find(|event| {
            event["params"]["response"]["url"]
                .as_str()
                .is_some_and(|url| url.ends_with(suffix))
        })
        .and_then(|event| event["params"]["requestId"].as_str())
        .unwrap_or_else(|| panic!("no response for {suffix} in {events:?}"))
        .to_string()
}

#[tokio::test]
async fn a_response_body_is_what_the_page_kept_worded_as_chrome_words_it() {
    let _net = crate::server::test_util::net_env_guard();
    let (router, _site) = site();
    let (mut client, addr) = connect(router).await;
    let origin = format!("http://{addr}");
    let (_, session) = open_owned_page(&mut client, 1).await;
    let on = Some(session.as_str());
    client.run("Network.enable", json!({}), on).await;
    client.events.clear();
    client
        .run(
            "Page.navigate",
            json!({ "url": format!("{origin}/echo") }),
            on,
        )
        .await;
    let document = request_id_of(&client.events, "/echo");
    let body = client
        .run(
            "Network.getResponseBody",
            json!({ "requestId": document }),
            on,
        )
        .await;
    assert_eq!(body["base64Encoded"], false);
    assert!(
        body["body"]
            .as_str()
            .unwrap_or("")
            .contains("<body id=b>none</body>"),
        "the document's text: {body}"
    );

    // A script's fetch, text and binary: the binary one is base64.
    client.events.clear();
    client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "fetch('/echo?t').then(r => r.text()); \
                                   fetch('/pixel/1.png').then(r => r.arrayBuffer()); 1" }),
            on,
        )
        .await;
    // Two requests, two ends: what `events_until` takes off the socket is
    // all there is to read them from.
    let mut seen = client
        .events_until("Network.loadingFinished", Duration::from_secs(5))
        .await;
    seen.extend(
        client
            .events_until("Network.loadingFinished", Duration::from_secs(5))
            .await,
    );
    let text_id = request_id_of(&seen, "/echo?t");
    let png_id = request_id_of(&seen, "/pixel/1.png");
    let text = client
        .run(
            "Network.getResponseBody",
            json!({ "requestId": text_id }),
            on,
        )
        .await;
    assert_eq!(text["base64Encoded"], false);
    assert!(text["body"].as_str().unwrap_or("").contains("<body id=b>"));
    let png = client
        .run(
            "Network.getResponseBody",
            json!({ "requestId": png_id }),
            on,
        )
        .await;
    assert_eq!(png["base64Encoded"], true);
    assert!(
        png["body"]
            .as_str()
            .unwrap_or("")
            .starts_with("iVBORw0KGgo")
    );
}

#[tokio::test]
async fn a_response_body_nobody_kept_is_chromes_refusal() {
    let (mut client, _) = connect(axum::Router::new()).await;
    let (_, session) = open_owned_page(&mut client, 1).await;
    let on = Some(session.as_str());
    // Chrome answers an id it never issued the same way before and after
    // `Network.enable`.
    for enabled in [false, true] {
        if enabled {
            client.run("Network.enable", json!({}), on).await;
        }
        for id in ["no-such-request", ""] {
            assert_eq!(
                client
                    .refusal("Network.getResponseBody", json!({ "requestId": id }), on)
                    .await,
                "No resource with given identifier found"
            );
        }
    }
    for params in [json!({}), json!({ "requestId": 5 })] {
        assert_eq!(
            client.invalid("Network.getResponseBody", params, on).await,
            "Invalid parameters"
        );
    }
}

#[tokio::test]
async fn requests_carry_the_fields_chrome_sends_with_them() {
    let _net = crate::server::test_util::net_env_guard();
    let (router, _site) = site();
    let (mut client, addr) = connect(router).await;
    let origin = format!("http://{addr}");
    let (_, session) = open_owned_page(&mut client, 1).await;
    let on = Some(session.as_str());
    client.run("Network.enable", json!({}), on).await;
    client.events.clear();
    client
        .run(
            "Page.navigate",
            json!({ "url": format!("{origin}/echo") }),
            on,
        )
        .await;
    let document = std::mem::take(&mut client.events);
    let sent = event_params(&document, "Network.requestWillBeSent").unwrap();
    assert_eq!(sent["request"]["mixedContentType"], "none");
    assert_eq!(sent["initiator"]["type"], "other");
    let received = event_params(&document, "Network.responseReceived").unwrap();
    assert_eq!(received["response"]["charset"], "utf-8");
    for flag in ["fromDiskCache", "fromServiceWorker", "fromPrefetchCache"] {
        assert_eq!(received["response"][flag], false, "{flag}");
    }
    let finished = event_params(&document, "Network.loadingFinished").unwrap();
    assert_eq!(finished["encodedBodyLength"], finished["encodedDataLength"]);

    client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "fetch('/echo?f'); 1" }),
            on,
        )
        .await;
    let fetched = client
        .events_until("Network.loadingFinished", Duration::from_secs(5))
        .await;
    let sent = event_params(&fetched, "Network.requestWillBeSent").unwrap();
    assert_eq!(sent["initiator"]["type"], "script");
}

/// The `Network.loadingFailed` params that `events_until` collected, for
/// the request whose URL ends in `suffix`.
fn failed_params<'a>(events: &'a [Value], suffix: &str) -> &'a Value {
    let id = events
        .iter()
        .filter(|event| event["method"] == "Network.requestWillBeSent")
        .find(|event| {
            event["params"]["request"]["url"]
                .as_str()
                .is_some_and(|url| url.ends_with(suffix))
        })
        .and_then(|event| event["params"]["requestId"].as_str())
        .unwrap_or_else(|| panic!("no request for {suffix} in {events:?}"));
    events
        .iter()
        .find(|event| {
            event["method"] == "Network.loadingFailed" && event["params"]["requestId"] == id
        })
        .map(|event| &event["params"])
        .unwrap_or_else(|| panic!("{suffix} did not fail: {events:?}"))
}

#[tokio::test]
async fn a_request_that_fails_is_told_in_chromes_words() {
    let _net = crate::server::test_util::net_env_guard();
    let (router, _site) = site();
    let (mut client, addr) = connect(router).await;
    let origin = format!("http://{addr}");
    let session = page_at(&mut client, 1, &format!("{origin}/echo")).await;
    let on = Some(session.as_str());
    client.run("Network.enable", json!({}), on).await;
    client
        .run(
            "Network.setBlockedURLs",
            json!({ "urls": ["*blockme*"] }),
            on,
        )
        .await;
    // A port that was open a moment ago and is closed now.
    let dead = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let expression = format!(
        "fetch('http://127.0.0.1:{dead}/refused').catch(() => 0); \
         fetch('/blockme').catch(() => 0); \
         fetch('http://localhost:{}/echo?cors').catch(() => 0); 1",
        addr.port()
    );
    client.events.clear();
    client
        .run("Runtime.evaluate", json!({ "expression": expression }), on)
        .await;
    let mut seen = Vec::new();
    for _ in 0..3 {
        seen.extend(
            client
                .events_until("Network.loadingFailed", Duration::from_secs(5))
                .await,
        );
    }
    let refused = failed_params(&seen, "/refused");
    assert_eq!(refused["errorText"], "net::ERR_CONNECTION_REFUSED");
    assert_eq!(refused["canceled"], false);
    assert!(refused.get("blockedReason").is_none());

    let blocked = failed_params(&seen, "/blockme");
    assert_eq!(blocked["errorText"], "");
    assert_eq!(blocked["blockedReason"], "inspector");

    let cors = failed_params(&seen, "/echo?cors");
    assert_eq!(cors["errorText"], "net::ERR_FAILED");
    assert_eq!(
        cors["corsErrorStatus"]["corsError"],
        "MissingAllowOriginHeader"
    );
    assert_eq!(cors["corsErrorStatus"]["failedParameter"], "");
}

#[tokio::test]
async fn a_navigation_that_fails_answers_with_a_net_error() {
    let _net = crate::server::test_util::net_env_guard();
    let (mut client, _) = connect(axum::Router::new()).await;
    let (_, session) = open_owned_page(&mut client, 1).await;
    let on = Some(session.as_str());
    let dead = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let reply = client
        .run(
            "Page.navigate",
            json!({ "url": format!("http://127.0.0.1:{dead}/") }),
            on,
        )
        .await;
    assert_eq!(reply["errorText"], "net::ERR_CONNECTION_REFUSED");
}

#[tokio::test]
async fn a_navigation_that_fails_keeps_the_documents_contexts() {
    let _net = crate::server::test_util::net_env_guard();
    let (router, _site) = site();
    let (mut client, addr) = connect(router).await;
    let session = page_at(&mut client, 1, &format!("http://{addr}/echo")).await;
    let on = Some(session.as_str());
    // The document's own context, as the navigation announced it.
    let context = client
        .events
        .iter()
        .rfind(|event| {
            event["method"] == "Runtime.executionContextCreated"
                && event["params"]["context"]["auxData"]["isDefault"] == true
        })
        .map(|event| event["params"]["context"]["id"].as_i64().unwrap())
        .expect("the navigation announced a default context");
    let before = client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "1+1", "contextId": context, "returnByValue": true }),
            on,
        )
        .await;
    assert_eq!(before["result"]["value"], 2, "{before}");
    client
        .run(
            "Fetch.enable",
            json!({ "patterns": [{ "urlPattern": "**/aborted-nav" }] }),
            on,
        )
        .await;
    let nav_id = 777u64;
    client
        .ws
        .send(Message::Text(
            json!({
                "id": nav_id,
                "method": "Page.navigate",
                "params": { "url": format!("http://{addr}/aborted-nav") },
                "sessionId": session,
            })
            .to_string()
            .into(),
        ))
        .await
        .expect("send navigate");
    let paused = client
        .events_until("Fetch.requestPaused", Duration::from_secs(5))
        .await
        .into_iter()
        .find(|ev| ev["method"] == "Fetch.requestPaused")
        .expect("Fetch.requestPaused");
    let req_id = paused["params"]["requestId"].as_str().unwrap().to_string();
    client
        .run(
            "Fetch.failRequest",
            json!({ "requestId": req_id, "errorReason": "Aborted" }),
            on,
        )
        .await;
    let reply = if let Some(pos) = client
        .events
        .iter()
        .position(|f| f.get("id").and_then(|v| v.as_u64()) == Some(nav_id))
    {
        client.events.remove(pos)["result"].clone()
    } else {
        loop {
            let frame = client
                .next_frame(Duration::from_secs(5))
                .await
                .expect("navigate reply");
            if frame.get("id").and_then(|v| v.as_u64()) == Some(nav_id) {
                break frame["result"].clone();
            }
            client.events.push(frame);
        }
    };
    assert_eq!(reply["errorText"], "net::ERR_ABORTED");
    // A navigation aborted before commit (`ERR_ABORTED`, unlike transport
    // failures such as `ERR_CONNECTION_REFUSED` or `ERR_UNSAFE_PORT` which
    // commit `chrome-error://chromewebdata/`) keeps the existing document and
    // its execution contexts.
    let after = client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "1+1", "contextId": context, "returnByValue": true }),
            on,
        )
        .await;
    assert_eq!(after["result"]["value"], 2, "{after}");
}

#[tokio::test]
async fn a_cors_refusal_by_a_wrong_header_names_the_origin_it_allowed() {
    let _net = crate::server::test_util::net_env_guard();
    let (router, _site) = site();
    let (mut client, addr) = connect(router).await;
    let origin = format!("http://{addr}");
    let session = page_at(&mut client, 1, &format!("{origin}/echo")).await;
    let on = Some(session.as_str());
    client.run("Network.enable", json!({}), on).await;
    client.events.clear();
    // `localhost` against the page's `127.0.0.1`: another origin.
    client
        .run(
            "Runtime.evaluate",
            json!({ "expression": format!("fetch('http://localhost:{}/mismatch').catch(() => 0); 1", addr.port()) }),
            on,
        )
        .await;
    let seen = client
        .events_until("Network.loadingFailed", Duration::from_secs(5))
        .await;
    let cors = failed_params(&seen, "/mismatch");
    assert_eq!(cors["errorText"], "net::ERR_FAILED");
    assert_eq!(cors["corsErrorStatus"]["corsError"], "AllowOriginMismatch");
    assert_eq!(
        cors["corsErrorStatus"]["failedParameter"],
        "http://example.test"
    );
}

#[tokio::test]
async fn a_request_to_a_port_a_browser_refuses_never_leaves() {
    let _net = crate::server::test_util::net_env_guard();
    let (router, _site) = site();
    let (mut client, addr) = connect(router).await;
    let origin = format!("http://{addr}");
    let session = page_at(&mut client, 1, &format!("{origin}/echo")).await;
    let on = Some(session.as_str());
    client.run("Network.enable", json!({}), on).await;
    client.events.clear();
    // Port 6000 is on Chrome's list. Nothing listens there, so a request
    // that was sent would be refused (`ERR_CONNECTION_REFUSED`); this one
    // is turned back before a socket is opened.
    client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "fetch('http://127.0.0.1:6000/unsafe').catch(() => 0); 1" }),
            on,
        )
        .await;
    let seen = client
        .events_until("Network.loadingFailed", Duration::from_secs(5))
        .await;
    let failed = failed_params(&seen, "/unsafe");
    assert_eq!(failed["errorText"], "net::ERR_UNSAFE_PORT");
    assert_eq!(failed["canceled"], false);
}

#[tokio::test]
async fn a_navigation_to_a_port_a_browser_refuses_answers_with_unsafe_port() {
    let _net = crate::server::test_util::net_env_guard();
    let (mut client, _) = connect(axum::Router::new()).await;
    let (_, session) = open_owned_page(&mut client, 1).await;
    let on = Some(session.as_str());
    let reply = client
        .run(
            "Page.navigate",
            json!({ "url": "http://127.0.0.1:6000/" }),
            on,
        )
        .await;
    assert_eq!(reply["errorText"], "net::ERR_UNSAFE_PORT");
}

/// A server that does what its path says once it has the request — the
/// same one `reset-probe.cjs` put to Chrome: `/empty` closes, `/reset`
/// resets, `/shortfin` and `/shortrst` send 3 of a declared 100 body
/// bytes and then close or reset, `/chunkcut` ends inside a chunked body,
/// and `/doc` is an ordinary page.
async fn misbehaving_site() -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_string();
                let line = request.lines().next().unwrap_or("").to_string();
                let reset = |sock: &tokio::net::TcpStream| {
                    // SO_LINGER 0 turns the close into a reset. The deprecation is
                    // about blocking the thread on drop; these sockets are test-local.
                    #[allow(deprecated)]
                    let _ = sock.set_linger(Some(Duration::ZERO));
                };
                if line.contains("/doc") {
                    let body = "<!doctype html><body>x</body>";
                    let _ = sock
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\n\
                                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                                body.len()
                            )
                            .as_bytes(),
                        )
                        .await;
                } else if line.contains("/reset") {
                    reset(&sock);
                } else if line.contains("/shortfin") || line.contains("/shortrst") {
                    let _ = sock
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\n\
                              content-length: 100\r\n\r\nabc",
                        )
                        .await;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    if line.contains("/shortrst") {
                        reset(&sock);
                    }
                } else if line.contains("/chunkcut") {
                    let _ = sock
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\n\
                              transfer-encoding: chunked\r\n\r\n3\r\nabc\r\n",
                        )
                        .await;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                // `/empty`: the socket is dropped unanswered.
            });
        }
    });
    port
}

#[tokio::test]
async fn a_connection_that_goes_wrong_is_told_as_chrome_tells_it() {
    let _net = crate::server::test_util::net_env_guard();
    let origin = format!("http://127.0.0.1:{}", misbehaving_site().await);
    let (mut client, _) = connect(axum::Router::new()).await;
    let session = page_at(&mut client, 1, &format!("{origin}/doc")).await;
    let on = Some(session.as_str());
    client.run("Network.enable", json!({}), on).await;
    // Chrome 158's answer to each (`reset-probe.cjs`, `run-reset.log`).
    for (path, chrome) in [
        ("empty", "net::ERR_EMPTY_RESPONSE"),
        ("reset", "net::ERR_CONNECTION_RESET"),
        ("shortfin", "net::ERR_CONTENT_LENGTH_MISMATCH"),
        ("shortrst", "net::ERR_CONNECTION_RESET"),
        ("chunkcut", "net::ERR_INCOMPLETE_CHUNKED_ENCODING"),
    ] {
        client.events.clear();
        client
            .run(
                "Runtime.evaluate",
                json!({ "expression": format!("fetch('{origin}/{path}').then(r => r.text()).catch(() => 0); 1") }),
                on,
            )
            .await;
        let seen = client
            .events_until("Network.loadingFailed", Duration::from_secs(5))
            .await;
        let failed = failed_params(&seen, &format!("/{path}"));
        assert_eq!(failed["errorText"], chrome, "{path}");
    }
}

#[tokio::test]
async fn a_navigation_to_a_server_that_hangs_up_answers_as_chrome_does() {
    let _net = crate::server::test_util::net_env_guard();
    let origin = format!("http://127.0.0.1:{}", misbehaving_site().await);
    let (mut client, _) = connect(axum::Router::new()).await;
    let (_, session) = open_owned_page(&mut client, 1).await;
    let on = Some(session.as_str());
    for (path, chrome) in [
        ("empty", "net::ERR_EMPTY_RESPONSE"),
        ("reset", "net::ERR_CONNECTION_RESET"),
    ] {
        let reply = client
            .run(
                "Page.navigate",
                json!({ "url": format!("{origin}/{path}") }),
                on,
            )
            .await;
        assert_eq!(reply["errorText"], chrome, "{path}");
    }
}

#[tokio::test]
async fn a_navigation_that_fails_is_told_as_a_document_request_that_failed() {
    let _net = crate::server::test_util::net_env_guard();
    let (mut client, _) = connect(axum::Router::new()).await;
    let (_, session) = open_owned_page(&mut client, 1).await;
    let on = Some(session.as_str());
    client.run("Network.enable", json!({}), on).await;
    let dead = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let url = format!("http://127.0.0.1:{dead}/x");
    client.events.clear();
    let reply = client.run("Page.navigate", json!({ "url": url }), on).await;
    assert_eq!(reply["errorText"], "net::ERR_CONNECTION_REFUSED");
    // Chrome 158 (`failnav-probe.cjs`): the document's request, with the
    // loader the navigation answered, then its failure.
    let events = std::mem::take(&mut client.events);
    let sent = event_params(&events, "Network.requestWillBeSent")
        .unwrap_or_else(|| panic!("no requestWillBeSent in {events:?}"));
    assert_eq!(sent["type"], "Document");
    assert_eq!(sent["request"]["url"], url);
    assert_eq!(sent["loaderId"], reply["loaderId"]);
    assert_eq!(sent["frameId"], reply["frameId"]);
    let failed = event_params(&events, "Network.loadingFailed").expect("loadingFailed");
    assert_eq!(failed["type"], "Document");
    assert_eq!(failed["errorText"], "net::ERR_CONNECTION_REFUSED");
    assert_eq!(failed["canceled"], false);
    assert_eq!(failed["requestId"], sent["requestId"]);
    assert!(
        position_of(&events, "Network.requestWillBeSent")
            < position_of(&events, "Network.loadingFailed")
    );
    // No response came, so none is told.
    assert!(position_of(&events, "Network.responseReceived").is_none());
}

#[tokio::test]
async fn a_link_the_page_follows_by_itself_is_a_navigation_the_socket_sees() {
    let _net = crate::server::test_util::net_env_guard();
    let (router, _site) = site();
    let router = router
        .route(
            "/linkpage",
            axum::routing::get(|| async {
                axum::response::Html("<html><body id=one><a id=l href='/two'>go</a></body></html>")
            }),
        )
        .route(
            "/two",
            axum::routing::get(|| async {
                axum::response::Html("<html><body id=two>two</body></html>")
            }),
        );
    let (mut client, addr) = connect(router).await;
    let origin = format!("http://{addr}");
    let session = page_at(&mut client, 1, &format!("{origin}/linkpage")).await;
    let on = Some(session.as_str());
    client.run("Page.enable", json!({}), on).await;
    client.run("Network.enable", json!({}), on).await;
    client.events.clear();
    client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "document.getElementById('l').click(); 1" }),
            on,
        )
        .await;
    // Nothing is sent from here: the click queued a navigation, and the
    // session follows it. Chrome 158 (`clicknav-probe.cjs`): the document's
    // request, then the frame's navigation, both of the new loader.
    let seen = client
        .events_until("Page.frameNavigated", Duration::from_secs(8))
        .await;
    let sent = seen
        .iter()
        .find(|event| {
            event["method"] == "Network.requestWillBeSent"
                && event["params"]["type"] == "Document"
                && event["params"]["request"]["url"]
                    .as_str()
                    .is_some_and(|url| url.ends_with("/two"))
        })
        .unwrap_or_else(|| panic!("the followed link was not told: {seen:?}"));
    let navigated = seen
        .iter()
        .find(|event| event["method"] == "Page.frameNavigated")
        .expect("the navigation was told");
    assert_eq!(navigated["params"]["frame"]["url"], format!("{origin}/two"));
    assert_eq!(
        sent["params"]["loaderId"],
        navigated["params"]["frame"]["loaderId"]
    );
    assert!(
        position_of(&seen, "Network.requestWillBeSent") < position_of(&seen, "Page.frameNavigated")
    );
    // And the document really is the new one — not just `location`.
    assert_eq!(
        client
            .eval("document.body && document.body.id", &session)
            .await,
        "two"
    );
}

#[tokio::test]
async fn a_move_inside_the_document_is_told_as_one() {
    let _net = crate::server::test_util::net_env_guard();
    let (router, _site) = site();
    let router = router.route(
        "/spa",
        axum::routing::get(|| async { axum::response::Html("<html><body id=one>x</body></html>") }),
    );
    let (mut client, addr) = connect(router).await;
    let origin = format!("http://{addr}");
    let session = page_at(&mut client, 1, &format!("{origin}/spa")).await;
    let on = Some(session.as_str());
    client.run("Page.enable", json!({}), on).await;
    // Chrome 158 (`spa-probe.cjs`): loading starts, the frame says where it
    // is and how it got there, loading stops; no new document.
    for (expression, path, kind) in [
        (
            "history.pushState({a: 1}, '', '/pushed'); 1",
            "/pushed",
            "historyApi",
        ),
        (
            "history.replaceState({a: 2}, '', '/replaced'); 1",
            "/replaced",
            "historyApi",
        ),
        ("location.hash = '#frag'; 1", "/replaced#frag", "fragment"),
    ] {
        client.events.clear();
        client
            .run("Runtime.evaluate", json!({ "expression": expression }), on)
            .await;
        let seen = client
            .events_until("Page.navigatedWithinDocument", Duration::from_secs(5))
            .await;
        let moved = event_params(&seen, "Page.navigatedWithinDocument")
            .unwrap_or_else(|| panic!("{expression}: not told in {seen:?}"));
        assert_eq!(moved["url"], format!("{origin}{path}"), "{expression}");
        assert_eq!(moved["navigationType"], kind, "{expression}");
        assert_eq!(
            moved["frameId"], seen[0]["params"]["frameId"],
            "{expression}"
        );
        assert_eq!(
            seen[0]["method"], "Page.frameStartedLoading",
            "{expression}"
        );
        // The document is the same one: its body is still the first's.
        assert_eq!(
            client.eval("document.body.id", &session).await,
            "one",
            "{expression}"
        );
    }
}

#[tokio::test]
async fn a_session_without_page_is_told_no_moves() {
    let _net = crate::server::test_util::net_env_guard();
    let (router, _site) = site();
    let router = router.route(
        "/spa",
        axum::routing::get(|| async { axum::response::Html("<html><body id=one>x</body></html>") }),
    );
    let (mut client, addr) = connect(router).await;
    let origin = format!("http://{addr}");
    let session = page_at(&mut client, 1, &format!("{origin}/spa")).await;
    let on = Some(session.as_str());
    client.events.clear();
    client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "history.pushState({}, '', '/quiet'); 1" }),
            on,
        )
        .await;
    // Let the idle pump see it, then look: nothing was said.
    let _ = client
        .events_until("Page.navigatedWithinDocument", Duration::from_secs(2))
        .await;
    let heard: Vec<String> = client
        .events
        .iter()
        .map(|event| event["method"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(
        heard.iter().all(|method| !method.starts_with("Page.")),
        "Page events without Page.enable: {heard:?}"
    );
}

#[tokio::test]
async fn stepping_back_and_forward_across_documents_really_does_and_is_told() {
    let _net = crate::server::test_util::net_env_guard();
    let (router, _site) = site();
    let router = router
        .route(
            "/one",
            axum::routing::get(|| async {
                axum::response::Html("<html><body id=one>1</body></html>")
            }),
        )
        .route(
            "/two",
            axum::routing::get(|| async {
                axum::response::Html("<html><body id=two>2</body></html>")
            }),
        );
    let (mut client, addr) = connect(router).await;
    let origin = format!("http://{addr}");
    let session = page_at(&mut client, 1, &format!("{origin}/one")).await;
    let on = Some(session.as_str());
    client.run("Page.enable", json!({}), on).await;
    client.run("Network.enable", json!({}), on).await;
    client
        .run(
            "Page.navigate",
            json!({ "url": format!("{origin}/two") }),
            on,
        )
        .await;
    // Chrome 158 (`histjump-probe.cjs`): the step is served from where the
    // browser kept the document, so the frame navigates and nothing is
    // requested.
    for (expression, path, body) in [
        ("history.back(); 1", "/one", "one"),
        ("history.forward(); 1", "/two", "two"),
    ] {
        client.events.clear();
        client
            .run("Runtime.evaluate", json!({ "expression": expression }), on)
            .await;
        let seen = client
            .events_until("Page.frameNavigated", Duration::from_secs(8))
            .await;
        let navigated = event_params(&seen, "Page.frameNavigated")
            .unwrap_or_else(|| panic!("{expression}: not told in {seen:?}"));
        assert_eq!(
            navigated["frame"]["url"],
            format!("{origin}{path}"),
            "{expression}"
        );
        assert!(
            position_of(&seen, "Network.requestWillBeSent").is_none(),
            "{expression}: a history step requests nothing: {seen:?}"
        );
        // The document really is the one stepped to — not just `location`.
        assert_eq!(
            client.eval("document.body.id", &session).await,
            body,
            "{expression}"
        );
    }
}

#[tokio::test]
async fn a_document_write_in_a_timer_rewrites_the_document_and_is_told() {
    let _net = crate::server::test_util::net_env_guard();
    let (router, _site) = site();
    let router = router.route(
        "/wpage",
        axum::routing::get(|| async { axum::response::Html("<html><body>orig</body></html>") }),
    );
    let (mut client, addr) = connect(router).await;
    let origin = format!("http://{addr}");
    let session = page_at(&mut client, 1, &format!("{origin}/wpage")).await;
    let on = Some(session.as_str());
    client.run("Page.enable", json!({}), on).await;
    client
        .run(
            "Page.setLifecycleEventsEnabled",
            json!({ "enabled": true }),
            on,
        )
        .await;
    client.events.clear();
    client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "setTimeout(() => { document.write('<div id=rw>rw</div>'); document.close(); }, 50); 1" }),
            on,
        )
        .await;
    // Nothing is sent from here: the timer's write is a document rewrite,
    // whose DOMContentLoaded and load fire again, as a browser's do.
    let seen = client
        .events_until("Page.loadEventFired", Duration::from_secs(6))
        .await;
    assert!(
        event_params(&seen, "Page.domContentEventFired").is_some(),
        "the rewrite's DOMContentLoaded was not told: {seen:?}"
    );
    assert!(
        seen.iter()
            .any(|event| event["method"] == "Page.lifecycleEvent"
                && event["params"]["name"] == "load"),
        "the rewrite's load lifecycle was not told: {seen:?}"
    );
    // And the document really is the written one — the old content is gone.
    assert_eq!(
        client.eval("document.body.innerHTML", &session).await,
        "<div id=\"rw\">rw</div>"
    );
}

#[tokio::test]
async fn a_redirected_navigation_is_told_hop_by_hop() {
    let _net = crate::server::test_util::net_env_guard();
    let (router, _site) = site();
    let router = router
        .route(
            "/hop1",
            axum::routing::get(|| async {
                axum::response::Response::builder()
                    .status(301)
                    .header("location", "/hop2")
                    .body(axum::body::Body::empty())
                    .unwrap()
            }),
        )
        .route(
            "/hop2",
            axum::routing::get(|| async {
                axum::response::Response::builder()
                    .status(302)
                    .header("location", "/dest")
                    .body(axum::body::Body::empty())
                    .unwrap()
            }),
        )
        .route(
            "/dest",
            axum::routing::get(|| async {
                axum::response::Html("<html><body id=dest>dest</body></html>")
            }),
        );
    let (mut client, addr) = connect(router).await;
    let origin = format!("http://{addr}");
    let (_, session) = open_owned_page(&mut client, 1).await;
    let on = Some(session.as_str());
    client.run("Network.enable", json!({}), on).await;
    client.run("Page.enable", json!({}), on).await;
    client.events.clear();
    client
        .run(
            "Page.navigate",
            json!({ "url": format!("{origin}/hop1") }),
            on,
        )
        .await;
    // Chrome 158 (`redir-probe.cjs`): one `requestWillBeSent` per hop under
    // one requestId, each hop after the first carrying the response that
    // sent it onward, and only the final hop answering.
    let seen = std::mem::take(&mut client.events);
    let hops: Vec<&serde_json::Value> = seen
        .iter()
        .filter(|event| {
            event["method"] == "Network.requestWillBeSent" && event["params"]["type"] == "Document"
        })
        .collect();
    assert_eq!(hops.len(), 3, "one frame per hop: {seen:?}");
    let urls: Vec<&str> = hops
        .iter()
        .map(|event| event["params"]["request"]["url"].as_str().unwrap())
        .collect();
    assert_eq!(
        urls,
        [
            format!("{origin}/hop1"),
            format!("{origin}/hop2"),
            format!("{origin}/dest")
        ]
    );
    let ids: Vec<&str> = hops
        .iter()
        .map(|event| event["params"]["requestId"].as_str().unwrap())
        .collect();
    assert!(
        ids.windows(2).all(|pair| pair[0] == pair[1]),
        "one id: {ids:?}"
    );
    assert!(hops[0]["params"].get("redirectResponse").is_none());
    assert_eq!(hops[1]["params"]["redirectResponse"]["status"], 301);
    assert_eq!(
        hops[1]["params"]["redirectResponse"]["url"],
        format!("{origin}/hop1")
    );
    assert_eq!(hops[2]["params"]["redirectResponse"]["status"], 302);
    assert_eq!(
        hops[2]["params"]["redirectResponse"]["url"],
        format!("{origin}/hop2")
    );
    // Only the final hop answers, and the frame navigates to where it landed.
    let responses: Vec<&serde_json::Value> = seen
        .iter()
        .filter(|event| {
            event["method"] == "Network.responseReceived" && event["params"]["type"] == "Document"
        })
        .collect();
    assert_eq!(responses.len(), 1, "{seen:?}");
    assert_eq!(responses[0]["params"]["response"]["status"], 200);
    let navigated = event_params(&seen, "Page.frameNavigated").expect("frameNavigated");
    assert_eq!(navigated["frame"]["url"], format!("{origin}/dest"));
}

#[tokio::test]
async fn service_worker_intercepts_fetch_until_bypassed_by_cdp() {
    let _net = crate::server::test_util::net_env_guard();
    let router = axum::Router::new()
        .route(
            "/v2/t2a/swpage",
            axum::routing::get(|| async {
                axum::response::Html(
                    r#"<!doctype html><html><body><script>
                    window.__swReady = false;
                    navigator.serviceWorker.register('/v2/t2a/sw.js', { scope: '/v2/t2a/' })
                        .then(() => navigator.serviceWorker.ready)
                        .then(() => {
                            const poll = () => {
                                if (navigator.serviceWorker.controller) {
                                    window.__swReady = true;
                                } else {
                                    setTimeout(poll, 10);
                                }
                            };
                            poll();
                        });
                    </script></body></html>"#,
                )
            }),
        )
        .route(
            "/v2/t2a/sw.js",
            axum::routing::get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "application/javascript")],
                    r#"
                    self.addEventListener('install', (e) => { self.skipWaiting(); });
                    self.addEventListener('activate', (e) => { e.waitUntil(self.clients.claim()); });
                    self.addEventListener('fetch', (e) => {
                        const u = new URL(e.request.url);
                        if (u.pathname === '/v2/t2a/sw-probe') {
                            e.respondWith(new Response('SW:hit-sw-probe', {
                                headers: { 'Content-Type': 'text/plain' }
                            }));
                        }
                    });
                    "#,
                )
            }),
        )
        .route(
            "/v2/t2a/sw-probe",
            axum::routing::get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "text/plain")],
                    "SERVER:hit-sw-probe",
                )
            }),
        )
        .route(
            "/v2/t2a/page2",
            axum::routing::get(|| async {
                axum::response::Html("<!doctype html><html><body>page2</body></html>")
            }),
        );

    let (mut client, addr) = connect(router).await;
    let origin = format!("http://{addr}");
    let (_, session) = open_owned_page(&mut client, 1).await;
    let on = Some(session.as_str());
    client.run("Network.enable", json!({}), on).await;
    client.run("Page.enable", json!({}), on).await;
    client
        .run(
            "Page.navigate",
            json!({ "url": format!("{origin}/v2/t2a/swpage") }),
            on,
        )
        .await;

    let ready = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": "new Promise((res) => { const t = () => window.__swReady ? res('ready') : setTimeout(t, 10); t(); })",
                "awaitPromise": true,
                "returnByValue": true,
            }),
            on,
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(ready, json!("ready"));

    let sw_hit = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": "fetch('/v2/t2a/sw-probe').then(r => r.text())",
                "awaitPromise": true,
                "returnByValue": true,
            }),
            on,
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(sw_hit, json!("SW:hit-sw-probe"));

    client
        .run(
            "Network.setBypassServiceWorker",
            json!({ "bypass": true }),
            on,
        )
        .await;
    let bypassed = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": "fetch('/v2/t2a/sw-probe?nc=1').then(r => r.text())",
                "awaitPromise": true,
                "returnByValue": true,
            }),
            on,
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(bypassed, json!("SERVER:hit-sw-probe"));

    client
        .run(
            "Network.setBypassServiceWorker",
            json!({ "bypass": false }),
            on,
        )
        .await;
    let restored = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": "fetch('/v2/t2a/sw-probe?nc=2').then(r => r.text())",
                "awaitPromise": true,
                "returnByValue": true,
            }),
            on,
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(restored, json!("SW:hit-sw-probe"));

    client
        .run(
            "Page.navigate",
            json!({ "url": format!("{origin}/v2/t2a/page2") }),
            on,
        )
        .await;
    let across_nav = client
        .run(
            "Runtime.evaluate",
            json!({
                "expression": "fetch('/v2/t2a/sw-probe?nc=3').then(r => r.text()).then(b => [Boolean(navigator.serviceWorker.controller), b])",
                "awaitPromise": true,
                "returnByValue": true,
            }),
            on,
        )
        .await["result"]["value"]
        .clone();
    assert_eq!(across_nav, json!([true, "SW:hit-sw-probe"]));
}

#[tokio::test]
async fn round49_client_redirect_and_sequential_fetches_emit_unique_cdp_request_ids() {
    let app = axum::Router::new()
        .route(
            "/hop",
            axum::routing::get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    "<!doctype html><meta http-equiv=\"refresh\" content=\"0;url=/land\">\
                     <script>fetch('/api?hop=1').then(r => r.text());</script>",
                )
            }),
        )
        .route(
            "/land",
            axum::routing::get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    "<!doctype html><title>Landed</title>\
                     <script>fetch('/api?hop=2').then(r => r.text());</script><h1>ok</h1>",
                )
            }),
        )
        .route("/api", axum::routing::get(|| async { "ok" }));
    let (mut client, addr) = connect(app).await;
    let origin = format!("http://{addr}");
    let (_, session) = open_owned_page(&mut client, 1).await;
    let on = Some(session.as_str());
    client.run("Page.enable", json!({}), on).await;
    client.run("Network.enable", json!({}), on).await;
    client.events.clear();

    let nav = client
        .run(
            "Page.navigate",
            json!({ "url": format!("{origin}/hop") }),
            on,
        )
        .await;
    let loader_id = nav["loaderId"].as_str().unwrap_or("").to_string();
    assert!(!loader_id.is_empty(), "expected loaderId on nav: {nav}");

    // Second navigation to verify cross-navigation uniqueness too.
    client
        .run(
            "Page.navigate",
            json!({ "url": format!("{origin}/land") }),
            on,
        )
        .await;

    let mut state: std::collections::HashMap<String, &'static str> =
        std::collections::HashMap::new();
    let mut violations: Vec<String> = Vec::new();
    for ev in &client.events {
        let method = ev["method"].as_str().unwrap_or("");
        if !method.starts_with("Network.") {
            continue;
        }
        let Some(rid) = ev["params"]["requestId"].as_str() else {
            continue;
        };
        let prev = state.get(rid).copied();
        match method {
            "Network.requestWillBeSent" => {
                if matches!(prev, Some("finished" | "failed")) {
                    violations.push(format!("{rid}: requestWillBeSent after {prev:?}"));
                }
                state.insert(rid.to_string(), "sent");
            }
            "Network.responseReceived" => {
                if prev.is_none() || matches!(prev, Some("finished" | "failed")) {
                    violations.push(format!("{rid}: responseReceived after {prev:?}"));
                }
                state.insert(rid.to_string(), "response");
            }
            "Network.loadingFinished" => {
                if prev.is_none() || matches!(prev, Some("finished" | "failed")) {
                    violations.push(format!("{rid}: loadingFinished after {prev:?}"));
                }
                state.insert(rid.to_string(), "finished");
            }
            "Network.loadingFailed" => {
                if prev.is_none() || matches!(prev, Some("finished" | "failed")) {
                    violations.push(format!("{rid}: loadingFailed after {prev:?}"));
                }
                state.insert(rid.to_string(), "failed");
            }
            _ => {}
        }
    }
    assert!(
        violations.is_empty(),
        "CDP Network.* requestId ordering violations: {violations:#?}"
    );
}
