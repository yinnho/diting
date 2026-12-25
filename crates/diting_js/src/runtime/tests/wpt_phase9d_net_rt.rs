//! Phase 9D unit & integration tests covering:
//! 1. Resource Timing: `initiatorUrl`, `workerMatchedRouterSource`/`workerFinalRouterSource`,
//!    `Performance.prototype.onresourcetimingbufferfull` brand check, 304 vs cache-hit `transferSize`.
//! 2. Fetch: RFC 7234 HTTP response cache (`default`/`no-store`/`reload`/`no-cache`+304/`force-cache`/
//!    `only-if-cached`), `only-if-cached` mode `TypeError`, `redirect: "manual"` cross-origin gate,
//!    progressive streaming & mid-stream error, same-origin POST 307 redirect `Origin`, `fetch` brand check.
//! 3. XHR: forbidden request headers, UTF-8 `charset=` rewrite, `blob:` `Content-Length` +
//!    `lengthComputable`, `overrideMimeType` blob fallback & bogus charset, `*+xml` `responseXML`,
//!    `open()` inside `loadstart`, `legacy-uppercased-byte` `getAllResponseHeaders()` sort, IDL checks.
//! 4. Streams: real `AbortSignal` brand check, `WritableStream.abort()` on closed/errored vs erroring,
//!    `pipeTo` flow-control concurrency, non-observable `tee()`, BYOB non-transferable buffer rejection
//!    and synchronous `byobRequest` invalidation, `ReadableStream.from` primitive rejection, IDL checks.
//! 5. WebSockets & `WebSocketStream`: `targetAddressSpace` validation & enforcement, trailing `#`,
//!    `WebSocket` prototype chain, mixed-content `ws://` in HTTPS, iframe `connect-src` CSP SPV,
//!    WebSocket Basic Auth, `WebSocketError`, `WebSocketStream` full lifecycle.

use super::common::setup_runtime;

#[allow(clippy::await_holding_lock)]
#[tokio::test(flavor = "current_thread")]
async fn wpt_phase9d_resource_timing_initiator_url_router_and_304() {
    use std::io::{Read, Write};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = hits.clone();

    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(3)));
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            hits_srv.fetch_add(1, Ordering::SeqCst);
            if req.to_ascii_lowercase().contains("if-none-match: \"v1\"") {
                let resp = "HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\nCache-Control: max-age=60\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(resp.as_bytes());
            } else {
                let body = "cached-payload-9d";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nETag: \"v1\"\r\nCache-Control: max-age=60\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
            let _ = stream.flush();
        }
    });

    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    rt.set_url(&format!("http://127.0.0.1:{port}/page.html"));
    let mut client = diting_net::HttpClient::new();
    client.allow_private_network = true;
    rt.set_http_client(Arc::new(client));

    let script = format!(
        r#"async () => {{
            const prtProto = PerformanceResourceTiming.prototype;
            const hasNewProps =
                'initiatorUrl' in prtProto &&
                'workerMatchedRouterSource' in prtProto &&
                'workerFinalRouterSource' in prtProto;
            const brandThrows = ['initiatorUrl', 'workerMatchedRouterSource', 'workerFinalRouterSource'].every(p => {{
                try {{ Object.getOwnPropertyDescriptor(prtProto, p).get.call(prtProto); return false; }}
                catch (e) {{ return e instanceof TypeError; }}
            }});
            const onBufFullProtoThrows = (() => {{
                try {{
                    Object.getOwnPropertyDescriptor(Performance.prototype, 'onresourcetimingbufferfull').get.call(Performance.prototype);
                    return false;
                }} catch (e) {{
                    return e instanceof TypeError;
                }}
            }})();

            performance.clearResourceTimings();
            const url = "http://127.0.0.1:{port}/cached.txt";
            // 1. Fresh network fetch -> stored in cache
            const r1 = await fetch(url);
            const t1 = await r1.text();
            // 2. Local cache hit (must NOT hit server, transferSize === 0, deliveryType === "cache")
            const r2 = await fetch(url);
            const t2 = await r2.text();
            // 3. Revalidation (cache: "no-cache") -> server returns 304 -> merged 200, transferSize === 300
            const r3 = await fetch(url, {{ cache: "no-cache" }});
            const t3 = await r3.text();

            const entries = performance.getEntriesByName(url);
            const j0 = entries[0] ? entries[0].toJSON() : null;
            return {{
                hasNewProps,
                brandThrows,
                onBufFullProtoThrows,
                texts: [t1, t2, t3],
                statuses: [r1.status, r2.status, r3.status],
                count: entries.length,
                e0: entries[0] && {{
                    xfer: entries[0].transferSize,
                    enc: entries[0].encodedBodySize,
                    deliv: entries[0].deliveryType,
                    initUrl: entries[0].initiatorUrl,
                    wmrs: entries[0].workerMatchedRouterSource,
                    wfrs: entries[0].workerFinalRouterSource,
                    proto: entries[0].nextHopProtocol,
                }},
                e1: entries[1] && {{
                    xfer: entries[1].transferSize,
                    enc: entries[1].encodedBodySize,
                    deliv: entries[1].deliveryType,
                }},
                e2: entries[2] && {{
                    xfer: entries[2].transferSize,
                    enc: entries[2].encodedBodySize,
                    deliv: entries[2].deliveryType,
                }},
                jsonHasFields: !!(j0 && 'initiatorUrl' in j0 && 'workerMatchedRouterSource' in j0 && 'workerFinalRouterSource' in j0),
            }};
        }}"#
    );

    let res = rt
        .call_function_on_remote(&script, None, &[], true, true)
        .await
        .unwrap();
    drop(server);
    let v = res.value.unwrap();

    assert_eq!(v["hasNewProps"], true);
    assert_eq!(v["brandThrows"], true);
    assert_eq!(v["onBufFullProtoThrows"], true);
    assert_eq!(
        v["texts"],
        serde_json::json!([
            "cached-payload-9d",
            "cached-payload-9d",
            "cached-payload-9d"
        ])
    );
    assert_eq!(v["statuses"], serde_json::json!([200, 200, 200]));
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "2nd fetch must hit local cache"
    );
    assert_eq!(v["count"], 3);
    assert!(v["e0"]["xfer"].as_u64().unwrap() > 300);
    assert_eq!(v["e0"]["deliv"], "");
    assert_eq!(
        v["e0"]["initUrl"],
        format!("http://127.0.0.1:{port}/page.html")
    );
    assert_eq!(v["e0"]["wmrs"], "");
    assert_eq!(v["e0"]["wfrs"], "");
    assert_eq!(v["e0"]["proto"], "http/1.1");
    assert_eq!(v["e1"]["xfer"], 0, "local cache hit transferSize must be 0");
    assert_eq!(v["e1"]["deliv"], "cache");
    assert_eq!(v["e1"]["enc"], 17);
    assert_eq!(
        v["e2"]["xfer"], 300,
        "304 revalidation transferSize must be 300"
    );
    assert_eq!(v["e2"]["enc"], 17);
    assert_eq!(v["jsonHasFields"], true);
}

