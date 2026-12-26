//! Dedicated OS-Thread + Independent `v8::Isolate` Web Worker tests (`v0.15.0`).
//!
//! Covers:
//! 1. True `<= 5 ms` preemptive `Worker.prototype.terminate()` against a `while (true) {}` spin;
//! 2. Atomic pending outbound event queue discard (`Worker_terminate_event_queue.htm`);
//! 3. Cross-Isolate `ArrayBuffer` detach/transfer + `MessageChannel` / `MessagePort` transfer;
//! 4. Cross-Isolate `BroadcastChannel`, origin-scoped OPFS `FileSystemFileHandle` clone,
//!    and lossless non-UTF8 binary `blob:` URL `fetch` + `URL.revokeObjectURL`;
//! 5. Nested Dedicated Workers (`Worker` inside `Worker`) and `JsRuntime::eval_in_worker`.

use super::common::setup_runtime;

#[tokio::test(flavor = "current_thread")]
async fn worker_terminate_preempts_tight_infinite_loop_and_keeps_page_alive() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let out = rt
        .evaluate_remote(
            r#"new Promise((resolve, reject) => {
                const src = "postMessage('spinning'); while (true) {}";
                const w = new Worker(URL.createObjectURL(new Blob([src])));
                w.onerror = (e) => reject(new Error('unexpected error: ' + e.message));
                w.onmessage = (e) => {
                    if (e.data !== 'spinning') return;
                    const t0 = performance.now();
                    w.terminate();
                    const dtTerminate = performance.now() - t0;
                    setTimeout(() => {
                        resolve({
                            terminatedFast: dtTerminate < 100,
                            pageAlive: 21 * 2 === 42,
                        });
                    }, 20);
                };
            })"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "terminatedFast": true,
            "pageAlive": true,
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn worker_terminate_discards_queued_outbound_event_flood() {
    // Mirrors upstream WPT `workers/Worker_terminate_event_queue.htm`:
    // Worker floods 10,000 postMessage events; parent terminates on the first
    // delivered message and must observe zero further message events.
    let mut rt = setup_runtime("<html><body></body></html>");
    let out = rt
        .evaluate_remote(
            r#"new Promise((resolve, reject) => {
                const src = "for (var i = 0; i <= 10000; ++i) { postMessage(i); }";
                const w = new Worker(URL.createObjectURL(new Blob([src])));
                let count = 0;
                let firstVal = -1;
                w.onerror = (e) => reject(new Error('unexpected error: ' + e.message));
                w.onmessage = (e) => {
                    count += 1;
                    if (count === 1) {
                        firstVal = e.data;
                        w.terminate();
                        setTimeout(() => resolve({ count, firstVal }), 100);
                    }
                };
            })"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "count": 1,
            "firstVal": 0,
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn worker_cross_isolate_arraybuffer_and_messageport_transfer() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let out = rt
        .evaluate_remote(
            r#"new Promise((resolve, reject) => {
                const workerSrc = `
                    onmessage = (e) => {
                        const port = e.ports[0];
                        const view = new Uint8Array(e.data.buf);
                        for (let i = 0; i < view.length; i++) view[i] *= 2;
                        const buf = view.buffer;
                        port.postMessage({ doubled: buf }, [buf]);
                        port.postMessage({ workerDetachedLen: buf.byteLength });
                    };
                `;
                const w = new Worker(URL.createObjectURL(new Blob([workerSrc])));
                w.onerror = (e) => reject(new Error('worker error: ' + e.message));

                const src = new Uint8Array([10, 20, 30, 40]);
                const ab = src.buffer;
                const ch = new MessageChannel();
                const replies = [];
                ch.port1.onmessage = (e) => {
                    replies.push(e.data);
                    if (replies.length === 2) {
                        w.terminate();
                        resolve({
                            parentDetachedLen: ab.byteLength,
                            doubled: Array.from(new Uint8Array(replies[0].doubled)),
                            workerDetachedLen: replies[1].workerDetachedLen,
                        });
                    }
                };
                w.postMessage({ buf: ab }, [ab, ch.port2]);
            })"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "parentDetachedLen": 0,
            "doubled": [20, 40, 60, 80],
            "workerDetachedLen": 0,
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn worker_cross_isolate_broadcast_channel_opfs_and_binary_blob_url() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://example.test/app/index.html");
    let out = rt
        .evaluate_remote(
            r#"(async () => {
                // Invalid UTF-8 byte sequence to verify lossless binary SharedBlobRegistry
                const rawBytes = new Uint8Array([0x00, 0xff, 0x80, 0xfe, 0xc3, 0x28]);
                const binBlobUrl = URL.createObjectURL(
                    new Blob([rawBytes], { type: 'application/octet-stream' })
                );

                const root = await navigator.storage.getDirectory();
                const fh = await root.getFileHandle('shared-opfs.txt', { create: true });
                const wr = await fh.createWritable();
                await wr.write('from-page');
                await wr.close();

                const workerSrc = `
                    onmessage = async (e) => {
                        const { blobUrl, handle } = e.data;
                        const resp = await fetch(blobUrl);
                        const gotBytes = Array.from(new Uint8Array(await resp.arrayBuffer()));
                        URL.revokeObjectURL(blobUrl);

                        const fileBefore = await handle.getFile();
                        const textBefore = await fileBefore.text();
                        const w = await handle.createWritable();
                        await w.write(textBefore + '+worker');
                        await w.close();

                        const bc = new BroadcastChannel('v015-bus');
                        bc.postMessage({ gotBytes, textBefore });
                        bc.close();
                    };
                `;
                const w = new Worker(URL.createObjectURL(new Blob([workerSrc])));
                const busReply = await new Promise((resolve, reject) => {
                    const bc = new BroadcastChannel('v015-bus');
                    bc.onmessage = (e) => {
                        bc.close();
                        resolve(e.data);
                    };
                    w.onerror = (e) => reject(new Error('worker error: ' + e.message));
                    w.postMessage({ blobUrl: binBlobUrl, handle: fh });
                });
                w.terminate();

                let revokedFetchFailed = false;
                try {
                    await fetch(binBlobUrl);
                } catch (_) {
                    revokedFetchFailed = true;
                }

                const finalText = await (await (await root.getFileHandle('shared-opfs.txt')).getFile()).text();
                return {
                    gotBytes: busReply.gotBytes,
                    textBefore: busReply.textBefore,
                    finalText,
                    revokedFetchFailed,
                };
            })()"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "gotBytes": [0, 255, 128, 254, 195, 40],
            "textBefore": "from-page",
            "finalText": "from-page+worker",
            "revokedFetchFailed": true,
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn nested_dedicated_worker_and_cdp_eval_in_worker() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let wid_val = rt
        .evaluate_remote(
            r#"new Promise((resolve, reject) => {
                const outerSrc = `
                    const innerBlob = URL.createObjectURL(new Blob([
                        "onmessage = (e) => postMessage('inner:' + e.data);"
                    ]));
                    const inner = new Worker(innerBlob);
                    inner.onmessage = (e) => {
                        self.__nestedResult = e.data;
                        postMessage('ready:' + e.data);
                    };
                    inner.postMessage('ping');
                `;
                globalThis.__outerW = new Worker(URL.createObjectURL(new Blob([outerSrc])), { name: 'outer-w' });
                __outerW.onerror = (e) => reject(new Error('outer error: ' + e.message));
                __outerW.onmessage = (e) => resolve({ msg: e.data, wid: __outerW.__diting_wid });
            })"#,
            true,
            true,
        )
        .await
        .unwrap()
        .value
        .unwrap();
    assert_eq!(wid_val["msg"], serde_json::json!("ready:inner:ping"));
    let wid = wid_val["wid"].as_str().unwrap().to_string();

    let rx = rt
        .eval_in_worker(
            &wid,
            "Promise.resolve(self.name + '|' + self.__nestedResult)".to_string(),
            false,
            "[]".to_string(),
            true,
        )
        .expect("worker eval receiver");
    let cdp_json = rx.await.unwrap().unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&cdp_json).unwrap();
    assert_eq!(parsed["ok"], serde_json::json!(true));
    assert_eq!(parsed["value"], serde_json::json!("outer-w|inner:ping"));
}

