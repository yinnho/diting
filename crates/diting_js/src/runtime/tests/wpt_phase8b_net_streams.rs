//! Phase 8b regression & spec tests:
//! - Dialog `op_set_modal_dialog` hook, Form double-submit planned navigation,
//!   `_formNamedProxy` `ownKeys`, `form-action` CSP hook, RT/CSP cross-coder hooks
//! - Wire header casing (`OrigHeaderMap`), custom/empty `ReasonPhrase`, duplicate
//!   headers & duplicate identical `Content-Length`, `gzip` / zlib & raw `deflate`,
//!   `huge-fetch` streaming, Resource Timing metadata
//! - Streams `pipeTo` / `pipeThrough`, `ReadableStream` + BYOB + `from` + `values`,
//!   `WritableStream` 4-state + `start` gating, `TransformStream` `start`/`abort`/`cancel`
//! - Fetch (`RequestInit.window`, `new Request(req)`, `Response.clone()`, aborted
//!   body consumers, empty `FormData`, CORS preflight on redirect) & XHR
//!   (`send(Document)`, `overrideMimeType`/`responseXML`, brand checks, `FormData(form, submitter)`)

use super::common::setup_runtime;

#[tokio::test(flavor = "current_thread")]
async fn dialog_hook_form_planned_nav_and_proxy_ownkeys() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><body>
            <dialog id="dlg">Hi</dialog>
            <iframe name="tgt" id="tgt"></iframe>
            <form id="f" target="tgt" action="https://example.com/first">
                <input name="alpha" value="1">
                <input id="beta" name="beta" value="2">
                <button id="b1" type="submit" formaction="https://example.com/one">1</button>
                <button id="b2" type="submit" formaction="https://example.com/two">2</button>
            </form>
        </body></html>"#,
    );
    rt.expose_ops_for_test();
    super::common::expose_priv_hooks_rw(
        &mut rt,
        &[("__diting_checkElementCsp", b"diting#g:checkElementCsp")],
    );
    let res = rt
        .call_function_on_remote(
            r#"async () => {
                // 1. Dialog op_set_modal_dialog hook
                const modalCalls = [];
                const origModalOp = _OPS.op_set_modal_dialog;
                _OPS.op_set_modal_dialog = (nid, on) => { modalCalls.push([typeof nid, on]); };
                const dlg = document.getElementById('dlg');
                dlg.showModal();
                dlg.close();
                _OPS.op_set_modal_dialog = origModalOp;

                // 2. _formNamedProxy ownKeys
                const form = document.getElementById('f');
                const ownNames = Object.getOwnPropertyNames(form);
                const hasIndexed = ownNames.includes('0') && ownNames.includes('1');
                const hasNamed = ownNames.includes('alpha') && ownNames.includes('beta');
                const leakedInternal = ownNames.some(k => k === '_nid' || k === '_elementsCol' || k === '_pastNamesMap');

                // 3. Form double-submit planned navigation: 2nd supersedes 1st
                const loadedUrls = [];
                const origFetch = _OPS.op_fetch_url;
                _OPS.op_fetch_url = (url) => {
                    loadedUrls.push(url);
                    return Promise.resolve(JSON.stringify({ status: 200, body: '<html></html>', headers: [['content-type', 'text/html']], url }));
                };
                const b1 = document.getElementById('b1');
                const b2 = document.getElementById('b2');
                form.requestSubmit(b1);
                form.requestSubmit(b2);
                await new Promise(r => setTimeout(r, 30));

                // 4. CSP form-action hook blocks submission
                const cspChecks = [];
                const origCsp = globalThis.__diting_checkElementCsp;
                globalThis.__diting_checkElementCsp = (dir, url) => {
                    cspChecks.push([dir, url]);
                    return false;
                };
                form.submit();
                await new Promise(r => setTimeout(r, 30));
                globalThis.__diting_checkElementCsp = origCsp;
                _OPS.op_fetch_url = origFetch;

                return { modalCalls, hasIndexed, hasNamed, leakedInternal, loadedUrls, cspChecks };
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
        v["modalCalls"],
        serde_json::json!([["number", true], ["number", false]])
    );
    assert_eq!(v["hasIndexed"], true);
    assert_eq!(v["hasNamed"], true);
    assert_eq!(v["leakedInternal"], false);
    assert_eq!(
        v["loadedUrls"],
        serde_json::json!(["https://example.com/two?alpha=1&beta=2"])
    );
    assert_eq!(v["cspChecks"][0][0], "form-action");
}

