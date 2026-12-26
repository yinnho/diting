//! Navigation, load events and Input.
//!
//! Every row was read off Chrome 158 first. What is not pinned on purpose:
//! the exact `net::ERR_*` a failed navigation gets beyond the refused
//! connection (`tests/network.rs` pins that one) — and anything `Input` does to the
//! page: the key and pointer events are the next batch's, so only what the
//! commands answer is held here.

use super::*;

/// The keys of a JSON object, sorted — this workspace's `serde_json` does
/// not keep the order they were written in.
fn sorted_keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value
        .as_object()
        .map(|object| object.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    keys
}

/// `Page.navigate`'s receipt has exactly these keys — nothing more.
#[tokio::test]
async fn navigate_answers_with_its_receipt() {
    let (mut client, session) = bridge("about:blank").await;
    let on = Some(session.as_str());
    for url in ["about:blank", "  about:blank  ", "data:text/html,hi"] {
        let reply = client.run("Page.navigate", json!({ "url": url }), on).await;
        assert_eq!(
            sorted_keys(&reply),
            ["frameId", "isDownload", "loaderId"],
            "{url}"
        );
        assert_eq!(reply["isDownload"], json!(false), "{url}");
    }

    // A navigation that fails still answers — with a `net::ERR_*` as
    // `errorText`. `foo://bar` fails offline; which name Chrome gives it
    // (`ERR_UNKNOWN_URL_SCHEME`) is not read here, so it is the catch-all.
    let reply = client
        .run("Page.navigate", json!({ "url": "foo://bar" }), on)
        .await;
    assert_eq!(
        sorted_keys(&reply),
        ["errorText", "frameId", "isDownload", "loaderId"]
    );
    assert!(
        reply["errorText"]
            .as_str()
            .is_some_and(|text| text.starts_with("net::ERR_")),
        "{reply}"
    );
}

/// What is no URL at all is refused in Chrome's words.
#[tokio::test]
async fn navigate_refuses_what_is_no_url() {
    let (mut client, session) = bridge("about:blank").await;
    let on = Some(session.as_str());
    // `""` and `"not a url"` are pinned in `tests/protocol.rs` already.
    for url in ["http://", "//", "http://[::1", "#y"] {
        assert_eq!(
            client
                .refusal("Page.navigate", json!({ "url": url }), on)
                .await,
            "Cannot navigate to invalid URL",
            "{url}"
        );
    }
}

/// `Page.reload` answers `{}`, and the document really loads again: what
/// the page set is gone, and its own script ran once more.
#[tokio::test]
async fn reload_loads_the_document_again() {
    let page = "data:text/html,<script>window.loads=(window.loads||0)+1</script>";
    let (mut client, session) = bridge(page).await;
    let on = Some(session.as_str());
    client.run("Page.enable", json!({}), on).await;
    assert_eq!(client.eval("window.loads", &session).await, json!(1));
    client
        .run(
            "Runtime.evaluate",
            json!({ "expression": "window.marker = 41" }),
            on,
        )
        .await;

    for params in [json!({}), json!({ "ignoreCache": true })] {
        client.run("Page.reload", params, on).await;
        let heard = client
            .events_until("Page.loadEventFired", Duration::from_secs(10))
            .await;
        assert!(!heard.is_empty(), "the reload loaded nothing");
        assert_eq!(client.eval("window.marker", &session).await, Value::Null);
        // A reload is a fresh window: the page's own script ran once more.
        assert_eq!(client.eval("window.loads", &session).await, json!(1));
        client
            .run(
                "Runtime.evaluate",
                json!({ "expression": "window.marker = 41" }),
                on,
            )
            .await;
    }
}

/// With no dialog up, `Page.handleJavaScriptDialog` is `-32602` — the
/// `{accept: true}` half is pinned in `tests/protocol.rs`.
#[tokio::test]
async fn a_dialog_that_is_not_there_is_said_so() {
    let (mut client, session) = bridge("about:blank").await;
    let on = Some(session.as_str());
    assert_eq!(
        client
            .invalid(
                "Page.handleJavaScriptDialog",
                json!({ "accept": false, "promptText": "x" }),
                on,
            )
            .await,
        "No dialog is showing"
    );
}