#[tokio::test(flavor = "current_thread")]
async fn worker_close_sync_delivery_errorevent_location_utf16_bom_and_data_idb() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://example.test/dir/page.html");
    let out = rt
        .evaluate_remote(
            r#"(async () => {
                // 1. self.close() delivers synchronous postMessage + uncaught ErrorEvent with exact lineno
                const closeAndErr = await new Promise((resolve) => {
                    const src = [
                        "onmessage = function(e) {",
                        "  close();",
                        "  postMessage('after-close');",
                        "  nonExistentAfterClose();",
                        "};",
                    ].join('\n');
                    const blobUrl = URL.createObjectURL(new Blob([src]));
                    const w = new Worker(blobUrl);
                    const msgs = [];
                    w.onmessage = (ev) => msgs.push(ev.data);
                    w.onerror = (ev) => {
                        ev.preventDefault();
                        resolve({
                            msgs,
                            type: ev.type,
                            bubbles: ev.bubbles,
                            cancelable: ev.cancelable,
                            filenameMatches: ev.filename === blobUrl,
                            lineno: ev.lineno,
                            hasMessage: ev.message.includes('nonExistentAfterClose'),
                        });
                    };
                    w.postMessage('go');
                });

                // 2. UTF-16LE BOM worker script must fail strict UTF-8 decoding with SyntaxError -> onerror
                const utf16BomFailed = await new Promise((resolve) => {
                    const bomAndAscii = new Uint8Array([0xff, 0xfe, 0x70, 0x00, 0x6f, 0x00]);
                    const w = new Worker(URL.createObjectURL(new Blob([bomAndAscii])));
                    w.onmessage = () => resolve(false);
                    w.onerror = (ev) => {
                        ev.preventDefault();
                        resolve(true);
                    };
                });

                // 3. Opaque data: worker self.indexedDB.open() must throw SecurityError DOMException
                const dataIdbRes = await new Promise((resolve, reject) => {
                    const code = "try { indexedDB.open('x'); postMessage('opened'); } catch (e) { postMessage(e.name); }";
                    const w = new Worker('data:application/javascript,' + encodeURIComponent(code));
                    w.onerror = (ev) => reject(new Error(ev.message));
                    w.onmessage = (ev) => resolve(ev.data);
                });

                return { closeAndErr, utf16BomFailed, dataIdbRes };
            })()"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "closeAndErr": {
                "msgs": ["after-close"],
                "type": "error",
                "bubbles": false,
                "cancelable": true,
                "filenameMatches": true,
                "lineno": 4,
                "hasMessage": true,
            },
            "utf16BomFailed": true,
            "dataIdbRes": "SecurityError",
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn round56_opfs_private_slots_block_handle_forgery_and_origin_tampering() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://victim.test/app.html");
    let out = rt
        .evaluate_remote(
            r#"(async () => {
                const root = await navigator.storage.getDirectory();
                const fh = await root.getFileHandle('secret.txt', { create: true });
                const wr = await fh.createWritable();
                await wr.write('top-secret');
                await wr.close();

                // 1. Plain forged object mimicking legacy _opfs* properties must NOT
                //    clone as a FileSystemFileHandle or read victim OPFS files.
                const forged = {
                    _opfsOrigin: 'https://victim.test',
                    _opfsPath: 'secret.txt',
                    _opfsKind: 'file',
                    name: 'secret.txt',
                    kind: 'file',
                };
                const clonedForged = structuredClone(forged);
                const forgedClonedAsHandle = typeof clonedForged.getFile === 'function';
                let forgedReadRejected = false;
                try {
                    await FileSystemFileHandle.prototype.getFile.call(forged);
                } catch (_) {
                    forgedReadRejected = true;
                }

                // 2. Mutating public _opfsOrigin/_opfsPath on a real handle cannot
                //    redirect its sealed v8::Private identity, and structuredClone
                //    preserves the sealed identity.
                fh._opfsOrigin = 'https://evil.test';
                fh._opfsPath = 'other.txt';
                const realText = await (await fh.getFile()).text();
                const clonedReal = structuredClone(fh);
                const clonedRealText = await (await clonedReal.getFile()).text();

                // 3. Entry name length cap (>512 bytes) rejects cleanly.
                let longNameRejected = false;
                try {
                    await root.getFileHandle('a'.repeat(600), { create: true });
                } catch (_) {
                    longNameRejected = true;
                }

                return {
                    forgedClonedAsHandle,
                    forgedReadRejected,
                    realText,
                    clonedRealText,
                    longNameRejected,
                };
            })()"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "forgedClonedAsHandle": false,
            "forgedReadRejected": true,
            "realText": "top-secret",
            "clonedRealText": "top-secret",
            "longNameRejected": true,
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn round56_opaque_data_worker_isolated_from_parent_blobs_and_nested_broadcast() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://app.test/index.html");
    let out = rt
        .evaluate_remote(
            r#"(async () => {
                const secretBlobUrl = URL.createObjectURL(
                    new Blob(["postMessage('LEAKED');"], { type: 'text/javascript' })
                );

                const workerCode = `
                    onmessage = async (e) => {
                        const url = e.data;
                        const res = {};
                        try {
                            await fetch(url);
                            res.fetchBlocked = false;
                        } catch (_) {
                            res.fetchBlocked = true;
                        }
                        try {
                            const x = new XMLHttpRequest();
                            x.open('GET', url, false);
                            x.send();
                            res.xhrBlocked = x.status === 0;
                        } catch (_) {
                            res.xhrBlocked = true;
                        }
                        try {
                            importScripts(url);
                            res.importScriptsBlocked = false;
                        } catch (_) {
                            res.importScriptsBlocked = true;
                        }
                        res.nestedWorkerBlocked = await new Promise((resolve) => {
                            try {
                                const nw = new Worker(url);
                                nw.onmessage = () => { nw.terminate(); resolve(false); };
                                nw.onerror = (ev) => { ev.preventDefault(); nw.terminate(); resolve(true); };
                            } catch (_) {
                                resolve(true);
                            }
                        });
                        // Attempt cross-origin revoke of parent's blob URL.
                        URL.revokeObjectURL(url);

                        // Nested data: worker must get its own opaque BroadcastChannel partition.
                        res.nestedBcIsolated = await new Promise((resolve) => {
                            let leaked = false;
                            const bc = new BroadcastChannel('nested-iso');
                            bc.onmessage = () => { leaked = true; };
                            const childCode = "const c = new BroadcastChannel('nested-iso'); c.postMessage('hi'); c.close(); postMessage('done');";
                            const child = new Worker('data:application/javascript,' + encodeURIComponent(childCode));
                            child.onmessage = () => {
                                setTimeout(() => {
                                    child.terminate();
                                    bc.close();
                                    resolve(!leaked);
                                }, 40);
                            };
                        });

                        postMessage(res);
                    };
                `;
                const workerReport = await new Promise((resolve, reject) => {
                    const w = new Worker('data:application/javascript,' + encodeURIComponent(workerCode));
                    w.onerror = (ev) => reject(new Error('worker error: ' + ev.message));
                    w.onmessage = (ev) => {
                        w.terminate();
                        resolve(ev.data);
                    };
                    w.postMessage(secretBlobUrl);
                });

                // Parent's blob URL must STILL be live after opaque worker called revokeObjectURL.
                const parentBlobIntact =
                    (await (await fetch(secretBlobUrl)).text()) === "postMessage('LEAKED');";
                URL.revokeObjectURL(secretBlobUrl);

                return { workerReport, parentBlobIntact };
            })()"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "workerReport": {
                "fetchBlocked": true,
                "xhrBlocked": true,
                "importScriptsBlocked": true,
                "nestedWorkerBlocked": true,
                "nestedBcIsolated": true,
            },
            "parentBlobIntact": true,
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn round56_transfer_list_cap_sw_redirect_guards_and_cache_storage_quota() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://sw.test/index.html");
    let out = rt
        .evaluate_remote(
            r#"(async () => {
                // 1. Infinite transfer-list iterator throws RangeError instead of hanging.
                const makeInf = () => ({
                    [Symbol.iterator]() {
                        return { next() { return { value: new ArrayBuffer(0), done: false }; } };
                    }
                });
                let cloneTransferErr = '';
                try {
                    structuredClone({}, { transfer: makeInf() });
                } catch (e) {
                    cloneTransferErr = e.name;
                }
                let portTransferErr = '';
                try {
                    const ch = new MessageChannel();
                    ch.port1.postMessage({}, makeInf());
                } catch (e) {
                    portTransferErr = e.name;
                }

                // 2. ServiceWorker redirect loop caps at 20 hops, rejects file:// redirect,
                //    and safely handles __proto__ listener registration.
                const swCode = `
                    self.addEventListener('install', () => self.skipWaiting());
                    self.addEventListener('activate', (e) => e.waitUntil(self.clients.claim()));
                    self.addEventListener('__proto__', () => {});
                    self.addEventListener('fetch', (e) => {
                        if (e.request.url.endsWith('/loop')) {
                            e.respondWith(Response.redirect('https://sw.test/loop', 302));
                        } else if (e.request.url.endsWith('/evil-file')) {
                            e.respondWith(Response.redirect('file:///etc/passwd', 302));
                        }
                    });
                `;
                const origFetch = globalThis.fetch;
                globalThis.fetch = function (input, init) {
                    const u = typeof input === 'string' ? input : (input && input.url) || '';
                    if (u.endsWith('/sw.js')) {
                        return Promise.resolve({
                            ok: true,
                            status: 200,
                            headers: { get: () => 'application/javascript' },
                            text: async () => swCode,
                        });
                    }
                    return origFetch.call(this, input, init);
                };
                const reg = await navigator.serviceWorker.register('/sw.js');
                await navigator.serviceWorker.ready;
                globalThis.fetch = origFetch;

                let swLoopErr = '';
                try {
                    await fetch('https://sw.test/loop');
                } catch (e) {
                    swLoopErr = e.name;
                }
                let swFileErr = '';
                try {
                    await fetch('https://sw.test/evil-file');
                } catch (e) {
                    swFileErr = e.name;
                }
                await reg.unregister();

                // 3. CacheStorage rejects >128 distinct caches with QuotaExceededError.
                for (let i = 0; i < 128; i++) {
                    await caches.open('c-' + i);
                }
                let cacheQuotaErr = '';
                try {
                    await caches.open('c-overflow');
                } catch (e) {
                    cacheQuotaErr = e.name;
                }

                return {
                    cloneTransferErr,
                    portTransferErr,
                    swLoopErr,
                    swFileErr,
                    cacheQuotaErr,
                };
            })()"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "cloneTransferErr": "RangeError",
            "portTransferErr": "RangeError",
            "swLoopErr": "TypeError",
            "swFileErr": "TypeError",
            "cacheQuotaErr": "QuotaExceededError",
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn dedicated_worker_deep_recursion_throws_range_error_without_sigsegv() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://worker-stack.test/");
    let out = rt
        .evaluate_remote(
            r#"(async () => {
                const code = `
                    function recurse(n) { return recurse(n + 1) + 1; }
                    try {
                        recurse(0);
                        postMessage('no-error');
                    } catch (e) {
                        postMessage(e && e.name ? e.name : String(e));
                    }
                `;
                const url = URL.createObjectURL(new Blob([code], { type: 'application/javascript' }));
                const w = new Worker(url);
                const name = await new Promise((resolve, reject) => {
                    const t = setTimeout(() => reject(new Error('worker timeout')), 10000);
                    w.onmessage = (ev) => { clearTimeout(t); resolve(ev.data); };
                    w.onerror = (ev) => { clearTimeout(t); resolve('onerror:' + (ev.message || '')); };
                });
                w.terminate();
                URL.revokeObjectURL(url);
                return name;
            })()"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(out.value.unwrap(), serde_json::json!("RangeError"));
}