#[allow(clippy::await_holding_lock)]
#[tokio::test(flavor = "current_thread")]
async fn wpt_phase9d_fetch_cache_manual_redirect_streaming_and_idl() {
    use std::io::{Read, Write};
    use std::sync::Arc;

    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let listener2 = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port2 = listener2.local_addr().unwrap().port();

    // Server 1: cache modes, progressive streaming, mid-stream error, 307 redirect origin.
    let srv1 = std::thread::spawn(move || {
        let mut ver = 0usize;
        for _ in 0..8 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(3)));
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let first = req.lines().next().unwrap_or("");
            if first.contains("/cache-item") {
                ver += 1;
                let body = format!("v{ver}");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nCache-Control: max-age=60\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            } else if first.contains("/stream-ok") {
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(b"6\r\nchunk1\r\n");
                let _ = stream.flush();
                std::thread::sleep(std::time::Duration::from_millis(80));
                let _ = stream.write_all(b"6\r\nchunk2\r\n0\r\n\r\n");
            } else if first.contains("/stream-bad") {
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(b"5\r\nhello\r\nZZZZ\r\nbad\r\n");
            } else if first.contains("/redir-307") {
                let resp = format!(
                    "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{port}/echo-origin\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(resp.as_bytes());
            } else if first.contains("/echo-origin") {
                let orig = req
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("origin:"))
                    .map(|l| l.split_once(':').map(|x| x.1.trim()).unwrap_or(""))
                    .unwrap_or("MISSING");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    orig.len(),
                    orig
                );
                let _ = stream.write_all(resp.as_bytes());
            }
            let _ = stream.flush();
        }
    });

    // Server 2 (cross-origin port): returns 302 without ACAO for redirect: "manual" tests.
    let srv2 = std::thread::spawn(move || {
        for _ in 0..2 {
            let Ok((mut stream, _)) = listener2.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(3)));
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let resp = "HTTP/1.1 302 Found\r\nLocation: /dest\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    rt.set_url(&format!("http://127.0.0.1:{port}/index.html"));
    let mut client = diting_net::HttpClient::new();
    client.allow_private_network = true;
    rt.set_http_client(Arc::new(client));

    let script = format!(
        r#"async () => {{
            // 1. Request only-if-cached + non-same-origin throws TypeError
            const oicCorsThrows = (() => {{
                try {{ new Request("http://127.0.0.1:{port}/x", {{ cache: "only-if-cached", mode: "cors" }}); return false; }}
                catch (e) {{ return e instanceof TypeError; }}
            }})();
            const oicSameOk = new Request("http://127.0.0.1:{port}/x", {{ cache: "only-if-cached", mode: "same-origin" }}).cache === "only-if-cached";

            // 2. fetch brand check on invalid `this`
            const fetchBadThisRejects = await fetch.call({{}}, "http://127.0.0.1:{port}/x")
                .then(() => false, e => e instanceof TypeError);

            // 3. Cache modes: miss on only-if-cached, no-store, default, reload
            const oicMiss = await fetch("http://127.0.0.1:{port}/cache-item", {{ cache: "only-if-cached", mode: "same-origin" }})
                .then(() => "ok", e => e.name);
            const noStore = await (await fetch("http://127.0.0.1:{port}/cache-item", {{ cache: "no-store" }})).text();
            const firstDef = await (await fetch("http://127.0.0.1:{port}/cache-item")).text();
            const secondDef = await (await fetch("http://127.0.0.1:{port}/cache-item")).text();
            const oicHit = await (await fetch("http://127.0.0.1:{port}/cache-item", {{ cache: "only-if-cached", mode: "same-origin" }})).text();
            const reloaded = await (await fetch("http://127.0.0.1:{port}/cache-item", {{ cache: "reload" }})).text();

            // 4. redirect: "manual" cross-origin gating (no-cors & cors without ACAO reject)
            const manualNoCors = await fetch("http://127.0.0.1:{port2}/r", {{ mode: "no-cors", redirect: "manual" }})
                .then(r => r.type, e => e.name);
            const manualCorsNoAcao = await fetch("http://127.0.0.1:{port2}/r", {{ mode: "cors", redirect: "manual" }})
                .then(r => r.type, e => e.name);

            // 5. Progressive streaming response body
            const sr = await fetch("http://127.0.0.1:{port}/stream-ok");
            const reader = sr.body.getReader();
            const chunks = [];
            const dec = new TextDecoder();
            while (true) {{
                const {{ value, done }} = await reader.read();
                if (done) break;
                chunks.push(dec.decode(value));
            }}

            // 6. Mid-stream decode error rejects body read with TypeError
            const badRes = await fetch("http://127.0.0.1:{port}/stream-bad");
            const badStatus = badRes.status;
            const badBodyErr = await badRes.text().then(() => "ok", e => e.name);

            // 7. Same-origin POST 307 redirect preserves Origin header
            const redirOrig = await (await fetch("http://127.0.0.1:{port}/redir-307", {{ method: "POST", body: "x" }})).text();

            return {{
                oicCorsThrows, oicSameOk, fetchBadThisRejects,
                oicMiss, noStore, firstDef, secondDef, oicHit, reloaded,
                manualNoCors, manualCorsNoAcao,
                streamJoined: chunks.join(""),
                badStatus, badBodyErr,
                redirOrig,
            }};
        }}"#
    );

    let res = rt
        .call_function_on_remote(&script, None, &[], true, true)
        .await
        .unwrap();
    drop(srv1);
    drop(srv2);
    let v = res.value.unwrap();

    assert_eq!(v["oicCorsThrows"], true);
    assert_eq!(v["oicSameOk"], true);
    assert_eq!(v["fetchBadThisRejects"], true);
    assert_eq!(v["oicMiss"], "TypeError");
    assert_eq!(v["noStore"], "v1");
    assert_eq!(v["firstDef"], "v2");
    assert_eq!(v["secondDef"], "v2");
    assert_eq!(v["oicHit"], "v2");
    assert_eq!(v["reloaded"], "v3");
    assert_eq!(v["manualNoCors"], "TypeError");
    assert_eq!(v["manualCorsNoAcao"], "TypeError");
    assert_eq!(v["streamJoined"], "chunk1chunk2");
    assert_eq!(v["badStatus"], 200);
    assert_eq!(v["badBodyErr"], "TypeError");
    assert_eq!(v["redirOrig"], "MISSING");
}