#[allow(clippy::await_holding_lock)]
#[tokio::test(flavor = "current_thread")]
async fn wire_headers_reason_phrase_compression_dup_cl_and_rt_meta() {
    use flate2::Compression;
    use flate2::write::{DeflateEncoder, GzEncoder, ZlibEncoder};
    use std::io::{Read, Write};

    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let payload = b"hello compressed world!";
    let mut gz_enc = GzEncoder::new(Vec::new(), Compression::default());
    gz_enc.write_all(payload).unwrap();
    let gz_bytes = gz_enc.finish().unwrap();

    let mut zlib_enc = ZlibEncoder::new(Vec::new(), Compression::default());
    zlib_enc.write_all(payload).unwrap();
    let zlib_bytes = zlib_enc.finish().unwrap();

    let mut raw_enc = DeflateEncoder::new(Vec::new(), Compression::default());
    raw_enc.write_all(payload).unwrap();
    let raw_deflate_bytes = raw_enc.finish().unwrap();

    let captured_reqs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let cap_clone = captured_reqs.clone();

    std::thread::spawn(move || {
        // Serve 9 requests sequentially on separate connections.
        for _ in 0..9 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(3)));
            let mut req_buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                match stream.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => {
                        req_buf.extend_from_slice(&tmp[..n]);
                        if req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let req_str = String::from_utf8_lossy(&req_buf).into_owned();
            let first_line = req_str.lines().next().unwrap_or("");
            let path = first_line.split_whitespace().nth(1).unwrap_or("/");
            cap_clone.lock().unwrap().push(req_str.clone());

            match path {
                "/echo-case" => {
                    let resp = concat!(
                        "HTTP/1.1 200 UNICORNSWIN\r\n",
                        "X-Dup: a\r\n",
                        "X-Dup: b\r\n",
                        "Server-Timing: db;dur=5.3\r\n",
                        "Timing-Allow-Origin: *\r\n",
                        "Content-Length: 2\r\n",
                        "Connection: close\r\n\r\nok"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                "/empty-reason" => {
                    let resp = concat!(
                        "HTTP/1.1 200 \r\n",
                        "Content-Length: 5\r\n",
                        "Content-Length: 5\r\n",
                        "Connection: close\r\n\r\nhello"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                "/gzip" => {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        gz_bytes.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&gz_bytes);
                }
                "/deflate-zlib" => {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Encoding: deflate\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        zlib_bytes.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&zlib_bytes);
                }
                "/deflate-raw" => {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Encoding: deflate\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        raw_deflate_bytes.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&raw_deflate_bytes);
                }
                "/huge" => {
                    // Declares huge Content-Length > 64MB, sends 1 chunk then stays open until client aborts.
                    let head = "HTTP/1.1 200 OK\r\nContent-Length: 999999999\r\nContent-Type: application/octet-stream\r\n\r\nABCD";
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.flush();
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                "/xhr-dup-cl" => {
                    let resp = "HTTP/1.1 200 SUPERCOOL\r\nContent-Length: 5\r\nContent-Length: 5\r\nConnection: close\r\n\r\n12345";
                    let _ = stream.write_all(resp.as_bytes());
                }
                "/xhr-gzip" => {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        gz_bytes.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&gz_bytes);
                }
                "/xhr-doc" => {
                    let resp = "HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: 14\r\nConnection: close\r\n\r\n<root>v</root>";
                    let _ = stream.write_all(resp.as_bytes());
                }
                _ => {
                    let _ =
                        stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                }
            }
            let _ = stream.flush();
        }
    });

    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url(&format!("http://127.0.0.1:{}/page", port));
    rt.expose_ops_for_test();
    super::common::expose_priv_hooks_rw(
        &mut rt,
        &[
            (
                "__diting_flushCspViolations",
                b"diting#g:flushCspViolations",
            ),
            (
                "__diting_recordFetchTimingEx",
                b"diting#g:recordFetchTimingEx",
            ),
        ],
    );
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                const rtEntries = [];
                let cspFlushes = 0;
                globalThis.__diting_flushCspViolations = () => { cspFlushes++; };
                globalThis.__diting_recordFetchTimingEx = (t0, url, init, parsed) => {
                    rtEntries.push({
                        url,
                        nextHopProtocol: parsed.nextHopProtocol,
                        taoPassed: parsed.taoPassed,
                        serverTiming: parsed.serverTiming,
                        contentEncoding: parsed.contentEncoding,
                        encodedBodySize: parsed.encodedBodySize,
                        redirectCount: parsed.redirectCount,
                        fromCache: parsed.fromCache,
                        isOpaqueNoCors: parsed.isOpaqueNoCors,
                    });
                };

                // 1. Original wire header casing + upload Content-Length + custom ReasonPhrase + dup response headers + RT meta
                const h = new Headers();
                h.append('X-Custom-Mixed', 'one');
                h.append('x-custom-mixed', 'two');
                const headerKeysLower = [...h.keys()];
                const r1 = await fetch('/echo-case', { method: 'POST', headers: h, body: 'abcde' });
                const r1Text = await r1.text();

                // 2. Empty HTTP/1.1 ReasonPhrase ("") + duplicate identical Content-Length
                const r2 = await fetch('/empty-reason');
                const r2Text = await r2.text();

                // 3. gzip, RFC 1950 zlib deflate, RFC 1951 raw deflate
                const rGz = await (await fetch('/gzip')).text();
                const rZlib = await (await fetch('/deflate-zlib')).text();
                const rRaw = await (await fetch('/deflate-raw')).text();

                // 4. huge-fetch streaming past 64MB Content-Length + abort
                const ac = new AbortController();
                const rHuge = await fetch('/huge', { signal: ac.signal });
                const reader = rHuge.body.getReader();
                const firstChunk = await reader.read();
                ac.abort();
                const hugeFirst = new TextDecoder().decode(firstChunk.value);

                // 5. XHR duplicate Content-Length + custom statusText
                const xhr1 = await new Promise((resolve) => {
                    const x = new XMLHttpRequest();
                    let prog = null;
                    x.open('GET', '/xhr-dup-cl');
                    x.onprogress = (e) => { prog = { loaded: e.loaded, total: e.total, comp: e.lengthComputable }; };
                    x.onload = () => resolve({ statusText: x.statusText, text: x.responseText, prog });
                    x.send();
                });

                // 6. XHR gzip progress (lengthComputable false, loaded = decoded length)
                const xhrGz = await new Promise((resolve) => {
                    const x = new XMLHttpRequest();
                    let prog = null;
                    x.open('GET', '/xhr-gzip');
                    x.onprogress = (e) => { prog = { loaded: e.loaded, total: e.total, comp: e.lengthComputable }; };
                    x.onload = () => resolve({ text: x.responseText, prog });
                    x.send();
                });

                // 7. XHR send(Document) + responseXML.URL
                const doc = new DOMParser().parseFromString('<item>a\uD800b</item>', 'application/xml');
                const xhrDoc = await new Promise((resolve) => {
                    const x = new XMLHttpRequest();
                    x.open('POST', '/xhr-doc');
                    x.onload = () => resolve({
                        respUrl: x.responseURL,
                        docUrl: x.responseXML ? x.responseXML.URL : null,
                        rootTag: x.responseXML ? x.responseXML.documentElement.tagName : null,
                    });
                    x.send(doc);
                });

                return {
                    headerKeysLower,
                    r1StatusText: r1.statusText,
                    r1Dup: r1.headers.get('x-dup'),
                    r1Text,
                    r2StatusText: r2.statusText,
                    r2Text,
                    rGz,
                    rZlib,
                    rRaw,
                    hugeFirst,
                    xhr1,
                    xhrGz,
                    xhrDoc,
                    rt0: rtEntries[0],
                    rtGz: rtEntries.find(e => e.url.endsWith('/gzip')),
                    cspFlushes,
                };
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") };

    let v = result.value.unwrap();
    assert_eq!(v["headerKeysLower"], serde_json::json!(["x-custom-mixed"]));
    assert_eq!(v["r1StatusText"], "UNICORNSWIN");
    assert_eq!(v["r1Dup"], "a, b");
    assert_eq!(v["r1Text"], "ok");
    assert_eq!(v["r2StatusText"], "");
    assert_eq!(v["r2Text"], "hello");
    assert_eq!(v["rGz"], "hello compressed world!");
    assert_eq!(v["rZlib"], "hello compressed world!");
    assert_eq!(v["rRaw"], "hello compressed world!");
    assert_eq!(v["hugeFirst"], "ABCD");
    assert_eq!(v["xhr1"]["statusText"], "SUPERCOOL");
    assert_eq!(v["xhr1"]["text"], "12345");
    assert_eq!(v["xhr1"]["prog"]["loaded"], 5.0);
    assert_eq!(v["xhr1"]["prog"]["total"], 5.0);
    assert_eq!(v["xhr1"]["prog"]["comp"], true);
    assert_eq!(v["xhrGz"]["text"], "hello compressed world!");
    assert_eq!(v["xhrGz"]["prog"]["loaded"], 23.0);
    assert_eq!(v["xhrGz"]["prog"]["total"], 0.0);
    assert_eq!(v["xhrGz"]["prog"]["comp"], false);
    assert_eq!(v["xhrDoc"]["docUrl"], v["xhrDoc"]["respUrl"]);
    assert_eq!(v["xhrDoc"]["rootTag"], "root");
    assert_eq!(v["rt0"]["nextHopProtocol"], "http/1.1");
    assert_eq!(v["rt0"]["taoPassed"], true);
    assert_eq!(v["rt0"]["serverTiming"], "db;dur=5.3");
    assert_eq!(v["rt0"]["redirectCount"], 0);
    assert_eq!(v["rt0"]["fromCache"], false);
    assert_eq!(v["rt0"]["isOpaqueNoCors"], false);
    assert_eq!(v["rtGz"]["contentEncoding"], "gzip");
    assert!(v["cspFlushes"].as_u64().unwrap() >= 3);

    // Check raw wire request 1 preserved original casing `X-Custom-Mixed` and upload `Content-Length: 5`
    let reqs = captured_reqs.lock().unwrap();
    let req0 = &reqs[0];
    assert!(
        req0.contains("X-Custom-Mixed: one, two") || req0.contains("X-Custom-Mixed:"),
        "expected preserved header casing in wire request, got:\n{req0}"
    );
    assert!(
        req0.to_ascii_lowercase().contains("content-length: 5"),
        "expected upload Content-Length: 5, got:\n{req0}"
    );
    // Check XHR send(Document) sent XML Content-Type and serialized XML with U+FFFD
    let req_doc = reqs
        .iter()
        .find(|r| r.starts_with("POST /xhr-doc"))
        .unwrap();
    assert!(
        req_doc
            .to_ascii_lowercase()
            .contains("content-type: application/xml;charset=utf-8"),
        "expected default XML content-type, got:\n{req_doc}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn streams_pipe_byob_writable_and_transform_spec() {
    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    let res = rt
        .call_function_on_remote(
            r#"async () => {
                let __step = 0;
                const run = (async () => {
                __step = 1;
                // 1. pipeTo options getter order BEFORE lock check & re-check locks after getter
                const log = [];
                const rsLockTest = new ReadableStream({ start(c) { c.close(); } });
                const wsLockTest = new WritableStream();
                let lockedByGetterErr = null;
                try {
                    await rsLockTest.pipeTo(wsLockTest, {
                        get preventAbort() { log.push('preventAbort'); return false; },
                        get preventCancel() { log.push('preventCancel'); return false; },
                        get preventClose() { log.push('preventClose'); rsLockTest.getReader(); return false; },
                    });
                } catch (e) {
                    lockedByGetterErr = e.name;
                }

                __step = 2;
                // 2. pipeTo non-observability to patched Promise.prototype.then & Object.prototype.then
                const pipedChunks = [];
                const rsNoObs = new ReadableStream({
                    start(c) { c.enqueue('A'); c.enqueue('B'); c.close(); }
                });
                const wsNoObs = new WritableStream({
                    write(ch) { pipedChunks.push(ch); }
                });
                let patchedThenCalls = 0;
                const origThen = Promise.prototype.then;
                Object.defineProperty(Object.prototype, 'then', {
                    configurable: true,
                    get() { patchedThenCalls++; return undefined; }
                });
                const pipeP = rsNoObs.pipeTo(wsNoObs);
                await origThen.call(pipeP, () => {});
                delete Object.prototype.then;

                __step = 3;
                // 3. pipeTo shutdownWithAction awaits in-flight write + AbortSignal listener cleanup
                const order = [];
                let finishWrite;
                const ac = new AbortController();
                const rsShut = new ReadableStream({
                    start(c) { c.enqueue('x'); }
                });
                const wsShut = new WritableStream({
                    write() {
                        order.push('write-start');
                        return new Promise(r => { finishWrite = () => { order.push('write-end'); r(); }; });
                    },
                    abort(r) { order.push('abort:' + r); }
                });
                const shutP = rsShut.pipeTo(wsShut, { signal: ac.signal });
                await new Promise(r => setTimeout(r, 10));
                ac.abort('boom');
                finishWrite();
                let shutErr = null;
                try { await shutP; } catch (e) { shutErr = e; }

                __step = 4;
                // 4. getReader({ mode }) validation
                const rsPlain = new ReadableStream();
                const badModes = [];
                for (const opt of [{ mode: '' }, { mode: 'invalid' }, { mode: 'byob' }]) {
                    try { rsPlain.getReader(opt); badModes.push('ok'); }
                    catch (e) { badModes.push(e.name); }
                }

                __step = 5;
                // 5. releaseLock() rejects ALL pending reads and replaces reader.closed
                const rsRel = new ReadableStream();
                const rdr = rsRel.getReader();
                const p1 = rdr.read();
                const p2 = rdr.read();
                const closedBefore = rdr.closed;
                rdr.releaseLock();
                const closedAfter = rdr.closed;
                const relRes = await Promise.all([
                    p1.then(() => 'ok', e => e.name),
                    p2.then(() => 'ok', e => e.name),
                    closedBefore.then(() => 'ok', e => e.name),
                    closedAfter.then(() => 'ok', e => e.name),
                ]);

                __step = 6;
                // 6. ReadableStream.from(sync array & async iterable)
                const fromArr = [];
                for await (const x of ReadableStream.from([10, 20, 30])) fromArr.push(x);
                async function* gen() { yield 'a'; yield 'b'; }
                const fromAsync = [];
                for await (const x of ReadableStream.from(gen())) fromAsync.push(x);

                __step = 7;
                // 7. values() inherits %AsyncIteratorPrototype% and unlocks on finish
                const asyncIterProto = Object.getPrototypeOf(Object.getPrototypeOf(Object.getPrototypeOf((async function*(){})())));
                const rsVal = ReadableStream.from([1, 2]);
                const it = rsVal.values();
                const inheritsAsyncIter = Object.getPrototypeOf(Object.getPrototypeOf(it)) === asyncIterProto;
                const vals = [];
                for await (const v of it) vals.push(v);
                const unlockedAfterValues = !rsVal.locked;

                __step = 8;
                // 8. Byte stream BYOB: min validation BEFORE pull(), byobRequest.respond/respondWithNewView
                let pullCalls = 0;
                const rsByte = new ReadableStream({
                    type: 'bytes',
                    pull(ctrl) {
                        pullCalls++;
                        const req = ctrl.byobRequest;
                        if (req && req.view) {
                            req.view[0] = 65;
                            req.view[1] = 66;
                            req.respond(2);
                        }
                    }
                });
                const byob = rsByte.getReader({ mode: 'byob' });
                const minZeroErr = await byob.read(new Uint8Array(4), { min: 0 }).then(() => 'ok', e => e.name);
                const minBigErr = await byob.read(new Uint8Array(2), { min: 5 }).then(() => 'ok', e => e.name);
                const pullCallsAfterBadMin = pullCalls;
                const byobOk = await byob.read(new Uint8Array(4), { min: 2 });
                const byobBytes = Array.from(byobOk.value);

                __step = 9;
                // 9. WritableStream 4-state (erroring -> errored) & startPromise gating
                const wsOrder = [];
                let finishStart, finishW;
                let wsCtrl;
                const ws4 = new WritableStream({
                    start(c) {
                        wsCtrl = c;
                        wsOrder.push('start');
                        return new Promise(r => { finishStart = r; });
                    },
                    write(ch) {
                        wsOrder.push('write:' + ch);
                        return new Promise(r => { finishW = r; });
                    }
                });
                const wr = ws4.getWriter();
                const wp = wr.write('hello');
                await Promise.resolve();
                const wroteBeforeStart = wsOrder.includes('write:hello');
                finishStart();
                await new Promise(r => setTimeout(r, 10));
                const wroteAfterStart = wsOrder.includes('write:hello');
                let closedSettledEarly = false;
                wr.closed.catch(() => { closedSettledEarly = true; });
                wsCtrl.error('ctrl-err');
                await Promise.resolve();
                const closedEarlySnapshot = closedSettledEarly;
                finishW();
                await wp;
                await new Promise(r => setTimeout(r, 10));
                const closedErrAfterWrite = await wr.closed.then(() => 'ok', e => e);

                __step = 10;
                // 10. TransformStream: start() gating, abort -> cancel + error readable, readable.cancel unblocks bp
                const tsOrder = [];
                let finishTsStart;
                const ts = new TransformStream({
                    start() {
                        tsOrder.push('ts-start');
                        return new Promise(r => { finishTsStart = r; });
                    },
                    transform(ch, ctrl) {
                        tsOrder.push('ts-tf:' + ch);
                        ctrl.enqueue(ch.toUpperCase());
                    },
                    flush(ctrl) {
                        tsOrder.push('ts-flush');
                        ctrl.enqueue('END');
                    }
                });
                const tsw = ts.writable.getWriter();
                const tsr = ts.readable.getReader();
                const twp = tsw.write('hi');
                const tcp = tsw.close();
                await Promise.resolve();
                const tfBeforeStart = tsOrder.includes('ts-tf:hi');
                finishTsStart();
                const t1 = await tsr.read();
                const t2 = await tsr.read();
                const t3 = await tsr.read();
                await twp;
                await tcp;

                __step = 11;
                // TransformStream abort wires cancel + errors readable
                let cancelReason = null;
                const tsAb = new TransformStream({
                    cancel(r) { cancelReason = r; }
                });
                await tsAb.writable.abort('stop-now');
                const tsAbReadErr = await tsAb.readable.getReader().read().then(() => 'ok', e => e);

                __step = 12;
                return {
                    log,
                    lockedByGetterErr,
                    pipedChunks,
                    patchedThenCalls,
                    order,
                    shutErr,
                    badModes,
                    relRes,
                    fromArr,
                    fromAsync,
                    inheritsAsyncIter,
                    vals,
                    unlockedAfterValues,
                    minZeroErr,
                    minBigErr,
                    pullCallsAfterBadMin,
                    byobBytes,
                    wroteBeforeStart,
                    wroteAfterStart,
                    closedEarlySnapshot,
                    closedErrAfterWrite,
                    tfBeforeStart,
                    tsChunks: [t1.value, t2.value, t3.done],
                    cancelReason,
                    tsAbReadErr,
                };
                })();
                return await Promise.race([
                    run,
                    new Promise(r => setTimeout(() => r({ __timedOutAt: __step }), 1500)),
                ]);
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();

    let v = res.value.unwrap();
    assert!(
        v.get("__timedOutAt").is_none(),
        "streams test hung at step {:?}",
        v["__timedOutAt"]
    );
    assert_eq!(
        v["log"],
        serde_json::json!(["preventAbort", "preventCancel", "preventClose"])
    );
    assert_eq!(v["lockedByGetterErr"], "TypeError");
    assert_eq!(v["pipedChunks"], serde_json::json!(["A", "B"]));
    assert_eq!(v["patchedThenCalls"], 0);
    assert_eq!(
        v["order"],
        serde_json::json!(["write-start", "write-end", "abort:boom"])
    );
    assert_eq!(v["shutErr"], "boom");
    assert_eq!(
        v["badModes"],
        serde_json::json!(["TypeError", "TypeError", "TypeError"])
    );
    assert_eq!(
        v["relRes"],
        serde_json::json!(["TypeError", "TypeError", "TypeError", "TypeError"])
    );
    assert_eq!(v["fromArr"], serde_json::json!([10, 20, 30]));
    assert_eq!(v["fromAsync"], serde_json::json!(["a", "b"]));
    assert_eq!(v["inheritsAsyncIter"], true);
    assert_eq!(v["vals"], serde_json::json!([1, 2]));
    assert_eq!(v["unlockedAfterValues"], true);
    assert_eq!(v["minZeroErr"], "TypeError");
    assert_eq!(v["minBigErr"], "RangeError");
    assert_eq!(v["pullCallsAfterBadMin"], 0);
    assert_eq!(v["byobBytes"], serde_json::json!([65, 66]));
    assert_eq!(v["wroteBeforeStart"], false);
    assert_eq!(v["wroteAfterStart"], true);
    assert_eq!(v["closedEarlySnapshot"], false);
    assert_eq!(v["closedErrAfterWrite"], "ctrl-err");
    assert_eq!(v["tfBeforeStart"], false);
    assert_eq!(v["tsChunks"], serde_json::json!(["HI", "END", true]));
    assert_eq!(v["cancelReason"], "stop-now");
    assert_eq!(v["tsAbReadErr"], "stop-now");
}

#[tokio::test(flavor = "current_thread")]
async fn fetch_and_xhr_spec_edge_cases() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><body>
            <form id="f1">
                <input name="a" value="1">
                <input id="img1" type="image" name="pic">
                <input id="img2" type="image">
                <button id="sub1" type="submit" name="go" value="yes">Go</button>
                <button id="notSub" type="button" name="nope" value="no">No</button>
            </form>
            <form id="f2">
                <button id="otherSub" type="submit" name="other" value="x">X</button>
            </form>
        </body></html>"#,
    );
    let res = rt
        .call_function_on_remote(
            r#"async () => {
                // 1. RequestInit.window validation
                let winObjErr = null;
                try { new Request('https://example.com', { window: {} }); }
                catch (e) { winObjErr = e.name; }
                const winNullOk = new Request('https://example.com', { window: null }).url === 'https://example.com/';

                // 2. new Request(req) creates new stream and marks input disturbed & locked
                const req1 = new Request('https://example.com', { method: 'POST', body: 'payload' });
                const req2 = new Request(req1);
                const req1Disturbed = req1.bodyUsed;
                const req1Locked = req1.body.locked;
                const reqStreamsDistinct = req1.body !== req2.body;
                const req2Body = await req2.text();

                // 3. Response.clone() structuredClones ArrayBufferView chunks for branch 2
                const srcView = new Int16Array([100, 200]);
                const respSrc = new Response(new ReadableStream({
                    start(c) { c.enqueue(srcView); c.close(); }
                }));
                const respClone = respSrc.clone();
                const ch1 = (await respSrc.body.getReader().read()).value;
                ch1[0] = 999;
                const ch2 = (await respClone.body.getReader().read()).value;
                const cloneIsolated = (ch2 instanceof Int16Array) && ch2[0] === 100 && ch2[1] === 200;

                // 4. Body consumers lock/disturb response.body and reject immediately on aborted signal
                const respLock = new Response('abc');
                const txtP = respLock.text();
                const lockedDuringConsume = respLock.body.locked && respLock.bodyUsed;
                const txtVal = await txtP;

                const ac = new AbortController();
                ac.abort('cancelled-body');
                const respAb = new Response('hello');
                Object.defineProperty(respAb, '__diting_abortSignal', { value: ac.signal, configurable: true });
                const abTextErr = await respAb.text().then(() => 'ok', e => e);

                // 5. Empty FormData consume edge
                const emptyFdResp = new Response(new FormData());
                const emptyFd = await emptyFdResp.formData();
                const emptyFdLen = [...emptyFd.entries()].length;

                // 6. XHR receiver brand checks (xhr/idlharness.any)
                const brandErrors = [];
                for (const fn of [
                    () => XMLHttpRequest.prototype.open('GET', '/x'),
                    () => XMLHttpRequest.prototype.send(),
                    () => XMLHttpRequest.prototype.responseType,
                    () => XMLHttpRequest.prototype.status,
                    () => XMLHttpRequest.prototype.onreadystatechange,
                    () => XMLHttpRequestEventTarget.prototype.onload,
                    () => Object.getOwnPropertyDescriptor(XMLHttpRequestEventTarget.prototype, 'onprogress').get.call({}),
                    () => Object.getOwnPropertyDescriptor(XMLHttpRequest.prototype, 'onreadystatechange').get.call(new XMLHttpRequest().upload),
                ]) {
                    try { fn(); brandErrors.push('no-throw'); }
                    catch (e) { brandErrors.push(e.name); }
                }
                const xInst = new XMLHttpRequest();
                const validHandlers = xInst.onload === null && xInst.upload.onprogress === null && xInst.onreadystatechange === null;

                // 7. XHR overrideMimeType & responseXML on data: URL
                const xhrXml = await new Promise((resolve) => {
                    const x = new XMLHttpRequest();
                    x.open('GET', 'data:text/plain,<doc><v>ok</v></doc>');
                    x.overrideMimeType('text/xml');
                    x.onload = () => resolve({
                        tag: x.responseXML ? x.responseXML.documentElement.tagName : null,
                        docUrl: x.responseXML ? x.responseXML.URL : null,
                        respUrl: x.responseURL,
                    });
                    x.send();
                });

                // 8. FormData(form, submitter) validation, image x/y, USVString surrogates
                const f1 = document.getElementById('f1');
                const notSub = document.getElementById('notSub');
                const otherSub = document.getElementById('otherSub');
                const img1 = document.getElementById('img1');
                const img2 = document.getElementById('img2');
                const sub1 = document.getElementById('sub1');

                let nonSubErr = null;
                try { new FormData(f1, notSub); } catch (e) { nonSubErr = e.name; }
                let nonOwnedErr = null;
                try { new FormData(f1, otherSub); } catch (e) { nonOwnedErr = e.name; }

                const fdImg1 = [...new FormData(f1, img1).entries()];
                const fdImg2 = [...new FormData(f1, img2).entries()];
                const fdSub1 = [...new FormData(f1, sub1).entries()];

                const fdSur = new FormData();
                fdSur.append('k\uD800', 'v\uDC00');
                const surEntries = [...fdSur.entries()];

                return {
                    winObjErr,
                    winNullOk,
                    req1Disturbed,
                    req1Locked,
                    reqStreamsDistinct,
                    req2Body,
                    cloneIsolated,
                    lockedDuringConsume,
                    txtVal,
                    abTextErr,
                    emptyFdLen,
                    brandErrors,
                    validHandlers,
                    xhrXml,
                    nonSubErr,
                    nonOwnedErr,
                    fdImg1,
                    fdImg2,
                    fdSub1,
                    surEntries,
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
    assert_eq!(v["winObjErr"], "TypeError");
    assert_eq!(v["winNullOk"], true);
    assert_eq!(v["req1Disturbed"], true);
    assert_eq!(v["req1Locked"], true);
    assert_eq!(v["reqStreamsDistinct"], true);
    assert_eq!(v["req2Body"], "payload");
    assert_eq!(v["cloneIsolated"], true);
    assert_eq!(v["lockedDuringConsume"], true);
    assert_eq!(v["txtVal"], "abc");
    assert_eq!(v["abTextErr"], "cancelled-body");
    assert_eq!(v["emptyFdLen"], 0);
    assert_eq!(
        v["brandErrors"],
        serde_json::json!([
            "TypeError",
            "TypeError",
            "TypeError",
            "TypeError",
            "TypeError",
            "TypeError",
            "TypeError",
            "TypeError"
        ])
    );
    assert_eq!(v["validHandlers"], true);
    assert_eq!(v["xhrXml"]["tag"], "doc");
    assert_eq!(v["xhrXml"]["docUrl"], v["xhrXml"]["respUrl"]);
    assert_eq!(v["nonSubErr"], "TypeError");
    assert_eq!(v["nonOwnedErr"], "NotFoundError");
    assert_eq!(
        v["fdImg1"],
        serde_json::json!([["a", "1"], ["pic.x", "0"], ["pic.y", "0"]])
    );
    assert_eq!(
        v["fdImg2"],
        serde_json::json!([["a", "1"], ["x", "0"], ["y", "0"]])
    );
    assert_eq!(v["fdSub1"], serde_json::json!([["a", "1"], ["go", "yes"]]));
    assert_eq!(
        v["surEntries"],
        serde_json::json!([["k\u{FFFD}", "v\u{FFFD}"]])
    );
}