/// The `Input` commands' parameters are read as Chrome reads them — the
/// kinds of every declared field, before what the engine would do with
/// them. What the events do to the page is not pinned here.
#[tokio::test]
async fn input_parameters_are_read_as_chrome_reads_them() {
    let (mut client, session) = bridge("about:blank").await;
    let on = Some(session.as_str());
    let invalid = |message: &str| Err((-32602, message.to_string()));
    let bad = || invalid("Invalid parameters");
    let ok = || Ok(json!({}));
    let mouse = "Input.dispatchMouseEvent";
    let key = "Input.dispatchKeyEvent";
    // (method, params, what Chrome answered) — the params are the probe's
    // own: every positioned mouse row carries x:1, y:2.
    let moved = |extra: Value| {
        let mut p = json!({ "type": "mouseMoved", "x": 1, "y": 2 });
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        p
    };
    let pressed = |extra: Value| {
        let mut p = json!({ "type": "mousePressed", "x": 1, "y": 2 });
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        p
    };
    let wheeled = |extra: Value| {
        let mut p = json!({ "type": "mouseWheel", "x": 1, "y": 2 });
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        p
    };
    let down = |extra: Value| {
        let mut p = json!({ "type": "keyDown" });
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        p
    };
    for (method, params, expected) in [
        (mouse, json!({}), bad()),
        (mouse, json!({ "type": "bogus" }), bad()),
        (mouse, json!({ "type": 5 }), bad()),
        (mouse, json!({ "type": null }), bad()),
        (mouse, json!({ "type": "mouseMoved" }), bad()),
        (mouse, json!({ "type": "mouseMoved", "x": 1 }), bad()),
        (
            mouse,
            json!({ "type": "mouseMoved", "x": "1", "y": 2 }),
            bad(),
        ),
        (
            mouse,
            json!({ "type": "mouseMoved", "x": 1, "y": null }),
            bad(),
        ),
        (mouse, moved(json!({ "x": 1.5, "y": 2.5 })), ok()),
        (mouse, moved(json!({ "x": 1e30, "y": 2 })), ok()),
        (mouse, pressed(json!({})), ok()),
        (
            mouse,
            pressed(json!({ "button": "bogus" })),
            invalid("Invalid mouse button"),
        ),
        (mouse, pressed(json!({ "button": 5 })), bad()),
        (mouse, pressed(json!({ "button": null })), bad()),
        (mouse, pressed(json!({ "clickCount": "1" })), bad()),
        (mouse, pressed(json!({ "clickCount": null })), bad()),
        (mouse, pressed(json!({ "clickCount": -1 })), ok()),
        (mouse, pressed(json!({ "clickCount": 1.5 })), bad()),
        (mouse, pressed(json!({ "buttons": "x" })), bad()),
        (mouse, pressed(json!({ "buttons": null })), bad()),
        (mouse, pressed(json!({ "modifiers": "x" })), bad()),
        (mouse, pressed(json!({ "modifiers": null })), bad()),
        (mouse, pressed(json!({ "modifiers": 1.5 })), bad()),
        (
            mouse,
            wheeled(json!({})),
            invalid("'deltaX' and 'deltaY' are expected for mouseWheel event"),
        ),
        (mouse, wheeled(json!({ "deltaX": "x" })), bad()),
        (mouse, wheeled(json!({ "deltaY": null })), bad()),
        (mouse, moved(json!({ "timestamp": "x" })), bad()),
        (mouse, moved(json!({ "pointerType": 5 })), bad()),
        (mouse, moved(json!({ "pointerType": "bogus" })), ok()),
        (mouse, moved(json!({ "force": "x" })), bad()),
        (mouse, moved(json!({ "tangentialPressure": null })), bad()),
        (mouse, moved(json!({ "twist": 1.5 })), bad()),
        (mouse, moved(json!({ "tilt": 1.5 })), ok()),
        (mouse, moved(json!({ "id": null })), ok()),
        (mouse, moved(json!({ "id": "5" })), ok()),
        ("Input.insertText", json!({}), bad()),
        ("Input.insertText", json!({ "text": 5 }), bad()),
        ("Input.insertText", json!({ "text": null }), bad()),
        ("Input.insertText", json!({ "text": "" }), ok()),
        (key, json!({}), bad()),
        (
            key,
            json!({ "type": "bogus" }),
            invalid("Unexpected event type 'bogus'"),
        ),
        (key, json!({ "type": 5 }), bad()),
        (key, json!({ "type": null }), bad()),
        (key, json!({ "type": "keyDown" }), ok()),
        (key, json!({ "type": "rawKeyDown" }), ok()),
        (key, json!({ "type": "char" }), ok()),
        (key, json!({ "type": "keyUp" }), ok()),
        (key, down(json!({ "key": 5 })), bad()),
        (key, down(json!({ "key": null })), bad()),
        (key, down(json!({ "text": 5 })), bad()),
        (key, down(json!({ "text": null })), bad()),
        (key, down(json!({ "code": 5 })), bad()),
        (key, down(json!({ "modifiers": "x" })), bad()),
        (key, down(json!({ "modifiers": null })), bad()),
        (key, down(json!({ "windowsVirtualKeyCode": "1" })), bad()),
        (key, down(json!({ "autoRepeat": "x" })), bad()),
        (key, down(json!({ "location": 9 })), ok()),
        (key, down(json!({ "location": 1.5 })), bad()),
        (key, down(json!({ "location": "0" })), bad()),
        (key, down(json!({ "key": "a", "commands": "x" })), bad()),
        (key, down(json!({ "key": "a", "editCommands": {} })), ok()),
        (key, down(json!({ "key": "a", "editCommands": [5] })), ok()),
        (key, down(json!({ "key": "a", "unmodifiedText": 5 })), bad()),
        (
            key,
            down(json!({ "key": "a", "nativeVirtualKeyCode": 1.5 })),
            bad(),
        ),
        (key, down(json!({ "key": "a", "keepRawText": "x" })), ok()),
        (key, down(json!({ "key": "a", "isKeypad": "x" })), bad()),
        (key, down(json!({ "key": "a", "isSystemKey": null })), bad()),
        (key, down(json!({ "key": "a", "markAsFallback": 5 })), ok()),
        (key, down(json!({ "key": "a", "text": null })), bad()),
    ] {
        let label = format!("{method} {params}");
        assert_eq!(client.ask(method, params, on).await, expected, "{label}");
    }
}