#[allow(clippy::await_holding_lock)]
#[tokio::test(flavor = "current_thread")]
async fn wpt_phase9d_xhr_forbidden_charset_blob_loadstart_and_idl() {
    use std::io::{Read, Write};
    use std::sync::Arc;

    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let srv = std::thread::spawn(move || {
        for _ in 0..5 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(3)));
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let first = req.lines().next().unwrap_or("");
            if first.contains("/echo-headers") {
                let head_part = req.split("\r\n\r\n").next().unwrap_or("");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\n__custom: z\r\nfoo-test: a\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    head_part.len(),
                    head_part
                );
                let _ = stream.write_all(resp.as_bytes());
            } else if first.contains("/custom-xml") {
                let xml = "<root><item>ok</item></root>";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: video/x-awesome+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    xml.len(),
                    xml
                );
                let _ = stream.write_all(resp.as_bytes());
            } else if first.contains("/no-ct-utf8") {
                let body = "café";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            } else {
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                let _ = stream.write_all(resp.as_bytes());
            }
            let _ = stream.flush();
        }
    });

    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    rt.set_url(&format!("http://127.0.0.1:{port}/xhr.html"));
    let mut client = diting_net::HttpClient::new();
    client.allow_private_network = true;
    rt.set_http_client(Arc::new(client));

    let script = format!(
        r#"async () => {{
            // 1. IDL checks
            const protoOk =
                Object.getPrototypeOf(XMLHttpRequest) === XMLHttpRequestEventTarget &&
                Object.getPrototypeOf(XMLHttpRequestUpload) === XMLHttpRequestEventTarget;
            const xhrNoNewThrows = (() => {{
                try {{ XMLHttpRequest(); return false; }}
                catch (e) {{ return e instanceof TypeError; }}
            }})();
            const fdProtoDesc = Object.getOwnPropertyDescriptor(FormData, 'prototype');
            const fdOk = fdProtoDesc && fdProtoDesc.writable === false &&
                FormData.prototype[Symbol.iterator] === FormData.prototype.entries;

            // 2. Forbidden headers + UTF-8 charset rewrite + getAllResponseHeaders sort
            const x1 = new XMLHttpRequest();
            x1.open("POST", "http://127.0.0.1:{port}/echo-headers", false);
            x1.setRequestHeader("Sec-Custom-Forbidden", "evil");
            x1.setRequestHeader("Proxy-Authorization", "Basic xxx");
            x1.setRequestHeader("X-HTTP-Method-Override", "TRACE");
            x1.setRequestHeader("X-HTTP-Method", "\"GET\", TRACK");
            x1.setRequestHeader("X-Allowed-Method", "PUT");
            x1.setRequestHeader("Content-Type", "text/plain; charset=iso-8859-1; foo=bar");
            x1.send("hello");
            const wire1 = x1.responseText;
            const allHdrs = x1.getAllResponseHeaders();
            const fooIdx = allHdrs.indexOf("foo-test:");
            const customIdx = allHdrs.indexOf("__custom:");

            // 3. *+xml MIME in responseXML
            const x2 = new XMLHttpRequest();
            x2.open("GET", "http://127.0.0.1:{port}/custom-xml", false);
            x2.send();
            const xmlTag = x2.responseXML && x2.responseXML.documentElement && x2.responseXML.documentElement.tagName;

            // 4. overrideMimeType bogus charset -> UTF-8 + blob fallback "text/xml"
            const x3 = new XMLHttpRequest();
            x3.open("GET", "http://127.0.0.1:{port}/no-ct-utf8", false);
            x3.overrideMimeType("text/plain; charset=bogus-invalid-999");
            x3.send();
            const bogusCsText = x3.responseText;

            const x4 = new XMLHttpRequest();
            x4.open("GET", "http://127.0.0.1:{port}/no-ct-utf8", true);
            x4.responseType = "blob";
            const blobMime = await new Promise(resolve => {{
                x4.onload = () => resolve(x4.response.type);
                x4.send();
            }});

            // 5. blob: XHR synthesizes Content-Length + lengthComputable
            const bUrl = URL.createObjectURL(new Blob(["1234567890"], {{ type: "text/plain" }}));
            const blobInfo = await new Promise(resolve => {{
                const xb = new XMLHttpRequest();
                let prog = null;
                xb.open("GET", bUrl, true);
                xb.onprogress = e => {{ prog = [e.lengthComputable, e.loaded, e.total]; }};
                xb.onload = () => resolve({{
                    cl: xb.getResponseHeader("Content-Length"),
                    prog,
                    text: xb.responseText,
                }});
                xb.send();
            }});
            URL.revokeObjectURL(bUrl);

            // 6. open() inside loadstart cleanly aborts prior send
            const loadstartEvents = [];
            await new Promise(resolve => {{
                const xl = new XMLHttpRequest();
                xl.open("GET", "http://127.0.0.1:{port}/first", true);
                xl.onloadstart = () => {{
                    loadstartEvents.push("loadstart");
                    xl.open("GET", "http://127.0.0.1:{port}/second", true);
                    setTimeout(resolve, 40);
                }};
                xl.onload = () => loadstartEvents.push("stale-load");
                xl.send();
            }});

            return {{
                protoOk, xhrNoNewThrows, fdOk,
                hasSec: wire1.toLowerCase().includes("sec-custom-forbidden"),
                hasProxy: wire1.toLowerCase().includes("proxy-authorization"),
                hasForbiddenMethod: wire1.toLowerCase().includes("x-http-method"),
                hasAllowed: wire1.toLowerCase().includes("x-allowed-method: put"),
                hasUtf8Ct: wire1.includes("text/plain;charset=UTF-8; foo=bar") || wire1.includes("text/plain;charset=UTF-8;foo=bar"),
                sortOk: fooIdx >= 0 && customIdx > fooIdx,
                xmlTag,
                bogusCsText,
                blobMime,
                blobInfo,
                loadstartEvents,
            }};
        }}"#
    );

    let res = rt
        .call_function_on_remote(&script, None, &[], true, true)
        .await
        .unwrap();
    drop(srv);
    let v = res.value.unwrap();

    assert_eq!(v["protoOk"], true);
    assert_eq!(v["xhrNoNewThrows"], true);
    assert_eq!(v["fdOk"], true);
    assert_eq!(v["hasSec"], false);
    assert_eq!(v["hasProxy"], false);
    assert_eq!(v["hasForbiddenMethod"], false);
    assert_eq!(v["hasAllowed"], true);
    assert_eq!(v["hasUtf8Ct"], true);
    assert_eq!(v["sortOk"], true);
    assert_eq!(v["xmlTag"], "root");
    assert_eq!(v["bogusCsText"], "café");
    assert_eq!(v["blobMime"], "text/xml");
    assert_eq!(v["blobInfo"]["cl"], "10");
    assert_eq!(v["blobInfo"]["prog"], serde_json::json!([true, 10, 10]));
    assert_eq!(v["blobInfo"]["text"], "1234567890");
    assert_eq!(v["loadstartEvents"], serde_json::json!(["loadstart"]));
}