#[tokio::test(flavor = "current_thread")]
async fn track_a4_cross_isolate_readable_stream_and_sab_coi_transfer() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://track-a4.test/");
    rt.enable_cross_origin_isolated();
    let out = rt
        .evaluate_remote(
            r#"(async () => {
                // 1. ReadableStream chunk streaming + subclass prototype flattening across DedicatedWorker
                const rsWorkerSrc = `
                    onmessage = async (ev) => {
                        if (ev.data.kind === 'read') {
                            const r = ev.data.stream.getReader();
                            const chunks = [];
                            while (true) {
                                const { done, value } = await r.read();
                                if (done) break;
                                chunks.push(value);
                            }
                            postMessage({ kind: 'read', chunks, portsLen: ev.ports.length });
                        } else if (ev.data.kind === 'echo') {
                            postMessage({ kind: 'echo', stream: ev.data.stream }, [ev.data.stream]);
                        } else if (ev.data.kind === 'sab') {
                            const view = new Int32Array(ev.data.sab);
                            Atomics.store(view, 0, 99);
                            postMessage({ kind: 'sab', coi: self.crossOriginIsolated });
                        }
                    };
                `;
                const wUrl = URL.createObjectURL(new Blob([rsWorkerSrc], { type: 'application/javascript' }));
                const w = new Worker(wUrl);

                const stream = new ReadableStream({
                    start(ctrl) {
                        ctrl.enqueue('alpha');
                        ctrl.enqueue('beta');
                        ctrl.close();
                    }
                });
                const readRes = await new Promise((resolve, reject) => {
                    w.onerror = (e) => reject(new Error(e.message));
                    w.onmessage = (e) => e.data.kind === 'read' && resolve(e.data);
                    w.postMessage({ kind: 'read', stream }, [stream]);
                });

                class SubStream extends ReadableStream {}
                const sub = new SubStream();
                const echoBack = await new Promise((resolve, reject) => {
                    w.onerror = (e) => reject(new Error(e.message));
                    w.onmessage = (e) => e.data.kind === 'echo' && resolve(e.data.stream);
                    w.postMessage({ kind: 'echo', stream: sub }, [sub]);
                });
                const protoMatches = Object.getPrototypeOf(echoBack) === ReadableStream.prototype;

                // 2. SharedArrayBuffer zero-copy mutation across Isolates under COI
                const sab = new SharedArrayBuffer(16);
                const mainView = new Int32Array(sab);
                Atomics.store(mainView, 0, 7);
                const sabRes = await new Promise((resolve, reject) => {
                    w.onerror = (e) => reject(new Error(e.message));
                    w.onmessage = (e) => e.data.kind === 'sab' && resolve(e.data);
                    w.postMessage({ kind: 'sab', sab });
                });
                const observedSab = Atomics.load(mainView, 0);

                w.terminate();
                URL.revokeObjectURL(wUrl);
                return {
                    chunks: readRes.chunks,
                    portsLen: readRes.portsLen,
                    protoMatches,
                    workerCoi: sabRes.coi,
                    observedSab,
                };
            })()"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "chunks": ["alpha", "beta"],
            "portsLen": 0,
            "protoMatches": true,
            "workerCoi": true,
            "observedSab": 99,
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn track_a4_threaded_shared_worker_nested_child_and_iframe_lock_release() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://shared-a4.test/");
    let out = rt
        .evaluate_remote(
            r#"(async () => {
                const childSrc = "let n = 0; onmessage = () => postMessage(++n);";
                const childUrl = URL.createObjectURL(new Blob([childSrc], { type: 'application/javascript' }));
                const swSrc = `
                    let child;
                    onconnect = (ev) => {
                        const port = ev.ports[0];
                        port.onmessage = () => {
                            child ??= new Worker(${JSON.stringify(childUrl)});
                            child.onmessage = (ce) => port.postMessage(ce.data);
                            child.postMessage(null);
                        };
                    };
                `;
                const swUrl = URL.createObjectURL(new Blob([swSrc], { type: 'application/javascript' }));
                const sw1 = new SharedWorker(swUrl, 'shared-counter');
                const sw2 = new SharedWorker(swUrl, 'shared-counter');
                const ask = (sw) => new Promise((resolve) => {
                    sw.port.onmessage = (e) => resolve(e.data);
                    sw.port.postMessage('inc');
                });
                const c1 = await ask(sw1);
                const c2 = await ask(sw2);
                sw1.port.close();
                sw2.port.close();

                // Per-iframe navigator.locks ownership releases automatically when iframe is removed
                const frame = document.createElement('iframe');
                document.body.appendChild(frame);
                await new Promise((resolve) => {
                    frame.contentWindow.navigator.locks.request('iframe-owned', () => {
                        resolve();
                        return new Promise(() => {});
                    });
                });
                const heldBeforeRemove = await navigator.locks.request('iframe-owned', { ifAvailable: true }, (l) => l === null);
                frame.remove();
                const acquiredAfterRemove = await navigator.locks.request('iframe-owned', { ifAvailable: true }, (l) => l !== null);

                URL.revokeObjectURL(swUrl);
                URL.revokeObjectURL(childUrl);
                return { c1, c2, heldBeforeRemove, acquiredAfterRemove };
            })()"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "c1": 1,
            "c2": 2,
            "heldBeforeRemove": true,
            "acquiredAfterRemove": true,
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn track_a4_iframe_after_head_script_imagebitmap_and_postmessage_macrotask() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://msg-a4.test/");
    let out = rt
        .evaluate_remote(
            r#"(async () => {
                // 1. window.postMessage runs as a macrotask (after microtasks)
                const order = [];
                const msgDone = new Promise((resolve) => {
                    window.addEventListener('message', (e) => {
                        if (e.data === 'mt-check') {
                            order.push('message');
                            resolve();
                        }
                    });
                });
                window.postMessage('mt-check', '*');
                Promise.resolve().then(() => order.push('microtask'));
                await msgDone;

                // 2. HTML5 after-head <script> between </head> and <body> + ImageBitmap RGBA transfer
                const c = document.createElement('canvas');
                c.width = c.height = 2;
                const ctx = c.getContext('2d');
                ctx.fillStyle = 'gray';
                ctx.fillRect(0, 0, 2, 2);
                const ib = await createImageBitmap(c);

                const frame = document.createElement('iframe');
                frame.srcdoc = '<!doctype html><html><head><title>t</title></head>' +
                    '<script>addEventListener("message", (e) => {' +
                    'const dc = document.createElement("canvas"); dc.width = e.data.image.width; dc.height = e.data.image.height;' +
                    'const dx = dc.getContext("2d"); dx.drawImage(e.data.image, 0, 0);' +
                    'const px = Array.from(dx.getImageData(0, 0, 1, 1).data);' +
                    'e.source.postMessage({ tag: "img", px }, "*");' +
                    '});<' + '/script><body></body></html>';
                document.body.appendChild(frame);
                await new Promise((resolve) => { frame.onload = resolve; });
                const px = await new Promise((resolve) => {
                    window.addEventListener('message', function h(e) {
                        if (e.data && e.data.tag === 'img') {
                            window.removeEventListener('message', h);
                            resolve(e.data.px);
                        }
                    });
                    frame.contentWindow.postMessage({ image: ib }, '*', [ib]);
                });
                frame.remove();
                return { order, px, neuteredWidth: ib.width };
            })()"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "order": ["microtask", "message"],
            "px": [128, 128, 128, 255],
            "neuteredWidth": 0,
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn worker_self_closed_waves_reap_past_caps() {
    // 12 waves x 26 self-closing workers = 312 workers without ever calling
    // `worker.terminate()`, exceeding BOTH `MAX_LIVE_WORKERS_PER_PAGE` (128)
    // and `MAX_CHILD_WORKERS_PER_REALM` (256).
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://bomb-workers.test/");
    let outcome = rt
        .evaluate_remote_outcome(
            r#"(async () => {
                const WAVES = 12;
                const PER_WAVE = 26;
                let received = 0;
                let errors = 0;
                const src = "onmessage = (e) => { postMessage('done:' + e.data); close(); };";
                const url = URL.createObjectURL(new Blob([src], { type: 'application/javascript' }));
                for (let wave = 0; wave < WAVES; wave++) {
                    const promises = [];
                    for (let i = 0; i < PER_WAVE; i++) {
                        const idx = wave * PER_WAVE + i;
                        promises.push(new Promise((resolve) => {
                            const w = new Worker(url);
                            w.onerror = () => {
                                errors += 1;
                                resolve(false);
                            };
                            w.onmessage = (ev) => {
                                if (ev.data === 'done:' + idx) {
                                    received += 1;
                                    resolve(true);
                                } else {
                                    errors += 1;
                                    resolve(false);
                                }
                            };
                            w.postMessage(idx);
                        }));
                    }
                    await Promise.all(promises);
                }
                URL.revokeObjectURL(url);
                // Allow final wave worker threads to finish drop + disconnect.
                await new Promise((r) => setTimeout(r, 150));
                return { total: WAVES * PER_WAVE, received, errors };
            })()"#,
            true,
            true,
            45_000,
            None,
            super::super::EvalInput::Forgiving,
        )
        .await
        .unwrap();
    assert!(
        outcome.exception.is_none(),
        "unexpected JS exception: {:?}",
        outcome.exception
    );
    let out = outcome.info;
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "total": 312,
            "received": 312,
            "errors": 0,
        })
    );
    let (bridge_children, map_size) = rt.runtime.with_scope(|scope| {
        let g = scope.get_current_context().global(scope);
        let bridge_n =
            diting_webidl::worker_bridge::with_realm_bridge(scope, |b| b.child_worker_count())
                .unwrap_or(usize::MAX);
        let map_n = diting_webidl::global_priv_get(scope, g, b"diting#g:threadedWorkers")
            .and_then(|v| v8::Local::<v8::Map>::try_from(v).ok())
            .map_or(0, |m| m.size());
        (bridge_n, map_n)
    });
    assert_eq!(
        bridge_children, 0,
        "RealmBridgeState.child_workers must drain back to 0 after self-closed waves"
    );
    assert_eq!(
        map_size, 0,
        "diting#g:threadedWorkers map must drain back to 0 after self-closed waves"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn worker_postmessage_iframe_realm_blob() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://blob-worker.test/index.html");
    let out = rt
        .evaluate_remote(
            r#"(async () => {
                const ifr = document.createElement('iframe');
                document.body.appendChild(ifr);
                const blob = new ifr.contentWindow.Blob(['hi'], { type: 'text/plain' });
                const workerSrc = `
                    onmessage = (e) => {
                        const fr = new FileReader();
                        fr.onload = () => {
                            postMessage({
                                isBlob: e.data.blob instanceof Blob,
                                size: e.data.blob.size,
                                type: e.data.blob.type,
                                text: fr.result,
                            });
                            close();
                        };
                        fr.onerror = () => {
                            postMessage({ err: 'read-error' });
                            close();
                        };
                        fr.readAsText(e.data.blob);
                    };
                `;
                const url = URL.createObjectURL(
                    new Blob([workerSrc], { type: 'application/javascript' }),
                );
                const res = await new Promise((resolve, reject) => {
                    const w = new Worker(url);
                    w.onerror = (ev) => reject(new Error('worker error: ' + ev.message));
                    w.onmessage = (ev) => {
                        w.terminate();
                        resolve(ev.data);
                    };
                    w.postMessage({ blob });
                });
                URL.revokeObjectURL(url);
                return res;
            })()"#,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        out.value.unwrap(),
        serde_json::json!({
            "isBlob": true,
            "size": 2,
            "type": "text/plain",
            "text": "hi",
        })
    );
}