/// The shapes a key event takes all answer `{}` — what the events do is the
/// next batch's. Two will not read: a `windowsVirtualKeyCode` past int32,
/// and `commands` given a string.
#[tokio::test]
async fn key_events_take_their_shapes_as_chrome_takes_them() {
    let (mut client, session) = bridge("about:blank").await;
    let on = Some(session.as_str());
    let key = |params: Value| ("Input.dispatchKeyEvent", params);
    for (_, params) in [
        key(json!({ "type": "keyDown" })),
        key(json!({ "type": "keyDown", "key": "a" })),
        key(json!({ "type": "keyDown", "code": "KeyA" })),
        key(json!({ "type": "keyDown", "windowsVirtualKeyCode": 65 })),
        key(json!({ "type": "keyDown", "code": "KeyA", "windowsVirtualKeyCode": 65 })),
        key(json!({ "type": "keyDown", "key": "a", "code": "KeyA" })),
        key(json!({ "type": "keyDown", "key": "a", "windowsVirtualKeyCode": 65 })),
        key(json!({ "type": "keyDown", "key": "a", "code": "KeyA", "windowsVirtualKeyCode": 65 })),
        key(json!({ "type": "keyUp", "code": "KeyA", "windowsVirtualKeyCode": 65 })),
        key(json!({ "type": "keyUp", "key": "a" })),
        key(json!({ "type": "rawKeyDown", "code": "KeyA", "windowsVirtualKeyCode": 65 })),
        key(json!({ "type": "char", "text": "a" })),
        key(json!({ "type": "char", "key": "a", "text": "a" })),
        key(json!({ "type": "keyDown", "text": "a" })),
        key(json!({ "type": "keyDown", "text": "" })),
        key(json!({ "type": "keyDown", "unmodifiedText": "a" })),
        key(json!({ "type": "keyDown", "text": "ab" })),
        key(json!({ "type": "keyDown", "text": "\n" })),
        key(json!({ "type": "keyDown", "location": 9, "key": "a" })),
        key(json!({ "type": "keyDown", "code": "Space", "windowsVirtualKeyCode": 32 })),
        key(json!({ "type": "keyDown", "code": "Space" })),
        key(json!({ "type": "keyDown", "windowsVirtualKeyCode": 32 })),
        key(json!({ "type": "keyDown", "text": " " })),
        key(json!({ "type": "keyUp", "code": "Space", "windowsVirtualKeyCode": 32 })),
        key(json!({ "type": "rawKeyDown", "windowsVirtualKeyCode": 32 })),
        key(json!({ "type": "keyDown", "code": "Enter", "windowsVirtualKeyCode": 13 })),
        key(json!({ "type": "keyDown", "code": "bogus", "key": "a" })),
        key(json!({ "type": "keyDown", "windowsVirtualKeyCode": -1 })),
    ] {
        let label = params.to_string();
        assert_eq!(
            client.ask("Input.dispatchKeyEvent", params, on).await,
            Ok(json!({})),
            "{label}"
        );
    }
    for params in [
        json!({ "type": "keyDown", "windowsVirtualKeyCode": 1e30 }),
        json!({ "type": "keyDown", "key": "a", "commands": "selectAll" }),
    ] {
        assert_eq!(
            client
                .ask("Input.dispatchKeyEvent", params.clone(), on)
                .await,
            Err((-32602, "Invalid parameters".to_string())),
            "{params}"
        );
    }
}