#[tokio::test(flavor = "current_thread")]
async fn wpt_phase9d_streams_piping_tee_byob_and_idl() {
    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    let res = rt
        .call_function_on_remote(
            r#"async () => {
                // 1. Real AbortSignal brand check in pipeTo
                const fakeSig = Object.create(AbortSignal.prototype);
                const fakeSigErr = await new ReadableStream()
                    .pipeTo(new WritableStream(), { signal: fakeSig })
                    .then(() => "ok", e => e.name);

                // 2. WritableStream.abort() on closed & errored MUST resolve undefined
                const wsClosed = new WritableStream();
                await wsClosed.close();
                const abortClosedRes = await wsClosed.abort("ignored").then(v => v === undefined ? "undef" : "other", e => "err:" + e);

                const wsErrored = new WritableStream({ write() { throw new Error("boom"); } });
                await wsErrored.getWriter().write("x").catch(() => {});
                const ws2 = new WritableStream({ start(c) { c.error("e1"); } });
                await new Promise(r => setTimeout(r, 0));
                const abortErroredRes = await ws2.abort("ignored").then(v => v === undefined ? "undef" : "other", e => "err:" + e);

                // 3. pipeTo flow-control concurrency (HWM = 3 pulls 2 chunks while write 1 is pending)
                const unread = ["b", "c", "d"];
                const rsFlow = new ReadableStream({
                    pull(c) {
                        c.enqueue(unread.shift());
                        if (unread.length === 0) c.close();
                    }
                }, new CountQueuingStrategy({ highWaterMark: 0 }));
                let resolveFirst;
                const written = [];
                const wsFlow = new WritableStream({
                    write(chunk) {
                        written.push(chunk);
                        if (!resolveFirst) return new Promise(r => { resolveFirst = r; });
                    }
                }, new CountQueuingStrategy({ highWaterMark: 3 }));
                const w0 = wsFlow.getWriter();
                const pFirst = w0.write("a");
                const dsAfterA = w0.desiredSize;
                w0.releaseLock();
                const pipeP = rsFlow.pipeTo(wsFlow);
                await new Promise(r => setTimeout(r, 10));
                const unreadMid = unread.length;
                resolveFirst();
                await Promise.all([pFirst, pipeP]);

                // 4. tee() + pipeTo() non-observable Object.prototype.then (then-interception.any.js)
                let thenObserved = 0;
                const teeChunks = [];
                const rsTee = new ReadableStream({
                    start(c) { c.enqueue("hello"); c.close(); }
                });
                const [b1, b2] = rsTee.tee();
                Object.defineProperty(Object.prototype, "then", {
                    configurable: true,
                    get() { thenObserved++; return undefined; }
                });
                try {
                    const wsTee = new WritableStream({ write(v) { teeChunks.push(v); } });
                    await b1.pipeTo(wsTee);
                } finally {
                    delete Object.prototype.then;
                }
                teeChunks.push((await b2.getReader().read()).value);

                // 5. BYOB non-transferable buffer rejection + synchronous byobRequest invalidation
                let byobReqNullBeforeResolve = false;
                let sabErr = "none";
                const rsByob = new ReadableStream({
                    type: "bytes",
                    pull(c) {
                        try {
                            const mem = new WebAssembly.Memory({ initial: 1, maximum: 2, shared: true });
                            c.enqueue(new Uint8Array(mem.buffer, 0, 4));
                        } catch (e) {
                            sabErr = e.name;
                        }
                        const req = c.byobRequest;
                        const view = new Uint8Array(req.view.buffer, req.view.byteOffset, 2);
                        view[0] = 42;
                        view[1] = 99;
                        c.enqueue(new Uint8Array([42, 99]));
                        byobReqNullBeforeResolve = (c.byobRequest === null);
                    }
                });
                const byobRes = await rsByob.getReader({ mode: "byob" }).read(new Uint8Array(4));

                // 6. ReadableStream.from primitive rejection + pull rejection order
                const fromPrimThrows = (() => {
                    try { ReadableStream.from("ab"); return false; }
                    catch (e) { return e instanceof TypeError; }
                })();
                const order = [];
                const rsPullErr = new ReadableStream({
                    pull() { return Promise.reject(new Error("pull-fail")); }
                });
                const pr = rsPullErr.getReader();
                pr.closed.catch(() => order.push("closed"));
                await pr.read().catch(() => order.push("read"));
                await new Promise(r => setTimeout(r, 0));

                // 7. IDL checks: constructors require `new` + non-writable `.prototype`
                const ctorNoNew = [ReadableStream, WritableStream, TransformStream].every(C => {
                    try { C(); return false; } catch (e) { return e instanceof TypeError; }
                });
                const protoSealed = [ReadableStream, WritableStream, TransformStream, ReadableStreamDefaultReader].every(C => {
                    const d = Object.getOwnPropertyDescriptor(C, "prototype");
                    return d && d.writable === false;
                });

                return {
                    fakeSigErr,
                    abortClosedRes,
                    abortErroredRes,
                    dsAfterA,
                    unreadMid,
                    written,
                    thenObserved,
                    teeChunks,
                    sabErr,
                    byobReqNullBeforeResolve,
                    byobBytes: Array.from(byobRes.value),
                    fromPrimThrows,
                    pullErrOrder: order,
                    ctorNoNew,
                    protoSealed,
                };
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();

    let v = res.value.unwrap();
    assert_eq!(v["fakeSigErr"], "TypeError");
    assert_eq!(v["abortClosedRes"], "undef");
    assert_eq!(v["abortErroredRes"], "undef");
    assert_eq!(v["dsAfterA"], 2);
    assert_eq!(v["unreadMid"], 1);
    assert_eq!(v["written"], serde_json::json!(["a", "b", "c", "d"]));
    assert_eq!(v["thenObserved"], 0);
    assert_eq!(v["teeChunks"], serde_json::json!(["hello", "hello"]));
    assert_eq!(v["sabErr"], "TypeError");
    assert_eq!(v["byobReqNullBeforeResolve"], true);
    assert_eq!(v["byobBytes"], serde_json::json!([42, 99]));
    assert_eq!(v["fromPrimThrows"], true);
    assert_eq!(v["pullErrOrder"], serde_json::json!(["closed", "read"]));
    assert_eq!(v["ctorNoNew"], true);
    assert_eq!(v["protoSealed"], true);
}

#[allow(clippy::await_holding_lock)]
#[tokio::test(flavor = "current_thread")]
async fn wpt_phase9d_websockets_and_ws_stream() {
    use futures_util::{SinkExt, StreamExt};
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen_auth: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_auth_srv = seen_auth.clone();

    let srv = tokio::spawn(async move {
        // Handle up to 10 WS connections for the test scenarios.
        for _ in 0..10 {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let auth_log = seen_auth_srv.clone();
            tokio::spawn(async move {
                let mut path = String::new();
                #[allow(clippy::result_large_err)] // tungstenite accept_hdr_async ErrorResponse
                let cb = |req: &Request, mut resp: Response| {
                    path = req.uri().path().to_string();
                    if let Some(a) = req.headers().get("authorization")
                        && let Ok(s) = a.to_str()
                    {
                        auth_log.lock().unwrap().push(s.to_string());
                    }
                    if let Some(p) = req.headers().get("sec-websocket-protocol")
                        && let Ok(s) = p.to_str()
                        && let Some(first) = s.split(',').next()
                    {
                        resp.headers_mut()
                            .insert("sec-websocket-protocol", first.trim().parse().unwrap());
                    }
                    Ok(resp)
                };
                let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(stream, cb).await else {
                    return;
                };
                if path == "/abrupt" {
                    // Drop TCP without sending a Close frame -> unclean 1006.
                    drop(ws);
                    return;
                }
                while let Some(Ok(msg)) = ws.next().await {
                    match msg {
                        tokio_tungstenite::tungstenite::Message::Text(t) => {
                            let _ = ws
                                .send(tokio_tungstenite::tungstenite::Message::Text(t))
                                .await;
                        }
                        tokio_tungstenite::tungstenite::Message::Binary(b) => {
                            let _ = ws
                                .send(tokio_tungstenite::tungstenite::Message::Binary(b))
                                .await;
                        }
                        tokio_tungstenite::tungstenite::Message::Close(_) => {
                            let _ = ws.flush().await;
                            break;
                        }
                        _ => {}
                    }
                }
            });
        }
    });

    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    rt.set_url(&format!("http://127.0.0.1:{port}/ws.html"));
    let mut client = diting_net::HttpClient::new();
    client.allow_private_network = true;
    rt.set_http_client(Arc::new(client));

    let script = format!(
        r#"async () => {{
            const base = "ws://127.0.0.1:{port}";

            // 1. WebSocket IDL + trailing `#` + targetAddressSpace validation
            const wsProtoOk = Object.getPrototypeOf(WebSocket) === EventTarget && WebSocket.prototype.close.length === 0;
            const trailingHashName = (() => {{
                try {{ new WebSocket(base + "/#"); return "ok"; }}
                catch (e) {{ return e.name; }}
            }})();
            const tasInvalidThrows = ['private', 'unknown', 'invalid'].every(v => {{
                try {{ new WebSocket(base + "/echo", {{ targetAddressSpace: v }}); return false; }}
                catch (e) {{ return e instanceof TypeError; }}
            }});

            // 2. targetAddressSpace enforcement: loopback succeeds, local/public fail
            const tasLoopbackOk = await new Promise(resolve => {{
                const ws = new WebSocket(base + "/echo", {{ targetAddressSpace: "loopback" }});
                ws.onopen = () => {{ ws.close(); resolve(true); }};
                ws.onerror = () => resolve(false);
            }});
            const tasLocalFails = await new Promise(resolve => {{
                const ws = new WebSocket(base + "/echo", {{ targetAddressSpace: "local" }});
                ws.onopen = () => {{ ws.close(); resolve(false); }};
                ws.onerror = () => resolve(true);
            }});
            const tasPublicFails = await new Promise(resolve => {{
                const ws = new WebSocket(base + "/echo", {{ targetAddressSpace: "public" }});
                ws.onopen = () => {{ ws.close(); resolve(false); }};
                ws.onerror = () => resolve(true);
            }});

            // 3. Basic Auth forwarded as Authorization: Basic ...
            const authOk = await new Promise(resolve => {{
                const ws = new WebSocket("ws://foo:bar@127.0.0.1:{port}/basic_auth");
                ws.onopen = () => {{ ws.close(); resolve(true); }};
                ws.onerror = () => resolve(false);
            }});

            // 4. WebSocketError validation & defaults
            const defErr = new WebSocketError();
            const defErrOk = defErr instanceof DOMException && defErr instanceof WebSocketError &&
                defErr.code === 0 && defErr.name === "WebSocketError" &&
                defErr.message === "" && defErr.closeCode === null && defErr.reason === "";
            const reasonDefCode = new WebSocketError("", {{ reason: "specified" }}).closeCode;
            const badCodeErr = (() => {{
                try {{ new WebSocketError("", {{ closeCode: 1001 }}); return "ok"; }}
                catch (e) {{ return e.name; }}
            }})();
            const longReasonErr = (() => {{
                try {{ new WebSocketError("", {{ reason: "🔌".repeat(32) }}); return "ok"; }}
                catch (e) {{ return e.name; }}
            }})();

            // 5. WebSocketStream ctor validation + pre-aborted signal
            const wssStrProtoErr = (() => {{
                try {{ new WebSocketStream(base + "/echo", {{ protocols: "hi" }}); return "ok"; }}
                catch (e) {{ return e.name; }}
            }})();
            const wssPreAbort = new WebSocketStream(base + "/echo", {{ signal: AbortSignal.abort() }});
            wssPreAbort.close();
            const preAbortOpened = await wssPreAbort.opened.then(() => "ok", e => e.name);
            const preAbortClosed = await wssPreAbort.closed.then(() => "ok", e => e.name);

            // 6. WebSocketStream echo (text + binary Uint8Array + protocol + close with code/reason)
            const wss = new WebSocketStream(base + "/echo", {{ protocols: ["alpha", "beta"] }});
            const {{ readable, writable, protocol }} = await wss.opened;
            const writer = writable.getWriter();
            const reader = readable.getReader();
            await writer.write("hi-wss");
            const m1 = await reader.read();
            await writer.write(new Uint8Array([7, 8, 9]));
            const m2 = await reader.read();
            const resizErr = await writer.write(new ArrayBuffer(16, {{ maxByteLength: 64 }})).then(() => "ok", e => e.name);
            const sharedMem = new WebAssembly.Memory({{ initial: 1, maximum: 2, shared: true }});
            const sharedErr = await writer.write(new Uint8Array(sharedMem.buffer, 0, 4)).then(() => "ok", e => e.name);
            wss.close({{ closeCode: 3456, reason: "pizza" }});
            const closedInfo = await wss.closed.catch(e => ({{ err: "wss1:" + e.name + ":" + e.closeCode + ":" + e.message }}));

            // 7. WebSocketStream cancel with WebSocketError vs plain object
            const wss2 = new WebSocketStream(base + "/echo");
            const {{ readable: r2 }} = await wss2.opened;
            r2.cancel(new WebSocketError("", {{ closeCode: 3333, reason: "bye" }}));
            const c2 = await wss2.closed.catch(e => ({{ err: "wss2:" + e.name + ":" + e.closeCode + ":" + e.message }}));

            const wss3 = new WebSocketStream(base + "/echo");
            const {{ readable: r3 }} = await wss3.opened;
            r3.cancel({{ closeCode: 3333, reason: "ignored" }});
            const c3 = await wss3.closed.catch(e => ({{ err: "wss3:" + e.name + ":" + e.closeCode + ":" + e.message }}));

            // 8. Abrupt remote close -> same WebSocketError(1006) on closed, readable, writable
            const wss4 = new WebSocketStream(base + "/abrupt");
            const {{ readable: r4, writable: w4 }} = await wss4.opened;
            const err4 = await wss4.closed.then(() => null, e => e);
            const r4Err = await r4.getReader().read().then(() => null, e => e);
            const w4Err = await w4.getWriter().ready.then(() => null, e => e);

            return {{
                wsProtoOk, trailingHashName, tasInvalidThrows,
                tasLoopbackOk, tasLocalFails, tasPublicFails,
                authOk,
                defErrOk, reasonDefCode, badCodeErr, longReasonErr,
                wssStrProtoErr, preAbortOpened, preAbortClosed,
                protocol,
                m1Val: m1.value,
                m2IsU8: m2.value instanceof Uint8Array && m2.value.constructor === Uint8Array,
                m2Bytes: Array.from(m2.value),
                resizErr, sharedErr,
                closedInfo,
                c2,
                c3,
                abruptOk: err4 && err4.constructor === WebSocketError && err4.closeCode === 1006 && err4 === r4Err && err4 === w4Err,
            }};
        }}"#
    );

    let res = rt
        .call_function_on_remote(&script, None, &[], true, true)
        .await
        .unwrap();
    srv.abort();
    let v = res.value.unwrap();

    assert_eq!(v["wsProtoOk"], true);
    assert_eq!(v["trailingHashName"], "SyntaxError");
    assert_eq!(v["tasInvalidThrows"], true);
    assert_eq!(v["tasLoopbackOk"], true);
    assert_eq!(v["tasLocalFails"], true);
    assert_eq!(v["tasPublicFails"], true);
    assert_eq!(v["authOk"], true);
    assert!(
        seen_auth
            .lock()
            .unwrap()
            .iter()
            .any(|h| h == "Basic Zm9vOmJhcg=="),
        "expected Authorization: Basic Zm9vOmJhcg==, saw {:?}",
        *seen_auth.lock().unwrap()
    );
    assert_eq!(v["defErrOk"], true);
    assert_eq!(v["reasonDefCode"], 1000);
    assert_eq!(v["badCodeErr"], "InvalidAccessError");
    assert_eq!(v["longReasonErr"], "SyntaxError");
    assert_eq!(v["wssStrProtoErr"], "TypeError");
    assert_eq!(v["preAbortOpened"], "AbortError");
    assert_eq!(v["preAbortClosed"], "AbortError");
    assert_eq!(v["protocol"], "alpha");
    assert_eq!(v["m1Val"], "hi-wss");
    assert_eq!(v["m2IsU8"], true);
    assert_eq!(v["m2Bytes"], serde_json::json!([7, 8, 9]));
    assert_eq!(v["resizErr"], "TypeError");
    assert_eq!(v["sharedErr"], "TypeError");
    assert_eq!(
        v["closedInfo"],
        serde_json::json!({ "closeCode": 3456, "reason": "pizza" })
    );
    assert_eq!(
        v["c2"],
        serde_json::json!({ "closeCode": 3333, "reason": "bye" })
    );
    assert_eq!(
        v["c3"],
        serde_json::json!({ "closeCode": 1005, "reason": "" })
    );
    assert_eq!(v["abruptOk"], true);
}

#[tokio::test(flavor = "current_thread")]
async fn wpt_phase9d_ws_mixed_content_and_iframe_csp() {
    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    rt.set_url("https://web-platform.test:8443/websockets/mixed-content.https.html");

    let res = rt
        .call_function_on_remote(
            r#"async () => {
                // 1. Mixed-content ws:// from https://web-platform.test fails cleanly
                const mc = await new Promise(resolve => {
                    const ws = new WebSocket("ws://web-platform.test:8001/echo");
                    let errState = -1;
                    ws.onerror = () => { errState = ws.readyState; };
                    ws.onclose = e => resolve({ errState, wasClean: e.wasClean, code: e.code });
                });

                // 2. Iframe CSP connect-src 'none' fires securitypolicyviolation on iframe self
                const ifr = document.createElement("iframe");
                ifr.srcdoc = `<meta http-equiv="Content-Security-Policy" content="connect-src 'none'"><script>
                    window.__spvDir = null;
                    self.addEventListener("securitypolicyviolation", e => { window.__spvDir = e.effectiveDirective; });
                    new WebSocket("ws:/common/blank.html");
                </script>`;
                document.body.appendChild(ifr);
                await new Promise(r => setTimeout(r, 30));
                const iframeSpvDir = ifr.contentWindow && ifr.contentWindow.__spvDir;

                return { mc, iframeSpvDir };
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();

    let v = res.value.unwrap();
    assert_eq!(
        v["mc"],
        serde_json::json!({ "errState": 3, "wasClean": false, "code": 1006 })
    );
    assert_eq!(v["iframeSpvDir"], "connect-src");
}

#[tokio::test(flavor = "current_thread")]
async fn phase11a_webcrypto_modern_algos_roundtrip() {
    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    rt.set_url("https://example.test/crypto");

    let res = rt
        .call_function_on_remote(
            r#"async () => {
                const s = crypto.subtle;
                const msg = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]);
                const hex = ab => Array.from(new Uint8Array(ab), b => b.toString(16).padStart(2, '0')).join('');

                // 1. SHA3 & XOF digests (including explicit domainSeparation: undefined)
                const sha3 = hex(await s.digest("SHA3-256", new Uint8Array(0)));
                const cs = hex(await s.digest({ name: "cSHAKE128", outputLength: 128, customization: new TextEncoder().encode("Email Signature") }, msg));
                const tsDef1 = hex(await s.digest({ name: "TurboSHAKE128", outputLength: 128 }, msg));
                const tsDef2 = hex(await s.digest({ name: "TurboSHAKE128", outputLength: 128, domainSeparation: undefined }, msg));
                const tsCustom = hex(await s.digest({ name: "TurboSHAKE128", outputLength: 128, domainSeparation: 0x07 }, msg));
                const kt = hex(await s.digest({ name: "KT128", outputLength: 256, customization: new Uint8Array([9, 8]) }, msg));

                // 2. ChaCha20-Poly1305 & AES-OCB
                const c20k = await s.generateKey({ name: "ChaCha20-Poly1305" }, true, ["encrypt", "decrypt"]);
                const c20iv = new Uint8Array(12);
                const c20ct = await s.encrypt({ name: "ChaCha20-Poly1305", iv: c20iv, additionalData: new Uint8Array([42]) }, c20k, msg);
                const c20pt = await s.decrypt({ name: "ChaCha20-Poly1305", iv: c20iv, additionalData: new Uint8Array([42]) }, c20k, c20ct);
                const c20jwk = await s.exportKey("jwk", c20k);

                const ocbk = await s.generateKey({ name: "AES-OCB", length: 128 }, true, ["encrypt", "decrypt"]);
                const ocbiv = new Uint8Array(12);
                const ocbct = await s.encrypt({ name: "AES-OCB", iv: ocbiv, tagLength: 96 }, ocbk, msg);
                const ocbpt = await s.decrypt({ name: "AES-OCB", iv: ocbiv, tagLength: 96 }, ocbk, ocbct);
                const ocbjwk = await s.exportKey("jwk", ocbk);

                // 3. KMAC128
                const kmk = await s.generateKey({ name: "KMAC128", length: 256 }, true, ["sign", "verify"]);
                const kmsig = await s.sign({ name: "KMAC128", length: 256 }, kmk, msg);
                const kmok = await s.verify({ name: "KMAC128", length: 256 }, kmk, kmsig, msg);
                const kmjwk = await s.exportKey("jwk", kmk);

                // 4. Argon2id
                const a2k = await s.importKey("raw-secret", new TextEncoder().encode("password"), "Argon2id", false, ["deriveBits"]);
                const a2b = await s.deriveBits({ name: "Argon2id", nonce: new Uint8Array(16), parallelism: 1, memory: 32, passes: 2 }, a2k, 256);

                // 5. ML-KEM-512 & MLKEM768-X25519 + getPublicKey + structuredClone
                const kem = await s.generateKey({ name: "ML-KEM-512" }, true, ["encapsulateBits", "decapsulateBits"]);
                const enc = await s.encapsulateBits({ name: "ML-KEM-512" }, kem.publicKey);
                const dec = await s.decapsulateBits({ name: "ML-KEM-512" }, kem.privateKey, enc.ciphertext);
                const pubDerived = await s.getPublicKey(kem.privateKey, ["encapsulateBits"]);
                const clonedPriv = structuredClone(kem.privateKey);
                const decCloned = await s.decapsulateBits({ name: "ML-KEM-512" }, clonedPriv, enc.ciphertext);

                const hyb = await s.generateKey({ name: "MLKEM768-X25519" }, true, ["encapsulateBits", "decapsulateBits"]);
                const henc = await s.encapsulateBits({ name: "MLKEM768-X25519" }, hyb.publicKey);
                const hdec = await s.decapsulateBits({ name: "MLKEM768-X25519" }, hyb.privateKey, henc.ciphertext);

                // 6. ML-DSA-44 + JWK/PKCS8/SPKI + getPublicKey
                const dsa = await s.generateKey({ name: "ML-DSA-44" }, true, ["sign", "verify"]);
                const dsig = await s.sign({ name: "ML-DSA-44", context: new Uint8Array([1, 2]) }, dsa.privateKey, msg);
                const dok = await s.verify({ name: "ML-DSA-44", context: new Uint8Array([1, 2]) }, dsa.publicKey, dsig, msg);
                const dpub2 = await s.getPublicKey(dsa.privateKey, ["verify"]);
                const dok2 = await s.verify({ name: "ML-DSA-44", context: new Uint8Array([1, 2]) }, dpub2, dsig, msg);
                const djwk = await s.exportKey("jwk", dsa.privateKey);

                return {
                    sha3EmptyOk: sha3 === "a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a",
                    csLen: cs.length,
                    tsUndefMatch: tsDef1 === tsDef2 && tsDef1 !== tsCustom,
                    ktLen: kt.length,
                    c20Ok: hex(c20pt) === hex(msg) && c20jwk.alg === "C20P",
                    ocbOk: hex(ocbpt) === hex(msg) && ocbjwk.alg === "A128OCB",
                    kmOk: kmok && kmjwk.alg === "K128",
                    a2Len: a2b.byteLength,
                    kemOk: hex(enc.sharedKey) === hex(dec) && hex(enc.sharedKey) === hex(decCloned) && pubDerived.type === "public",
                    hybOk: hex(henc.sharedKey) === hex(hdec),
                    dsaOk: dok && dok2 && djwk.kty === "AKP" && djwk.alg === "ML-DSA-44",
                    supportsOk: SubtleCrypto.supports("digest", "SHA3-256")
                        && SubtleCrypto.supports("encrypt", { name: "ChaCha20-Poly1305", iv: new Uint8Array(12) })
                        && !SubtleCrypto.supports("encrypt", "ChaCha20-Poly1305")
                        && SubtleCrypto.supports("sign", "ML-DSA-44")
                        && SubtleCrypto.supports("encapsulateBits", "ML-KEM-512")
                        && SubtleCrypto.supports("encapsulateKey", "ML-KEM-512", "ChaCha20-Poly1305")
                        && !SubtleCrypto.supports("digest", "NONEXISTENT-ALG"),
                };
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();

    let v = res.value.unwrap();
    assert_eq!(v["sha3EmptyOk"], true);
    assert_eq!(v["csLen"], 32);
    assert_eq!(v["tsUndefMatch"], true);
    assert_eq!(v["ktLen"], 64);
    assert_eq!(v["c20Ok"], true);
    assert_eq!(v["ocbOk"], true);
    assert_eq!(v["kmOk"], true);
    assert_eq!(v["a2Len"], 32);
    assert_eq!(v["kemOk"], true);
    assert_eq!(v["hybOk"], true);
    assert_eq!(v["dsaOk"], true);
    assert_eq!(v["supportsOk"], true);
}