/// Key events reach the page as KeyboardEvents on the focused element, in
/// Chrome's order (`key-probe.cjs`, Chrome 158): keyDown with a text is
/// keydown, keypress, the insertion and its input; rawKeyDown only the
/// keydown; a char is keypress plus insertion with no keydown at all.
#[tokio::test]
async fn key_events_reach_the_page_as_keyboard_events() {
    let (mut client, session) = bridge(
        "data:text/html,<input id=inp><script>        window.log = [];        const inp = document.getElementById('inp');        inp.focus();        for (const k of ['keydown', 'keypress', 'input', 'keyup']) {            inp.addEventListener(k, (e) => {                const key = e instanceof KeyboardEvent ? e.key : '-';                const code = e instanceof KeyboardEvent ? e.code : '-';                window.log.push(k + ':' + key + ':' + code + (e instanceof KeyboardEvent ? '/' + e.keyCode + '/' + e.charCode + '/' + e.which : ''));            }, true);        }        </script>",
    )
    .await;
    let on = Some(session.as_str());
    // KeyDown carrying the text — the full printable sequence.
    for params in [
        json!({ "type": "keyDown", "key": "a", "code": "KeyA", "text": "a", "windowsVirtualKeyCode": 65 }),
        json!({ "type": "keyUp", "key": "a", "code": "KeyA", "windowsVirtualKeyCode": 65 }),
        json!({ "type": "rawKeyDown", "key": "Enter", "code": "Enter" }),
        json!({ "type": "keyUp", "key": "Enter", "code": "Enter" }),
        json!({ "type": "char", "text": "b", "key": "b" }),
    ] {
        assert_eq!(
            client.ask("Input.dispatchKeyEvent", params, on).await,
            Ok(json!({}))
        );
    }
    let log = client.eval("window.log.join('|')", &session).await;
    assert_eq!(
        log,
        "keydown:a:KeyA/65/0/65|keypress:a:KeyA/97/97/97|input:-:-|keyup:a:KeyA/65/0/65|keydown:Enter:Enter/0/0/0|keyup:Enter:Enter/0/0/0|keypress:b:/98/98/98|input:-:-",
        "the event order Chrome 158 showed, verbatim — the char press carries no code"
    );
    assert_eq!(
        client
            .eval("document.getElementById('inp').value", &session)
            .await,
        "ab"
    );
}

/// Ctrl/Meta+A still selects the focused field's contents — and the keydown
/// reaches the page now.
#[tokio::test]
async fn control_a_selects_and_reaches_the_page() {
    let (mut client, session) = bridge(
        "data:text/html,<input id=inp value=hello><script>        window.downs = 0;        const inp = document.getElementById('inp');        inp.focus();        inp.addEventListener('keydown', (e) => {            if (e.key.toLowerCase() === 'a' && e.ctrlKey) window.downs += 1;        });        </script>",
    )
    .await;
    let on = Some(session.as_str());
    assert_eq!(
        client
            .ask(
                "Input.dispatchKeyEvent",
                json!({ "type": "keyDown", "key": "a", "code": "KeyA", "modifiers": 2 }),
                on
            )
            .await,
        Ok(json!({}))
    );
    assert_eq!(client.eval("window.downs", &session).await, 1);
    assert_eq!(
        client
            .eval(
                "const inp = document.getElementById('inp'); inp.selectionStart + '/' + inp.selectionEnd",
                &session
            )
            .await,
        "0/5"
    );
}

/// `Page.setInterceptFileChooserDialog(true)` delivers `Page.fileChooserOpened`
/// via the native V8 slot drain (zero extra `EvalPrivileged` round-trip) when
/// clicking `<input type=file>`.
#[tokio::test]
async fn file_chooser_event_fires_via_native_drain_without_extra_actor_roundtrip() {
    let (mut client, session) = bridge(
        "data:text/html,<style>*{margin:0;padding:0}</style><input id=f type=file multiple style='display:block;width:200px;height:60px'>",
    )
    .await;
    let on = Some(session.as_str());
    let _ = client.run("Page.enable", json!({}), on).await;
    let _ = client
        .run(
            "Page.setInterceptFileChooserDialog",
            json!({ "enabled": true }),
            on,
        )
        .await;
    let _ = client
        .ask(
            "Input.dispatchMouseEvent",
            json!({ "type": "mousePressed", "x": 40, "y": 20, "button": "left", "clickCount": 1 }),
            on,
        )
        .await;
    let (reply, events) = client
        .with_events(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseReleased", "x": 40, "y": 20, "button": "left", "clickCount": 1 }),
            on,
        )
        .await;
    assert_eq!(reply, json!({}));
    let fc = events
        .iter()
        .find(|ev| ev["method"] == "Page.fileChooserOpened")
        .expect("Page.fileChooserOpened must fire on file input click");
    assert_eq!(fc["params"]["mode"], "selectMultiple");
    assert!(
        fc["params"]["backendNodeId"].as_i64().unwrap_or(0) > 0,
        "expected positive backendNodeId, got {fc}"
    );
}

/// Clicking a slow link while `Page.setInterceptFileChooserDialog(true)` is
/// armed (Playwright's default) must reply immediately from
/// `Input.dispatchMouseEvent` rather than blocking behind `post_command_flush`'s
/// asynchronous navigation fetch.
#[tokio::test]
async fn mouse_click_on_slow_link_does_not_block_behind_navigation() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let _net = crate::server::test_util::net_env_guard();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let is_slow = req.starts_with("GET /slow ");
                let body = if is_slow {
                    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                    "<!doctype html><title>LandedSlow</title><h1>slow-ok</h1>"
                } else {
                    "<!doctype html><style>*{margin:0;padding:0}</style><a id=lnk href='/slow' style='display:block;width:240px;height:80px'>Go</a>"
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let (mut client, session) = bridge(&format!("http://127.0.0.1:{port}/")).await;
    let on = Some(session.as_str());
    let _ = client.run("Page.enable", json!({}), on).await;
    let _ = client
        .run(
            "Page.setInterceptFileChooserDialog",
            json!({ "enabled": true }),
            on,
        )
        .await;
    let _ = client
        .ask(
            "Input.dispatchMouseEvent",
            json!({ "type": "mousePressed", "x": 50, "y": 30, "button": "left", "clickCount": 1 }),
            on,
        )
        .await;
    let t0 = std::time::Instant::now();
    let res = client
        .ask(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseReleased", "x": 50, "y": 30, "button": "left", "clickCount": 1 }),
            on,
        )
        .await;
    let click_ms = t0.elapsed().as_millis();
    assert_eq!(res, Ok(json!({})));
    assert!(
        click_ms < 800,
        "Input.dispatchMouseEvent blocked for {click_ms}ms behind 1200ms link navigation"
    );
    assert_eq!(client.eval("document.title", &session).await, "LandedSlow");
    server.abort();
}

/// Playwright's `Locator.click` sends `Runtime.callFunctionOn("(h) => h.stop()")`
/// immediately after `Input.dispatchMouseEvent(mouseReleased)` to tear down its
/// hit-target interceptor. That call must execute on the outgoing document
/// without waiting behind a slow link navigation's HTTP fetch, while subsequent
/// navigation still lands on the destination document.
#[tokio::test]
async fn post_click_call_function_on_does_not_block_behind_slow_navigation() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let _net = crate::server::test_util::net_env_guard();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let is_slow = req.starts_with("GET /slow2 ");
                let body = if is_slow {
                    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                    "<!doctype html><title>LandedSlow2</title><h1>slow2-ok</h1>"
                } else {
                    "<!doctype html><style>*{margin:0;padding:0}</style><a id=lnk href='/slow2' style='display:block;width:240px;height:80px'>Go</a>"
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let (mut client, session) = bridge(&format!("http://127.0.0.1:{port}/")).await;
    let on = Some(session.as_str());
    let _ = client.run("Page.enable", json!({}), on).await;
    let _ = client
        .run(
            "Page.setInterceptFileChooserDialog",
            json!({ "enabled": true }),
            on,
        )
        .await;
    let handle = handle_of(&mut client, &session, "({ stop: () => 'stopped' })").await;
    let _ = client
        .ask(
            "Input.dispatchMouseEvent",
            json!({ "type": "mousePressed", "x": 50, "y": 30, "button": "left", "clickCount": 1 }),
            on,
        )
        .await;
    let t0 = std::time::Instant::now();
    let _ = client
        .run(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseReleased", "x": 50, "y": 30, "button": "left", "clickCount": 1 }),
            on,
        )
        .await;
    let stop_reply = client
        .run(
            "Runtime.callFunctionOn",
            json!({
                "objectId": handle,
                "functionDeclaration": "function() { return this.stop(); }",
                "returnByValue": true
            }),
            on,
        )
        .await;
    let _ = client
        .run("Runtime.releaseObject", json!({ "objectId": handle }), on)
        .await;
    let _ = client.run("Page.enable", json!({}), on).await;
    let total_ms = t0.elapsed().as_millis();
    assert_eq!(stop_reply["result"]["value"], "stopped");
    assert!(
        total_ms < 800,
        "post-click CallOn + ReleaseObject + Page.enable blocked for {total_ms}ms behind 1200ms link navigation"
    );
    assert_eq!(client.eval("document.title", &session).await, "LandedSlow2");
    server.abort();
}

fn parked_head_script_site(delay_ms: std::sync::Arc<std::sync::atomic::AtomicU64>) -> axum::Router {
    axum::Router::new()
        .route(
            "/index.html",
            axum::routing::get(|| async {
                (
                    [(axum::http::header::CACHE_CONTROL, "no-store")],
                    axum::response::Html(
                        "<!doctype html><html><head>\
                         <title>ParkedHeadScript</title>\
                         <link rel='stylesheet' href='/app.css'>\
                         <script src='/driver.js'></script>\
                         </head>\
                         <body onload=\"window.__onloadFired = (window.__onloadFired || 0) + 1\">\
                         <main id='content'>hello</main>\
                         </body></html>",
                    ),
                )
            }),
        )
        .route(
            "/app.css",
            axum::routing::get(|| async {
                (
                    [
                        (axum::http::header::CONTENT_TYPE, "text/css; charset=utf-8"),
                        (axum::http::header::CACHE_CONTROL, "no-store"),
                    ],
                    "body { color: #111; }",
                )
            }),
        )
        .route(
            "/driver.js",
            axum::routing::get(move || {
                let delay_ms = delay_ms.clone();
                async move {
                    let ms = delay_ms.load(std::sync::atomic::Ordering::Relaxed);
                    if ms > 0 {
                        tokio::time::sleep(Duration::from_millis(ms)).await;
                    }
                    (
                        [
                            (
                                axum::http::header::CONTENT_TYPE,
                                "application/javascript; charset=utf-8",
                            ),
                            (axum::http::header::CACHE_CONTROL, "no-store"),
                        ],
                        "window.__driverRan = true;",
                    )
                }
            }),
        )
}

fn assert_nav_lifecycle_order(events: &[Value], label: &str) {
    let nav_idx = events
        .iter()
        .position(|ev| ev["method"] == "Page.frameNavigated")
        .unwrap_or_else(|| panic!("{label}: missing Page.frameNavigated in {events:?}"));
    let dcl_fired_idx = events
        .iter()
        .position(|ev| ev["method"] == "Page.domContentEventFired")
        .unwrap_or_else(|| panic!("{label}: missing Page.domContentEventFired in {events:?}"));
    let dcl_lc_idx = events
        .iter()
        .position(|ev| {
            ev["method"] == "Page.lifecycleEvent" && ev["params"]["name"] == "DOMContentLoaded"
        })
        .unwrap_or_else(|| {
            panic!("{label}: missing Page.lifecycleEvent(DOMContentLoaded) in {events:?}")
        });
    let load_fired_idx = events
        .iter()
        .position(|ev| ev["method"] == "Page.loadEventFired")
        .unwrap_or_else(|| panic!("{label}: missing Page.loadEventFired in {events:?}"));
    let load_lc_idx = events
        .iter()
        .position(|ev| ev["method"] == "Page.lifecycleEvent" && ev["params"]["name"] == "load")
        .unwrap_or_else(|| panic!("{label}: missing Page.lifecycleEvent(load) in {events:?}"));
    let stopped_idx = events
        .iter()
        .position(|ev| ev["method"] == "Page.frameStoppedLoading")
        .unwrap_or_else(|| panic!("{label}: missing Page.frameStoppedLoading in {events:?}"));

    assert!(
        nav_idx < dcl_fired_idx,
        "{label}: Page.frameNavigated ({nav_idx}) must precede Page.domContentEventFired ({dcl_fired_idx}): {events:?}"
    );
    assert!(
        nav_idx < dcl_lc_idx,
        "{label}: Page.frameNavigated ({nav_idx}) must precede DOMContentLoaded lifecycle ({dcl_lc_idx}): {events:?}"
    );
    assert!(
        nav_idx < load_fired_idx,
        "{label}: Page.frameNavigated ({nav_idx}) must precede Page.loadEventFired ({load_fired_idx}): {events:?}"
    );
    assert!(
        nav_idx < load_lc_idx,
        "{label}: Page.frameNavigated ({nav_idx}) must precede load lifecycle ({load_lc_idx}): {events:?}"
    );
    assert!(
        nav_idx < stopped_idx,
        "{label}: Page.frameNavigated ({nav_idx}) must precede Page.frameStoppedLoading ({stopped_idx}): {events:?}"
    );
    assert!(
        dcl_fired_idx < load_fired_idx && dcl_lc_idx < load_lc_idx && load_lc_idx < stopped_idx,
        "{label}: expected DCL -> load -> frameStoppedLoading order: {events:?}"
    );

    let nav_loader = events[nav_idx]["params"]["frame"]["loaderId"]
        .as_str()
        .unwrap_or("");
    assert!(
        !nav_loader.is_empty(),
        "{label}: Page.frameNavigated missing loaderId"
    );
    assert_eq!(
        events[dcl_lc_idx]["params"]["loaderId"].as_str(),
        Some(nav_loader),
        "{label}: DOMContentLoaded loaderId mismatch"
    );
    assert_eq!(
        events[load_lc_idx]["params"]["loaderId"].as_str(),
        Some(nav_loader),
        "{label}: load loaderId mismatch"
    );
}

/// A fast loopback document with `<link rel="stylesheet">`, a classic blocking
/// `<script src="/driver.js">` in `<head>` (triggering `park_if_parser_blocked`),
/// and `<body onload="...">` must always deliver `Page.frameNavigated` strictly
/// before `DOMContentLoaded`, `load`, and `Page.frameStoppedLoading` — including
/// when `referrer` triggers temporary extra-header restoration.
#[tokio::test]
async fn parked_head_script_emits_frame_navigated_strictly_before_lifecycle_events() {
    let _net = crate::server::test_util::net_env_guard();
    let delay_ms = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(15));
    let (mut client, addr) = connect(parked_head_script_site(delay_ms.clone())).await;
    let (_, session) = open_owned_page(&mut client, 1).await;
    let on = Some(session.as_str());
    client.run("Page.enable", json!({}), on).await;
    client
        .run(
            "Page.setLifecycleEventsEnabled",
            json!({ "enabled": true }),
            on,
        )
        .await;

    let url = format!("http://{addr}/index.html");
    for (step, (ms, referrer)) in [
        (15u64, None),
        (2, None),
        (0, None),
        (15, Some(format!("http://{addr}/from-ref"))),
        (0, Some(format!("http://{addr}/from-ref-fast"))),
    ]
    .into_iter()
    .enumerate()
    {
        delay_ms.store(ms, std::sync::atomic::Ordering::Relaxed);
        client.events.clear();
        let mut params = json!({ "url": format!("{url}?step={step}") });
        if let Some(ref r) = referrer {
            params["referrer"] = json!(r);
        }
        let t0 = std::time::Instant::now();
        let reply = client.run("Page.navigate", params, on).await;
        let events = client
            .events_until("Page.frameStoppedLoading", Duration::from_secs(5))
            .await;
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "step={step} ms={ms}: navigation stalled"
        );
        let label = format!(
            "navigate step={step} delay_ms={ms} referrer={}",
            referrer.is_some()
        );
        assert_nav_lifecycle_order(&events, &label);
        let nav_loader = events
            .iter()
            .find(|ev| ev["method"] == "Page.frameNavigated")
            .and_then(|ev| ev["params"]["frame"]["loaderId"].as_str());
        assert_eq!(
            reply["loaderId"].as_str(),
            nav_loader,
            "{label}: reply loaderId mismatch"
        );
        assert_eq!(
            client
                .eval(
                    "window.__driverRan === true && window.__onloadFired === 1",
                    &session
                )
                .await,
            json!(true),
            "{label}: driver script and body onload must both execute"
        );
    }
}

/// `Page.reload` on a parked `<head><script src="/driver.js">` page restores
/// temporary cache-control headers after `NavigateCdp` returns; `DOMContentLoaded`
/// and `load` must never be silently dropped by `parser_tail_settled` and must
/// arrive strictly after `Page.frameNavigated`.
#[tokio::test]
async fn reload_parked_head_script_delivers_dcl_and_load_after_frame_navigated() {
    let _net = crate::server::test_util::net_env_guard();
    let delay_ms = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(15));
    let (mut client, addr) = connect(parked_head_script_site(delay_ms.clone())).await;
    let (_, session) = open_owned_page(&mut client, 1).await;
    let on = Some(session.as_str());
    client.run("Page.enable", json!({}), on).await;
    client
        .run(
            "Page.setLifecycleEventsEnabled",
            json!({ "enabled": true }),
            on,
        )
        .await;

    let url = format!("http://{addr}/index.html");
    client.events.clear();
    client.run("Page.navigate", json!({ "url": url }), on).await;
    let initial_events = client
        .events_until("Page.frameStoppedLoading", Duration::from_secs(5))
        .await;
    assert_nav_lifecycle_order(&initial_events, "initial load before reload");

    for (step, (ms, params)) in [
        (15u64, json!({})),
        (2, json!({})),
        (0, json!({})),
        (15, json!({ "ignoreCache": true })),
        (2, json!({ "ignoreCache": true })),
        (0, json!({ "ignoreCache": true })),
    ]
    .into_iter()
    .enumerate()
    {
        delay_ms.store(ms, std::sync::atomic::Ordering::Relaxed);
        client
            .run(
                "Runtime.evaluate",
                json!({ "expression": "window.__staleMarker = 1" }),
                on,
            )
            .await;
        client.events.clear();
        let t0 = std::time::Instant::now();
        let reply = client.run("Page.reload", params.clone(), on).await;
        assert_eq!(reply, json!({}));
        let events = client
            .events_until("Page.frameStoppedLoading", Duration::from_secs(5))
            .await;
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "reload step={step} ms={ms}: stalled waiting for load"
        );
        let label = format!("reload step={step} delay_ms={ms} params={params}");
        assert_nav_lifecycle_order(&events, &label);
        assert_eq!(
            client.eval("window.__staleMarker", &session).await,
            Value::Null,
            "{label}: reload must create a fresh document"
        );
        assert_eq!(
            client
                .eval(
                    "window.__driverRan === true && window.__onloadFired === 1",
                    &session
                )
                .await,
            json!(true),
            "{label}: driver script and body onload must both execute on reload"
        );
    }
}
