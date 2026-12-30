//! Regression tests for native Rust WebIDL post-D2b audit fixes.
use super::common::setup_runtime;

#[test]
fn utf8_multibyte_boundaries_and_overflow_guards_do_not_panic() {
    let mut rt = setup_runtime("<!doctype html><html><body><div id='d'></div></body></html>");
    let res = rt
        .evaluate(
            r#"(() => {
                const d = document.getElementById('d');
                d.style.color = '😀😀';
                void d.style.color;
                d.style.textEmphasisStyle = '😀😀';
                void getComputedStyle(d).textEmphasis;

                let cssNumErr = false;
                try { CSSNumericValue.parse('😀😀)'); } catch { cssNumErr = true; }

                const ff1 = new FontFace('f', 'local(x)', { style: '😀😀' });
                const ff2 = new FontFace('f', 'local(x)', { style: 'oblique 10😀' });
                const ff3 = new FontFace('f', 'local(x)', { unicodeRange: '😀' });

                if (typeof d.setHTMLUnsafe === 'function') {
                    d.setHTMLUnsafe('<a href="1234567890😀">x</a><p 😀="1"></p>');
                }
                if (typeof d.setHTML === 'function') {
                    try { d.setHTML('<a href="1234567890😀">x</a><p 😀="1"></p>'); } catch {}
                }

                const ifr = document.createElement('iframe');
                ifr.srcdoc = '<p>hello中文</p><ab😀cd>';
                document.body.appendChild(ifr);
                ifr.remove();

                const xml1 = new DOMParser().parseFromString('<?pi\u00A0data?><r/>', 'text/xml');
                const xml2 = new DOMParser().parseFromString('<!123456😀 ><r/>', 'text/xml');

                const inpTime = document.createElement('input');
                inpTime.type = 'time';
                inpTime.value = '12:😀';
                const inpDt = document.createElement('input');
                inpDt.type = 'datetime-local';
                inpDt.value = '2024-01-01T12:😀';

                const inpDate = document.createElement('input');
                inpDate.type = 'date';
                inpDate.min = '2024-01-😀';
                inpDate.value = '2020-01-01';
                void inpDate.validationMessage;

                const inpNum = document.createElement('input');
                inpNum.type = 'number';
                inpNum.value = '0';
                inpNum.stepDown(-2147483648);

                const twRoot = document.createElement('div');
                const fakeNode = document.createElement('span');
                twRoot.appendChild(fakeNode);
                Object.defineProperty(fakeNode, 'nodeType', { value: 33, configurable: true });
                const twHit = document.createTreeWalker(twRoot).firstChild();

                return JSON.stringify({
                    cssNumErr,
                    ffStatuses: [ff1.status, ff2.status, ff3.status],
                    timeVal: inpTime.value,
                    dtVal: inpDt.value,
                    xmlOk: !!xml1 && !!xml2,
                    twNull: twHit === null,
                });
            })()"#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(res.as_str().unwrap()).unwrap();
    assert_eq!(v["cssNumErr"], true);
    assert_eq!(v["timeVal"], "");
    assert_eq!(v["dtVal"], "");
    assert_eq!(v["xmlOk"], true);
    assert_eq!(v["twNull"], true);
}

#[test]
fn path2d_imagedata_font_metrics_and_recursion_guards() {
    let mut rt = setup_runtime("<!doctype html><html><body><canvas id='c'></canvas></body></html>");
    let res = rt
        .evaluate(
            r#"(() => {
                const p = new Path2D();
                // Must finish in O(1), not loop on 1e20 or Infinity
                p.arc(0, 0, 10, 0, -1e20, false);
                p.arc(0, 0, 10, 0, Infinity, false);

                let negArcName = '';
                try { p.arc(0, 0, -1, 0, 1); } catch (e) { negArcName = e.name; }
                let negEllName = '';
                try { p.ellipse(0, 0, 5, -2, 0, 0, 1); } catch (e) { negEllName = e.name; }
                let symArcType = false;
                try { p.arc(0, 0, Symbol(), 0, 1); } catch (e) { symArcType = e instanceof TypeError; }

                let infImgErr = false;
                try { new ImageData(Infinity, 1); } catch (e) { infImgErr = e instanceof TypeError; }
                let hugeImgName = '';
                try { new ImageData(100000, 100000); } catch (e) { hugeImgName = e.name; }

                const c = document.getElementById('c');
                const ctx = c.getContext('2d');
                const negCid = ctx.createImageData(-4, -5);
                let zeroGidName = '';
                try { ctx.getImageData(0, 0, 0, 1); } catch (e) { zeroGidName = e.name; }

                // Detached ArrayBuffer in Response & _bodyToUint8Array must not panic
                let detachedRespErr = false;
                if (typeof ArrayBuffer.prototype.transfer === 'function') {
                    const ab = new ArrayBuffer(8);
                    ab.transfer();
                    try { new Response(ab); } catch (e) { detachedRespErr = e instanceof TypeError; }
                    if (typeof globalThis._bodyToUint8Array === 'function') {
                        try { globalThis._bodyToUint8Array(ab); } catch {}
                    }
                } else {
                    detachedRespErr = true;
                }

                // Non-BMP codepoint must not collide with BMP kerning lane ("T\u{10061}" vs "Ua")
                ctx.font = '20px Arial';
                const wT = ctx.measureText('T').width;
                const wAstral = ctx.measureText('\u{10061}').width;
                const wPair = ctx.measureText('T\u{10061}').width;
                const astralNoKern = Math.abs(wPair - (wT + wAstral)) < 1e-4;

                // Cyclic object in XSLTProcessor and deep calc() in DOMMatrix must not stack-overflow
                const cyc = { nodeType: 1, localName: 'div', childNodes: [] };
                cyc.childNodes.push(cyc);
                const xp = new XSLTProcessor();
                xp.importStylesheet({
                    nodeType: 1,
                    localName: 'stylesheet',
                    childNodes: [{ nodeType: 1, localName: 'template', childNodes: [cyc] }],
                });
                void xp.transformToDocument({ nodeType: 1, localName: 'r' });

                let deepCalcErr = false;
                try {
                    new DOMMatrix('translate(calc(' + '('.repeat(200) + '1px' + ')'.repeat(200) + '))');
                } catch {
                    deepCalcErr = true;
                }

                const iterJoinUndef = [1, 2].values().join(undefined);

                const savedET = window.EventTarget;
                window.EventTarget = null;
                const navOk = navigation.currentEntry !== undefined;
                window.EventTarget = savedET;

                return JSON.stringify({
                    negArcName,
                    negEllName,
                    symArcType,
                    infImgErr,
                    hugeImgName,
                    cidDims: [negCid.width, negCid.height, negCid.data.length],
                    zeroGidName,
                    detachedRespErr,
                    astralNoKern,
                    deepCalcErr,
                    iterJoinUndef,
                    navOk,
                });
            })()"#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(res.as_str().unwrap()).unwrap();
    assert_eq!(v["negArcName"], "IndexSizeError");
    assert_eq!(v["negEllName"], "IndexSizeError");
    assert_eq!(v["symArcType"], true);
    assert_eq!(v["infImgErr"], true);
    assert_eq!(v["hugeImgName"], "IndexSizeError");
    assert_eq!(v["cidDims"], serde_json::json!([4, 5, 80]));
    assert_eq!(v["zeroGidName"], "IndexSizeError");
    assert_eq!(v["detachedRespErr"], true);
    assert_eq!(v["astralNoKern"], true);
    assert_eq!(v["deepCalcErr"], true);
    assert_eq!(v["iterJoinUndef"], "1,2");
    assert_eq!(v["navOk"], true);
}

#[tokio::test(flavor = "current_thread")]
async fn videoframe_copyto_shared_and_detached_buffers_and_timer_guards() {
    let mut rt = setup_runtime("<body></body>");
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                // 1. _mtWindow uncaught exception must not wedge timer wheel
                try { _mtWindow(() => { throw new Error('boom'); }); } catch {}

                // 2. Null-prototype timer callback must still execute
                let nullProtoRan = false;
                const nullFn = Object.setPrototypeOf(() => { nullProtoRan = true; }, null);
                setTimeout(nullFn, 0);

                // 3. setTimeout(fn, Symbol()) must throw TypeError AND never fire fn
                let symFired = false;
                let symThrew = false;
                try {
                    setTimeout(() => { symFired = true; }, Symbol());
                } catch (e) {
                    symThrew = e instanceof TypeError;
                }

                // 4. clearTimeout must cancel setInterval, and string ID must cancel setTimeout
                let ivCount = 0;
                const ivId = setInterval(() => { ivCount++; }, 1);
                clearTimeout(ivId);

                let strClearedRan = false;
                const stId = setTimeout(() => { strClearedRan = true; }, 1);
                clearTimeout(String(stId));

                await new Promise(r => setTimeout(r, 25));

                // 5. VideoFrame.copyTo on SharedArrayBuffer view & detached ArrayBuffer
                const vf = new VideoFrame(new Uint8Array(16).fill(42), {
                    format: 'RGBA',
                    codedWidth: 2,
                    codedHeight: 2,
                    timestamp: 0,
                });
                let sabOk = true;
                if (typeof SharedArrayBuffer === 'function') {
                    const sabView = new Uint8Array(new SharedArrayBuffer(16));
                    await vf.copyTo(sabView);
                    sabOk = sabView[0] === 42 && sabView[15] === 42;
                }
                let detachedRejected = true;
                if (typeof ArrayBuffer.prototype.transfer === 'function') {
                    const ab = new ArrayBuffer(16);
                    ab.transfer();
                    detachedRejected = false;
                    try {
                        await vf.copyTo(ab);
                    } catch {
                        detachedRejected = true;
                    }
                }
                vf.close();

                return JSON.stringify({
                    nullProtoRan,
                    symThrew,
                    symFired,
                    ivCount,
                    strClearedRan,
                    sabOk,
                    detachedRejected,
                });
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["nullProtoRan"], true);
    assert_eq!(v["symThrew"], true);
    assert_eq!(v["symFired"], false);
    assert_eq!(v["ivCount"], 0);
    assert_eq!(v["strClearedRan"], false);
    assert_eq!(v["sabOk"], true);
    assert_eq!(v["detachedRejected"], true);
}

#[tokio::test(flavor = "current_thread")]
async fn runtime_patch_slots_and_mo_map_do_not_leak() {
    let mut rt = setup_runtime("<!doctype html><html><body><div id='root'></div></body></html>");
    let base_slots = rt.runtime.with_scope(|scope| {
        let g = scope.get_current_context().global(scope);
        diting_webidl::patch_slots_len(scope, g)
    });
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                const patchGlobalGone = typeof globalThis.__diting_patch_slots === 'undefined';

                // 1. document.implementation + DOMParser documents
                for (let i = 0; i < 5; i++) {
                    const d = new DOMParser().parseFromString('<p>hi</p>', 'text/html');
                    void d.implementation.hasFeature();
                    void document.implementation.createHTMLDocument('t');
                }
                void document.links.length;

                // 2. customElements.whenDefined
                void customElements.whenDefined('x-never-' + Math.random().toString(36).slice(2));

                // 3. navigator.locks.request
                let lockVal = 0;
                await navigator.locks.request('l1', () => { lockVal = 7; });

                // 4. MediaSource + SourceBuffer + TimeRanges
                const ms = new MediaSource();
                const vid = document.createElement('video');
                ms._attachToElement(vid);
                await new Promise(r => setTimeout(r, 5));
                const sb = ms.addSourceBuffer('video/mp4; codecs="avc1.42E01E"');
                sb.appendBuffer(new Uint8Array(64));
                await new Promise(r => queueMicrotask(r));
                void sb.buffered;

                // 5. WebGL loseContext / restoreContext
                const cv = document.createElement('canvas');
                cv.addEventListener('webglcontextlost', e => e.preventDefault());
                const gl = cv.getContext('webgl');
                const lc = gl.getExtension('WEBGL_lose_context');
                lc.loseContext();
                await new Promise(r => setTimeout(r, 5));
                lc.restoreContext();
                await new Promise(r => setTimeout(r, 5));

                // 6. Worker with URL object + multiple pre-boot postMessages + terminate
                const wBlob = new Blob(['onmessage = e => postMessage(e.data * 2);']);
                const wUrl = new URL(URL.createObjectURL(wBlob));
                const w = new Worker(wUrl);
                const wOut = [];
                const wDone = new Promise(resolve => {
                    w.onmessage = e => {
                        wOut.push(e.data);
                        if (wOut.length >= 2) resolve();
                    };
                    setTimeout(resolve, 3000);
                });
                w.postMessage(3);
                w.postMessage(5);
                await wDone;
                w.terminate();

                // 7. Iframe creation, postMessage, and removal
                for (let i = 0; i < 3; i++) {
                    const ifr = document.createElement('iframe');
                    document.body.appendChild(ifr);
                    ifr.contentWindow.postMessage({ n: i }, '*');
                    await new Promise(r => queueMicrotask(r));
                    ifr.remove();
                }

                // 8. MutationObserver __moById cleanup on disconnect()
                const moBefore = globalThis.__moById ? globalThis.__moById.size : 0;
                for (let i = 0; i < 10; i++) {
                    const mo = new MutationObserver(() => {});
                    mo.observe(document.body, { childList: true });
                    mo.disconnect();
                }
                const moAfter = globalThis.__moById ? globalThis.__moById.size : 0;

                return JSON.stringify({
                    patchGlobalGone,
                    lockVal,
                    wOut,
                    moDelta: moAfter - moBefore,
                });
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let end_slots = rt.runtime.with_scope(|scope| {
        let g = scope.get_current_context().global(scope);
        diting_webidl::patch_slots_len(scope, g)
    });
    let v: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(
        v["patchGlobalGone"], true,
        "patch_slots leaked on globalThis: {v}"
    );
    assert_eq!(
        end_slots - base_slots,
        0,
        "patch_slots grew at runtime: {base_slots} -> {end_slots} ({v})"
    );
    assert_eq!(v["lockVal"], 7);
    assert_eq!(v["wOut"], serde_json::json!([6, 10]));
    assert_eq!(
        v["moDelta"], 0,
        "__moById leaked disconnected observers: {v}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn structured_clone_ports_textencoder_crypto_and_brands() {
    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                // 1. structuredClone ignores Symbol keys & preserves shared ArrayBuffer across views
                const sym = Symbol('s');
                const srcObj = { a: 1, [sym]: 2 };
                const clonedObj = structuredClone(srcObj);
                const symIgnored = clonedObj.a === 1 && !(sym in clonedObj);

                const rawBuf = new ArrayBuffer(8);
                new Uint8Array(rawBuf).set([10, 20, 30, 40, 50, 60, 70, 80]);
                const v1 = new Uint8Array(rawBuf, 2, 4);
                const v2 = new DataView(rawBuf, 1, 6);
                const clonedViews = structuredClone({ v1, v2 });
                new Uint8Array(rawBuf).fill(0);
                const sharedBufOk =
                    clonedViews.v1.buffer === clonedViews.v2.buffer &&
                    clonedViews.v1.buffer !== rawBuf &&
                    clonedViews.v1.byteOffset === 2 &&
                    clonedViews.v1.byteLength === 4 &&
                    clonedViews.v1[0] === 30 &&
                    clonedViews.v2.getUint8(1) === 30;

                // 2. MessagePort & BroadcastChannel synchronous structuredClone
                const mc = new MessageChannel();
                let mcSyncCloneErr = '';
                try { mc.port1.postMessage(() => {}); } catch (e) { mcSyncCloneErr = e.name; }
                const mutPayload = { x: 1 };
                let mcGot = 0;
                mc.port2.onmessage = e => { mcGot = e.data.x; };
                mc.port1.postMessage(mutPayload);
                mutPayload.x = 999;

                const bc1 = new BroadcastChannel('audit-ch');
                const bc2 = new BroadcastChannel('audit-ch');
                let bcSyncCloneErr = '';
                try { bc1.postMessage(() => {}); } catch (e) { bcSyncCloneErr = e.name; }
                const bcMut = { y: 2 };
                let bcGot = 0;
                bc2.onmessage = e => { bcGot = e.data.y; };
                bc1.postMessage(bcMut);
                bcMut.y = 888;
                await new Promise(r => setTimeout(r, 15));
                bc1.close();
                bc2.close();
                mc.port1.close();
                mc.port2.close();

                // 3. TextEncoder.encodeInto validation, UTF-8 boundary, and subarray offset
                const te = new TextEncoder();
                let eiNoArgsErr = false;
                try { te.encodeInto('a'); } catch (e) { eiNoArgsErr = e instanceof TypeError; }
                let eiWrongViewErr = false;
                try { te.encodeInto('a', new Int8Array(4)); } catch (e) { eiWrongViewErr = e instanceof TypeError; }
                const shortDest = new Uint8Array(3).fill(7);
                const emojiRes = te.encodeInto('😀', shortDest);
                const emojiBoundaryOk =
                    emojiRes.read === 0 && emojiRes.written === 0 && shortDest[0] === 7;
                const backing = new Uint8Array(6);
                const sub = backing.subarray(2, 5);
                const subRes = te.encodeInto('abc', sub);
                const subOffsetOk =
                    subRes.read === 3 &&
                    subRes.written === 3 &&
                    Array.from(backing).join(',') === '0,0,97,98,99,0';

                // 4. SubtleCrypto HMAC rejects AES key & non-BufferSource data
                const aesKey = await crypto.subtle.generateKey(
                    { name: 'AES-GCM', length: 128 },
                    false,
                    ['encrypt', 'decrypt']
                );
                let hmacAesRejected = false;
                try {
                    await crypto.subtle.sign('HMAC', aesKey, new Uint8Array(4));
                } catch {
                    hmacAesRejected = true;
                }
                const hmacKey = await crypto.subtle.generateKey(
                    { name: 'HMAC', hash: 'SHA-256' },
                    false,
                    ['sign', 'verify']
                );
                let signBadDataRejected = false;
                try {
                    await crypto.subtle.sign('HMAC', hmacKey, {});
                } catch (e) {
                    signBadDataRejected = e instanceof TypeError;
                }

                // 5. Receiver brand checks & AudioBuffer bounds check
                let fontsBrandErr = false;
                try {
                    Object.getOwnPropertyDescriptor(Document.prototype, 'fonts').get.call({});
                } catch (e) {
                    fontsBrandErr = e instanceof TypeError;
                }
                let timelineBrandErr = false;
                try {
                    Object.getOwnPropertyDescriptor(Document.prototype, 'timeline').get.call({});
                } catch (e) {
                    timelineBrandErr = e instanceof TypeError;
                }
                let webglBrandErr = false;
                try {
                    WebGLRenderingContext.prototype.getContextAttributes.call({});
                } catch (e) {
                    webglBrandErr = e instanceof TypeError;
                }
                const abuf = new AudioBuffer({ length: 8, numberOfChannels: 1, sampleRate: 8000 });
                let abufBoundsName = '';
                try { abuf.getChannelData(2); } catch (e) { abufBoundsName = e.name; }

                return JSON.stringify({
                    symIgnored,
                    sharedBufOk,
                    mcSyncCloneErr,
                    mcGot,
                    bcSyncCloneErr,
                    bcGot,
                    eiNoArgsErr,
                    eiWrongViewErr,
                    emojiBoundaryOk,
                    subOffsetOk,
                    hmacAesRejected,
                    signBadDataRejected,
                    fontsBrandErr,
                    timelineBrandErr,
                    webglBrandErr,
                    abufBoundsName,
                });
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["symIgnored"], true, "{v}");
    assert_eq!(v["sharedBufOk"], true, "{v}");
    assert_eq!(v["mcSyncCloneErr"], "DataCloneError", "{v}");
    assert_eq!(v["mcGot"], 1, "{v}");
    assert_eq!(v["bcSyncCloneErr"], "DataCloneError", "{v}");
    assert_eq!(v["bcGot"], 2, "{v}");
    assert_eq!(v["eiNoArgsErr"], true, "{v}");
    assert_eq!(v["eiWrongViewErr"], true, "{v}");
    assert_eq!(v["emojiBoundaryOk"], true, "{v}");
    assert_eq!(v["subOffsetOk"], true, "{v}");
    assert_eq!(v["hmacAesRejected"], true, "{v}");
    assert_eq!(v["signBadDataRejected"], true, "{v}");
    assert_eq!(v["fontsBrandErr"], true, "{v}");
    assert_eq!(v["timelineBrandErr"], true, "{v}");
    assert_eq!(v["webglBrandErr"], true, "{v}");
    assert_eq!(v["abufBoundsName"], "IndexSizeError", "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn dom_ctors_ce_recovery_dialog_forms_url_and_idb_abort() {
    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                // 1. Internal _nid minting blocked; public Text/Comment/DocumentFragment/Image/Option work
                let elemIllegal = (() => {
                    try { new Element(1); return false; } catch (e) {
                        if (!(e instanceof TypeError)) return false;
                    }
                    try { new HTMLDivElement(1); return false; } catch (e) {
                        return e instanceof TypeError;
                    }
                })();
                let htmlDocIllegal = false;
                try { new HTMLDocument(1); } catch (e) { htmlDocIllegal = e instanceof TypeError; }

                const t1 = new Text('hello');
                const t2 = new Text();
                const c1 = new Comment('note');
                const df = new DocumentFragment();
                let splitBounds = '';
                try { t1.splitText(99); } catch (e) { splitBounds = e.name; }

                let imgNoNewErr = false;
                try { Image(); } catch (e) { imgNoNewErr = e instanceof TypeError; }
                const img = new Image(120, 80);

                let optNoNewErr = false;
                try { Option(); } catch (e) { optNoNewErr = e instanceof TypeError; }
                const optNull = new Option(null, null);

                // 2. customElements.define recovers _defining after throwing observedAttributes getter
                class BadCE extends HTMLElement {
                    attributeChangedCallback() {}
                    static get observedAttributes() { throw new Error('obs-boom'); }
                }
                let ceThrew = false;
                try { customElements.define('x-bad-audit', BadCE); } catch { ceThrew = true; }
                class GoodCE extends HTMLElement {}
                customElements.define('x-good-audit', GoodCE);
                const ceRecovered = customElements.get('x-good-audit') === GoodCE;

                // 3. dialog.close(Symbol()) throws TypeError BEFORE mutating open
                const dlg = document.createElement('dialog');
                document.body.appendChild(dlg);
                dlg.show();
                let dlgSymErr = false;
                try { dlg.close(Symbol()); } catch (e) { dlgSymErr = e instanceof TypeError; }
                const dlgStillOpen = dlg.open === true;
                dlg.remove();

                // 4. URL null base, URLSearchParams primitive coercion, FormData.set dedup
                let urlNullBaseErr = false;
                try { new URL('a', null); } catch (e) { urlNullBaseErr = e instanceof TypeError; }
                const uspPrim = new URLSearchParams(123).toString();
                const fd = new FormData();
                fd.append('k', '1');
                fd.append('k', '2');
                fd.set('k', '3');
                const fdDedup = fd.getAll('k').join(',');

                // 5. Uncaught exception in IDBRequest onsuccess aborts transaction
                const idbAborted = await new Promise(resolve => {
                    const openReq = indexedDB.open('audit_abort_db', 1);
                    openReq.onupgradeneeded = () => {
                        openReq.result.createObjectStore('s');
                    };
                    openReq.onsuccess = () => {
                        const db = openReq.result;
                        const tx = db.transaction('s', 'readwrite');
                        tx.onabort = () => { db.close(); resolve(true); };
                        tx.oncomplete = () => { db.close(); resolve(false); };
                        const req = tx.objectStore('s').put('val', 'key');
                        req.onsuccess = () => {
                            throw new Error('listener-boom');
                        };
                    };
                });

                return JSON.stringify({
                    elemIllegal,
                    htmlDocIllegal,
                    txt: [t1.data, t2.data, c1.data, df.nodeType],
                    splitBounds,
                    imgNoNewErr,
                    imgAttrs: [img.getAttribute('width'), img.getAttribute('height')],
                    optNoNewErr,
                    optLen: Option.length,
                    optNull: [optNull.text, optNull.value],
                    ceThrew,
                    ceRecovered,
                    dlgSymErr,
                    dlgStillOpen,
                    urlNullBaseErr,
                    uspPrim,
                    fdDedup,
                    idbAborted,
                });
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["elemIllegal"], true, "{v}");
    assert_eq!(v["htmlDocIllegal"], true, "{v}");
    assert_eq!(
        v["txt"],
        serde_json::json!(["hello", "", "note", 11]),
        "{v}"
    );
    assert_eq!(v["splitBounds"], "IndexSizeError", "{v}");
    assert_eq!(v["imgNoNewErr"], true, "{v}");
    assert_eq!(v["imgAttrs"], serde_json::json!(["120", "80"]), "{v}");
    assert_eq!(v["optNoNewErr"], true, "{v}");
    assert_eq!(v["optLen"], 0, "{v}");
    assert_eq!(v["optNull"], serde_json::json!(["null", "null"]), "{v}");
    assert_eq!(v["ceThrew"], true, "{v}");
    assert_eq!(v["ceRecovered"], true, "{v}");
    assert_eq!(v["dlgSymErr"], true, "{v}");
    assert_eq!(v["dlgStillOpen"], true, "{v}");
    assert_eq!(v["urlNullBaseErr"], true, "{v}");
    assert_eq!(v["uspPrim"], "123=", "{v}");
    assert_eq!(v["fdDedup"], "3", "{v}");
    assert_eq!(v["idbAborted"], true, "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn streams_dom_mutators_range_select_css_and_history_specs() {
    let mut rt = setup_runtime(
        "<!doctype html><html><body><div id='sec'></div><div id='sec2'></div></body></html>",
    );
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                // 1. Streams lock checks, reader.closed identity/resolution, pull tee(), async TransformStream
                const rsLock = new ReadableStream({ start(c) { c.enqueue('x'); c.close(); } });
                const rdr = rsLock.getReader();
                const closedSame = rdr.closed === rdr.closed;
                let secondReaderErr = false;
                try { rsLock.getReader(); } catch (e) { secondReaderErr = e instanceof TypeError; }
                let lockedCancelRejected = false;
                try { await rsLock.cancel(); } catch (e) { lockedCancelRejected = e instanceof TypeError; }
                await rdr.read();
                await rdr.read();
                let closedSettled = false;
                await rdr.closed.then(() => { closedSettled = true; });

                const wsLock = new WritableStream();
                wsLock.getWriter();
                let secondWriterErr = false;
                try { wsLock.getWriter(); } catch (e) { secondWriterErr = e instanceof TypeError; }

                let n = 0;
                const pullRs = new ReadableStream({
                    pull(c) {
                        n++;
                        if (n <= 2) c.enqueue('p' + n);
                        else c.close();
                    }
                });
                const [b1, b2] = pullRs.tee();
                const pullLocked = pullRs.locked === true;
                const readAll = async s => {
                    const out = [];
                    const r = s.getReader();
                    while (true) {
                        const { value, done } = await r.read();
                        if (done) break;
                        out.push(value);
                    }
                    return out.join(',');
                };
                const [t1Out, t2Out] = await Promise.all([readAll(b1), readAll(b2)]);

                const ts = new TransformStream({
                    async transform(ch, ctrl) {
                        await new Promise(r => setTimeout(r, 2));
                        ctrl.enqueue(ch.toUpperCase());
                    },
                    async flush(ctrl) {
                        await new Promise(r => setTimeout(r, 2));
                        ctrl.enqueue('END');
                    }
                });
                const tw = ts.writable.getWriter();
                const readTsPromise = readAll(ts.readable);
                await tw.write('hi');
                await tw.close();
                const tsOut = await readTsPromise;

                // 2. ChildNode.replaceWith(self) & ChildNode.after(existingSibling, newSibling)
                const box = document.createElement('div');
                const a = document.createElement('span'); a.id = 'a';
                const b = document.createElement('span'); b.id = 'b';
                const c = document.createElement('span'); c.id = 'c';
                const d = document.createElement('span'); d.id = 'd';
                box.append(a, b, c);
                b.replaceWith(b);
                const selfKept = Array.from(box.children).map(x => x.id).join(',') === 'a,b,c';
                a.after(b, d);
                const afterOrder = Array.from(box.children).map(x => x.id).join(',');

                // 3. Range offset coercion & insertNode on Text
                const holder = document.createElement('p');
                const txt = new Text('hello');
                holder.appendChild(txt);
                const rng = document.createRange();
                rng.setStart(txt, '2');
                rng.setEnd(txt, 2);
                const rngCoerced = rng.startOffset === 2 && rng.collapsed === true;
                const mark = document.createElement('b');
                mark.textContent = '!';
                rng.insertNode(mark);
                const insertedHtml = holder.innerHTML;

                // 4. <select> selectedIndex = -1 / '1' & live FormData
                const form = document.createElement('form');
                const sel = document.createElement('select');
                sel.name = 'choice';
                sel.innerHTML = '<option value="v0">Zero</option><option value="v1">One</option>';
                form.appendChild(sel);
                sel.selectedIndex = '1';
                const selOne = [sel.selectedIndex, sel.value, new FormData(form).get('choice')];
                sel.selectedIndex = -1;
                const selMinusOne = [sel.selectedIndex, sel.value, new FormData(form).get('choice')];

                // 5. Table insertRow(null) vs insertRow(undefined)
                const tbl = document.createElement('table');
                const rA = tbl.insertRow();
                rA.id = 'rA';
                const rB = tbl.insertRow(null);
                rB.id = 'rB';
                const tblOrder = Array.from(tbl.rows).map(r => r.id).join(',');

                // 6. DOMParser invalid mime, getElementsByTagName('div:span'), insertAdjacentElement
                let dpBadMimeErr = false;
                try { new DOMParser().parseFromString('<a/>', 'text/plain'); } catch (e) { dpBadMimeErr = e instanceof TypeError; }
                const tagColonLen = document.body.getElementsByTagName('div:span').length;
                let iaeTypeErr = false;
                try { box.insertAdjacentElement('beforeend', 'not-el'); } catch (e) { iaeTypeErr = e instanceof TypeError; }
                let iaeSynName = '';
                try { box.insertAdjacentElement('nowhere', d); } catch (e) { iaeSynName = e.name; }
                const iaeDetachedNull = document.createElement('div').insertAdjacentElement('beforebegin', document.createElement('i')) === null;

                // 7. Read-only getComputedStyle, CSSStyleSheet.replace rejection, Highlight negative priority
                const csTarget = document.getElementById('sec');
                let csSetPropName = '';
                try { getComputedStyle(csTarget).setProperty('color', 'red'); } catch (e) { csSetPropName = e.name; }
                let csAssignName = '';
                try { 'use strict'; getComputedStyle(csTarget).color = 'red'; } catch (e) { csAssignName = e.name; }
                const inlineUntouched = csTarget.style.color === '';

                let sheetReplaceRejected = false;
                try { await new CSSStyleSheet().replace(Symbol()); } catch (e) { sheetReplaceRejected = e instanceof TypeError; }

                const hl = new Highlight();
                hl.priority = -1;
                const hlPrio = hl.priority;

                // 8. history.pushState('#sec2') does NOT fire hashchange; location.hash = '#sec' DOES
                let hcCount = 0;
                const onHc = () => { hcCount++; };
                window.addEventListener('hashchange', onHc);
                history.pushState(null, '', '#sec2');
                const hcAfterPush = hcCount;
                location.hash = '#sec';
                await new Promise(r => setTimeout(r, 0));
                const hcAfterLoc = hcCount;
                window.removeEventListener('hashchange', onHc);

                return JSON.stringify({
                    closedSame,
                    secondReaderErr,
                    lockedCancelRejected,
                    closedSettled,
                    secondWriterErr,
                    pullLocked,
                    t1Out,
                    t2Out,
                    tsOut,
                    selfKept,
                    afterOrder,
                    rngCoerced,
                    insertedHtml,
                    selOne,
                    selMinusOne,
                    tblOrder,
                    dpBadMimeErr,
                    tagColonLen,
                    iaeTypeErr,
                    iaeSynName,
                    iaeDetachedNull,
                    csSetPropName,
                    csAssignName,
                    inlineUntouched,
                    sheetReplaceRejected,
                    hlPrio,
                    hcAfterPush,
                    hcAfterLoc,
                });
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["closedSame"], true, "{v}");
    assert_eq!(v["secondReaderErr"], true, "{v}");
    assert_eq!(v["lockedCancelRejected"], true, "{v}");
    assert_eq!(v["closedSettled"], true, "{v}");
    assert_eq!(v["secondWriterErr"], true, "{v}");
    assert_eq!(v["pullLocked"], true, "{v}");
    assert_eq!(v["t1Out"], "p1,p2", "{v}");
    assert_eq!(v["t2Out"], "p1,p2", "{v}");
    assert_eq!(v["tsOut"], "HI,END", "{v}");
    assert_eq!(v["selfKept"], true, "{v}");
    assert_eq!(v["afterOrder"], "a,b,d,c", "{v}");
    assert_eq!(v["rngCoerced"], true, "{v}");
    assert_eq!(v["insertedHtml"], "he<b>!</b>llo", "{v}");
    assert_eq!(v["selOne"], serde_json::json!([1, "v1", "v1"]), "{v}");
    assert_eq!(v["selMinusOne"], serde_json::json!([-1, "", ""]), "{v}");
    assert_eq!(v["tblOrder"], "rB,rA", "{v}");
    assert_eq!(v["dpBadMimeErr"], true, "{v}");
    assert_eq!(v["tagColonLen"], 0, "{v}");
    assert_eq!(v["iaeTypeErr"], true, "{v}");
    assert_eq!(v["iaeSynName"], "SyntaxError", "{v}");
    assert_eq!(v["iaeDetachedNull"], true, "{v}");
    assert_eq!(v["csSetPropName"], "NoModificationAllowedError", "{v}");
    assert_eq!(v["csAssignName"], "NoModificationAllowedError", "{v}");
    assert_eq!(v["inlineUntouched"], true, "{v}");
    assert_eq!(v["sheetReplaceRejected"], true, "{v}");
    assert_eq!(v["hlPrio"], -1, "{v}");
    assert_eq!(v["hcAfterPush"], 0, "{v}");
    assert_eq!(v["hcAfterLoc"], 1, "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn domparser_and_insert_adjacent_html_bypass_user_inner_html_setter() {
    let mut rt = setup_runtime("<!doctype html><html><body><div id='host'></div></body></html>");
    let result = rt
        .call_function_on_remote(
            r#"() => {
                const origIh = Object.getOwnPropertyDescriptor(Element.prototype, 'innerHTML');
                const origCe = Document.prototype.createElement;
                const origRm = Node.prototype.removeChild;
                const origAp = Node.prototype.appendChild;
                const origIb = Node.prototype.insertBefore;
                let ihHits = 0;
                let protoCalls = 0;
                Object.defineProperty(Element.prototype, 'innerHTML', {
                    configurable: true,
                    enumerable: origIh.enumerable,
                    get: origIh.get,
                    set(v) {
                        ihHits++;
                        const doc = new DOMParser().parseFromString(String(v), 'text/html');
                        doc.querySelectorAll('script').forEach(s => s.remove());
                        return origIh.set.call(this, doc.body.innerHTML);
                    },
                });
                Document.prototype.createElement = function(...a) { protoCalls++; return origCe.apply(this, a); };
                Node.prototype.removeChild = function(...a) { protoCalls++; return origRm.apply(this, a); };
                Node.prototype.appendChild = function(...a) { protoCalls++; return origAp.apply(this, a); };
                Node.prototype.insertBefore = function(...a) { protoCalls++; return origIb.apply(this, a); };

                let dpNoNewErr = false;
                try { DOMParser(); } catch (e) { dpNoNewErr = e instanceof TypeError; }
                let dpIllegalRecv = false;
                try { DOMParser.prototype.parseFromString.call({}, '<p>x</p>', 'text/html'); } catch (e) { dpIllegalRecv = e instanceof TypeError; }
                let iaeDocParentErr = '';
                try { document.documentElement.insertAdjacentHTML('beforebegin', '<p>bad</p>'); } catch (e) { iaeDocParentErr = e.name; }

                const host = document.getElementById('host');
                host.innerHTML = '<span class="ok">safe</span><script>evil()</script>';
                const ihAfterSanitize = ihHits;
                const protoBeforeNative = protoCalls;

                host.insertAdjacentHTML('beforeend', '<em>tail</em>');
                host.setHTMLUnsafe('<b>u</b>');
                const gotHtml = host.getHTML();
                host.insertAdjacentHTML('afterbegin', '<i>lead</i>');
                const xmlDoc = new DOMParser().parseFromString('<unclosed>', 'text/xml');

                Document.prototype.createElement = origCe;
                Node.prototype.removeChild = origRm;
                Node.prototype.appendChild = origAp;
                Node.prototype.insertBefore = origIb;

                return JSON.stringify({
                    dpNoNewErr,
                    dpIllegalRecv,
                    iaeDocParentErr,
                    ihAfterSanitize,
                    ihFinal: ihHits,
                    nativeProtoLeak: protoCalls - protoBeforeNative,
                    gotHtml,
                    hostHtml: origIh.get.call(host),
                    hasParserError: !!xmlDoc.querySelector('parsererror'),
                });
            }"#,
            None,
            &[],
            false,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["dpNoNewErr"], true, "{v}");
    assert_eq!(v["dpIllegalRecv"], true, "{v}");
    assert_eq!(v["iaeDocParentErr"], "NoModificationAllowedError", "{v}");
    assert_eq!(v["ihAfterSanitize"], 1, "{v}");
    assert_eq!(v["ihFinal"], 1, "{v}");
    assert_eq!(v["nativeProtoLeak"], 0, "{v}");
    assert_eq!(v["gotHtml"], "<b>u</b>", "{v}");
    assert_eq!(v["hostHtml"], "<i>lead</i><b>u</b>", "{v}");
    assert_eq!(v["hasParserError"], true, "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn mt_arm_retires_previous_drain_generations_without_fanout() {
    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    super::common::expose_priv_hooks(
        &mut rt,
        &[(
            "__diting_mt_recover_termination",
            b"diting#g:mt_recover_termination",
        )],
    );
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                let ran = 0;
                const ch = new MessageChannel();
                ch.port1.onmessage = () => {
                    ran++;
                    if (ran < 12) {
                        const t0 = Date.now();
                        while (Date.now() - t0 < 5) {}
                        ch.port2.postMessage(ran);
                    }
                };
                // Trigger multiple concurrent postMessages + explicit recovery re-arms
                // to verify older drain generations retire instead of fanning out.
                ch.port2.postMessage(0);
                globalThis.__diting_mt_recover_termination();
                globalThis.__diting_mt_recover_termination();
                globalThis.__diting_mt_recover_termination();
                await new Promise(r => setTimeout(r, 120));
                const st = globalThis.__MT_STATE();
                return JSON.stringify({
                    ran,
                    qlen: st.qlen,
                    defers: st.defers,
                    beatsEqItems: st.beats === st.items,
                });
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["ran"], 12, "{v}");
    assert_eq!(v["qlen"], 0, "{v}");
    assert_eq!(v["beatsEqItems"], true, "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn webidl_arity_stub_constructors_enforce_args_and_brand_prototype() {
    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                let zeroArgMsg = "";
                try {
                    new PresentationRequest();
                } catch (e) {
                    zeroArgMsg = e.message;
                }
                let noNewThrew = false;
                try {
                    PresentationRequest(["https://example.com"]);
                } catch (e) {
                    noNewThrew = e instanceof TypeError;
                }
                let illegalZeroArityThrew = false;
                try {
                    new Presentation();
                } catch (e) {
                    illegalZeroArityThrew = e instanceof TypeError && e.message.includes("Illegal constructor");
                }
                const req = new PresentationRequest(["https://example.com"]);
                const isInst = req instanceof PresentationRequest && req instanceof EventTarget;
                let availErrName = "";
                try {
                    await req.getAvailability();
                } catch (e) {
                    availErrName = e && e.name || String(e);
                }
                return JSON.stringify({
                    zeroArgMsg,
                    noNewThrew,
                    illegalZeroArityThrew,
                    isInst,
                    availErrName,
                });
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    assert!(
        v["zeroArgMsg"]
            .as_str()
            .unwrap()
            .contains("1 argument required, but only 0 present."),
        "{v}"
    );
    assert_eq!(v["noNewThrew"], true, "{v}");
    assert_eq!(v["illegalZeroArityThrew"], true, "{v}");
    assert_eq!(v["isInst"], true, "{v}");
    assert_eq!(v["availErrName"], "NotSupportedError", "{v}");
}

#[allow(clippy::await_holding_lock)]
#[tokio::test(flavor = "current_thread")]
async fn webgl_program_params_native_scheduler_then_and_fetch_null_body_204() {
    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let resp = concat!(
                "HTTP/1.1 204 No Content\r\n",
                "access-control-allow-origin: *\r\n",
                "connection: close\r\n\r\n",
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    let mut rt = setup_runtime("<html><body><canvas id='c'></canvas></body></html>");
    rt.set_url(&format!("http://127.0.0.1:{port}/index.html"));
    let script = format!(
        r#"async () => {{
            // 1. WebGL program & shader parameter types (Three.js / Mapbox GL pattern)
            const gl = document.getElementById('c').getContext('webgl2');
            const vs = gl.createShader(gl.VERTEX_SHADER);
            const fs = gl.createShader(gl.FRAGMENT_SHADER);
            const prog = gl.createProgram();
            const nUniforms = gl.getProgramParameter(prog, gl.ACTIVE_UNIFORMS);
            const nAttribs = gl.getProgramParameter(prog, gl.ACTIVE_ATTRIBUTES);
            const nBlocks = gl.getProgramParameter(prog, gl.ACTIVE_UNIFORM_BLOCKS);
            let loopIterations = 0;
            for (let i = 0; i < nUniforms; i++) {{
                loopIterations += gl.getActiveUniform(prog, i).name.length;
            }}
            const glCheck = {{
                nUniforms,
                nAttribs,
                nBlocks,
                loopIterations,
                linkOk: gl.getProgramParameter(prog, gl.LINK_STATUS),
                delProg: gl.getProgramParameter(prog, gl.DELETE_STATUS),
                tfMode: gl.getProgramParameter(prog, gl.TRANSFORM_FEEDBACK_BUFFER_MODE),
                vsType: gl.getShaderParameter(vs, gl.SHADER_TYPE) === gl.VERTEX_SHADER,
                fsType: gl.getShaderParameter(fs, gl.SHADER_TYPE) === gl.FRAGMENT_SHADER,
                shCompile: gl.getShaderParameter(vs, gl.COMPILE_STATUS),
                shInvalid: gl.getShaderParameter(vs, 0xDEAD),
            }};

            // 2. Zone.js / RUM monkey-patched Promise.prototype.then calling queueMicrotask + setTimeout
            const origThen = Promise.prototype.then;
            let hookCalls = 0;
            let qmRetType = typeof queueMicrotask(() => {{}});
            let qmBadThrew = false;
            try {{ queueMicrotask(123); }} catch (e) {{ qmBadThrew = e instanceof TypeError; }}
            Promise.prototype.then = function(onF, onR) {{
                hookCalls++;
                queueMicrotask(() => {{}});
                setTimeout(() => {{}}, 0);
                return origThen.call(this, onF, onR);
            }};
            let timerFired = false;
            let mcFired = false;
            try {{
                const chained = await Promise.resolve(1).then(x => x + 1);
                if (chained !== 2) throw new Error('bad promise chain');
                await new Promise(resolve => setTimeout(() => {{ timerFired = true; resolve(); }}, 5));
                await new Promise(resolve => {{
                    const mc = new MessageChannel();
                    mc.port1.onmessage = () => {{ mcFired = true; resolve(); }};
                    mc.port2.postMessage('ok');
                }});
            }} finally {{
                Promise.prototype.then = origThen;
            }}

            // 3. Fetch 204 No Content null-body semantics + Response wrapper cloning
            const res = await fetch('http://127.0.0.1:{port}/api/register');
            const bodyIsNull = res.body === null;
            const cloned = new Response(res.body, {{ status: res.status, headers: res.headers }});
            const text = await cloned.text();

            return JSON.stringify({{
                glCheck,
                qmRetType,
                qmBadThrew,
                hookCallsPositive: hookCalls > 0,
                timerFired,
                mcFired,
                status204: res.status === 204 && cloned.status === 204,
                bodyIsNull,
                textEmpty: text === '',
            }});
        }}"#
    );
    let result = rt
        .call_function_on_remote(&script, None, &[], true, true)
        .await
        .unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") };

    let v: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["glCheck"]["nUniforms"], 0, "{v}");
    assert_eq!(v["glCheck"]["nAttribs"], 0, "{v}");
    assert_eq!(v["glCheck"]["nBlocks"], 0, "{v}");
    assert_eq!(v["glCheck"]["loopIterations"], 0, "{v}");
    assert_eq!(v["glCheck"]["linkOk"], true, "{v}");
    assert_eq!(v["glCheck"]["delProg"], false, "{v}");
    assert_eq!(v["glCheck"]["tfMode"], 0x8C8D, "{v}");
    assert_eq!(v["glCheck"]["vsType"], true, "{v}");
    assert_eq!(v["glCheck"]["fsType"], true, "{v}");
    assert_eq!(v["glCheck"]["shCompile"], true, "{v}");
    assert!(v["glCheck"]["shInvalid"].is_null(), "{v}");
    assert_eq!(v["qmRetType"], "undefined", "{v}");
    assert_eq!(v["qmBadThrew"], true, "{v}");
    assert_eq!(v["hookCallsPositive"], true, "{v}");
    assert_eq!(v["timerFired"], true, "{v}");
    assert_eq!(v["mcFired"], true, "{v}");
    assert_eq!(v["status204"], true, "{v}");
    assert_eq!(v["bodyIsNull"], true, "{v}");
    assert_eq!(v["textEmpty"], true, "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn streams_async_pull_fifo_and_response_clone_tee() {
    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                // 1. Async pull + Response.clone() (tee) read concurrently must not drop chunks
                let step = 0;
                const asyncBytes = new ReadableStream({
                    async pull(c) {
                        await new Promise(r => setTimeout(r, 2));
                        step++;
                        if (step === 1) c.enqueue(new TextEncoder().encode('hello '));
                        else if (step === 2) c.enqueue(new TextEncoder().encode('world'));
                        else c.close();
                    }
                });
                const r1 = new Response(asyncBytes);
                const r2 = r1.clone();
                const [b1, b2] = await Promise.all([r1.bytes(), r2.bytes()]);
                b1[0] = 0x58; // mutating branch 1 buffer must not corrupt branch 2
                const dec = new TextDecoder();
                const t1 = dec.decode(b1);
                const t2 = dec.decode(b2);

                // 2. Pipelined concurrent reader.read() calls preserve strict FIFO order
                let pStep = 0;
                const fifoRs = new ReadableStream({
                    async pull(c) {
                        await Promise.resolve();
                        pStep++;
                        if (pStep <= 3) c.enqueue('c' + pStep);
                        else c.close();
                    }
                });
                const fr = fifoRs.getReader();
                const [x1, x2, x3, x4] = await Promise.all([
                    fr.read(), fr.read(), fr.read(), fr.read()
                ]);

                // 3. Dual-branch tee() cancel propagates [r1, r2] to underlying source
                let cancelReason = null;
                const cancelRs = new ReadableStream({
                    cancel(r) { cancelReason = r; }
                });
                const [cb1, cb2] = cancelRs.tee();
                await Promise.all([cb1.cancel('left'), cb2.cancel('right')]);

                return JSON.stringify({
                    t1,
                    t2,
                    fifo: [x1.value, x2.value, x3.value, x4.done],
                    cancelReason,
                });
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["t1"], "Xello world", "{v}");
    assert_eq!(v["t2"], "hello world", "{v}");
    assert_eq!(
        v["fifo"],
        serde_json::json!(["c1", "c2", "c3", true]),
        "{v}"
    );
    assert_eq!(
        v["cancelReason"],
        serde_json::json!(["left", "right"]),
        "{v}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn round10_streams_anim_cssom_xslt_audio_regressions() {
    let mut rt = setup_runtime("<!doctype html><html><body><div id='box'></div></body></html>");
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                // 1. WritableStream / TransformStream async FIFO serialization & locked close() rejection
                const ts = new TransformStream({
                    async transform(chunk, ctrl) {
                        await new Promise(r => setTimeout(r, chunk === 'a' ? 8 : 1));
                        ctrl.enqueue(chunk.toUpperCase());
                    }
                });
                const w = ts.writable.getWriter();
                let lockedCloseRejected = false;
                try {
                    await ts.writable.close();
                } catch (e) {
                    lockedCloseRejected = e instanceof TypeError;
                }
                const p1 = w.write('a');
                const p2 = w.write('b');
                const pc = w.close();
                const reader = ts.readable.getReader();
                const outChunks = [];
                while (true) {
                    const { value, done } = await reader.read();
                    if (done) break;
                    outChunks.push(value);
                }
                await Promise.all([p1, p2, pc]);

                // 2. Web Animations: property-indexed easing/offset arrays, steps(0), endDelay: NaN
                const box = document.getElementById('box');
                const anim = box.animate(
                    {
                        opacity: [0, 0.5, 1],
                        easing: ['ease-in', 'ease-out'],
                        offset: [undefined, 0.5, 1],
                    },
                    100
                );
                const kfs = anim.effect.getKeyframes();
                let stepsZeroThrew = false;
                try {
                    box.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 100, easing: 'steps(0)' });
                } catch (e) {
                    stepsZeroThrew = e instanceof TypeError;
                }
                let badOffsetThrew = false;
                try {
                    box.animate({ opacity: [0, 1], offset: [0.8, 0.2] }, 100);
                } catch (e) {
                    badOffsetThrew = e instanceof TypeError;
                }
                let badEndDelayThrew = false;
                try {
                    box.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 100, endDelay: NaN });
                } catch (e) {
                    badEndDelayThrew = e instanceof TypeError;
                }

                // 3. CSSStyleSheet @layer before @import & deleteRule detaches parent pointers
                const stEl = document.createElement('style');
                stEl.textContent = '@import url("https://example.com/a.css"); @media screen { .x { color: red; } }';
                document.head.appendChild(stEl);
                const sheet = stEl.sheet;
                sheet.insertRule('@layer base;', 0);
                const mediaRule = sheet.cssRules[2];
                const innerRule = mediaRule.cssRules[0];
                sheet.deleteRule(2);
                const detachedOk = mediaRule.parentStyleSheet === null
                    && innerRule.parentStyleSheet === null
                    && innerRule.parentRule === null;

                // 4. XSLTProcessor >31 sibling elements preserved & fake cyclic plain object rejected
                const itemsXml = Array.from({ length: 45 }, (_, i) => `<p>v${i}</p>`).join('');
                const xslDoc = new DOMParser().parseFromString(
                    `<xsl:stylesheet version="1.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">` +
                    `<xsl:template match="/"><div>${itemsXml}</div></xsl:template></xsl:stylesheet>`,
                    'application/xml'
                );
                const xmlDoc = new DOMParser().parseFromString('<root/>', 'application/xml');
                const xp = new XSLTProcessor();
                xp.importStylesheet(xslDoc);
                const frag = xp.transformToFragment(xmlDoc, document);
                const xsltCount = frag.querySelectorAll('p').length;
                let fakeNodeThrew = (() => {
                    try {
                        new XSLTProcessor().importStylesheet({});
                        return false;
                    } catch (e) {
                        return e instanceof TypeError;
                    }
                })();

                // 5. BaseAudioContext direct construction throws Illegal constructor
                let bacThrew = false;
                try {
                    new BaseAudioContext();
                } catch (e) {
                    bacThrew = e instanceof TypeError;
                }
                const oac = new OfflineAudioContext(1, 128, 44100);

                return JSON.stringify({
                    lockedCloseRejected,
                    outChunks,
                    kfEasings: kfs.map(k => k.easing),
                    kfOffsets: kfs.map(k => k.offset),
                    stepsZeroThrew,
                    badOffsetThrew,
                    badEndDelayThrew,
                    layerFirst: sheet.cssRules[0].cssText.startsWith('@layer'),
                    detachedOk,
                    xsltCount,
                    fakeNodeThrew,
                    bacThrew,
                    oacOk: oac instanceof BaseAudioContext,
                });
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["lockedCloseRejected"], true, "{v}");
    assert_eq!(v["outChunks"], serde_json::json!(["A", "B"]), "{v}");
    assert_eq!(
        v["kfEasings"],
        serde_json::json!(["ease-in", "ease-out", "linear"]),
        "{v}"
    );
    assert_eq!(v["kfOffsets"], serde_json::json!([null, 0.5, 1]), "{v}");
    assert_eq!(v["stepsZeroThrew"], true, "{v}");
    assert_eq!(v["badOffsetThrew"], true, "{v}");
    assert_eq!(v["badEndDelayThrew"], true, "{v}");
    assert_eq!(v["layerFirst"], true, "{v}");
    assert_eq!(v["detachedOk"], true, "{v}");
    assert_eq!(v["xsltCount"], 45, "{v}");
    assert_eq!(v["fakeNodeThrew"], true, "{v}");
    assert_eq!(v["bacThrew"], true, "{v}");
    assert_eq!(v["oacOk"], true, "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn round12_worker_fetch_xhr_and_detached_document_contracts() {
    let mut rt =
        setup_runtime("<!doctype html><html><body><div id='main-only'>live</div></body></html>");
    rt.set_url("https://example.test/app/index.html");
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                // 1. data: URL Worker + multiple addEventListener('message') + removeEventListener + transfer
                const wSrc = `
                    let logs = [];
                    function dropped(e) { logs.push('drop:' + e.data.v); }
                    self.addEventListener('message', dropped);
                    self.removeEventListener('message', dropped);
                    self.onmessage = e => { logs.push('on:' + e.data.v); };
                    self.addEventListener('message', e => {
                        logs.push('l1:' + e.data.v);
                        e.data.v = 999;
                    });
                    self.addEventListener('message', e => {
                        const bytes = e.data.buf ? Array.from(new Uint8Array(e.data.buf)) : [];
                        postMessage({ logs: logs.slice(), mutated: e.data.v, bytes });
                    });
                `;
                const w = new Worker('data:text/javascript,' + encodeURIComponent(wSrc));
                const replies = [];
                const wDone = new Promise(resolve => {
                    w.addEventListener('message', e => {
                        replies.push(e.data);
                        resolve();
                    });
                    setTimeout(resolve, 3000);
                });
                const senderObj = { v: 7 };
                const txBuf = new ArrayBuffer(3);
                new Uint8Array(txBuf).set([4, 5, 6]);
                senderObj.buf = txBuf;
                w.postMessage(senderObj, [txBuf]);
                const txDetached = txBuf.byteLength === 0;
                senderObj.v = 123;
                await wDone;
                w.terminate();

                // 2. structuredClone rejects DOM Nodes & 0 args
                let cloneZeroThrew = false;
                try { structuredClone(); } catch (e) { cloneZeroThrew = e instanceof TypeError; }
                let cloneNodeThrew = false;
                try { structuredClone(document.body); } catch (e) { cloneNodeThrew = e && e.name === 'DataCloneError'; }

                // 3. fetch() rejects returned Promise asynchronously instead of throwing synchronously
                let fetchZeroSyncThrew = false, fetchZeroRejected = false;
                try {
                    await fetch();
                } catch (e) {
                    fetchZeroRejected = e instanceof TypeError;
                }
                let fetchBadUrlRejected = false;
                try {
                    await fetch('http://[::1');
                } catch (e) {
                    fetchBadUrlRejected = e instanceof TypeError;
                }
                let fetchBadHdrRejected = false;
                try {
                    await fetch('https://example.test/ok', { headers: [['bad header', '1']] });
                } catch (e) {
                    fetchBadHdrRejected = e instanceof TypeError;
                }

                // 4. XMLHttpRequest state & header validation + case-insensitive combining
                const xhr = new XMLHttpRequest();
                let xhrSendUnsentError = '';
                try { xhr.send(); } catch (e) { xhrSendUnsentError = e && e.name; }
                let xhrTraceError = '';
                try { xhr.open('trace', '/x'); } catch (e) { xhrTraceError = e && e.name; }
                xhr.open('GET', '/x');
                xhr.setRequestHeader('X-Test', ' alpha ');
                xhr.setRequestHeader('x-test', 'beta');
                let xhrBadHdrError = '';
                try { xhr.setRequestHeader('bad name', '1'); } catch (e) { xhrBadHdrError = e && e.name; }

                // 5. new Document() creates an isolated detached XML Document
                const d = new Document();
                const detachedInitialNull =
                    d instanceof Document &&
                    d.contentType === 'application/xml' &&
                    d.URL === 'about:blank' &&
                    d.defaultView === null &&
                    d.documentElement === null &&
                    d.body === null &&
                    d.getElementById('main-only') === null;
                const root = d.createElement('catalog');
                const item = d.createElement('item');
                item.setAttribute('id', 'it-1');
                root.appendChild(item);
                d.appendChild(root);
                const detachedPopulatedOk =
                    d.documentElement === root &&
                    d.getElementById('it-1') === item &&
                    document.getElementById('it-1') === null;

                return JSON.stringify({
                    replies,
                    txDetached,
                    senderUnmutated: senderObj.v === 123,
                    cloneZeroThrew,
                    cloneNodeThrew,
                    fetchZeroSyncThrew,
                    fetchZeroRejected,
                    fetchBadUrlRejected,
                    fetchBadHdrRejected,
                    xhrSendUnsentError,
                    xhrTraceError,
                    xhrBadHdrError,
                    detachedInitialNull,
                    detachedPopulatedOk,
                });
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["txDetached"], true, "{v}");
    assert_eq!(v["senderUnmutated"], true, "{v}");
    assert_eq!(
        v["replies"],
        serde_json::json!([{ "logs": ["on:7", "l1:7"], "mutated": 999, "bytes": [4, 5, 6] }]),
        "{v}"
    );
    assert_eq!(v["cloneZeroThrew"], true, "{v}");
    assert_eq!(v["cloneNodeThrew"], true, "{v}");
    assert_eq!(v["fetchZeroRejected"], true, "{v}");
    assert_eq!(v["fetchBadUrlRejected"], true, "{v}");
    assert_eq!(v["fetchBadHdrRejected"], true, "{v}");
    assert_eq!(v["xhrSendUnsentError"], "InvalidStateError", "{v}");
    assert_eq!(v["xhrTraceError"], "SecurityError", "{v}");
    assert_eq!(v["xhrBadHdrError"], "SyntaxError", "{v}");
    assert_eq!(v["detachedInitialNull"], true, "{v}");
    assert_eq!(v["detachedPopulatedOk"], true, "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn round13_animation_canvas2d_blob_and_idb_contracts() {
    let mut rt = setup_runtime(
        "<!doctype html><html><body><div id='box'></div><canvas id='cv' width='20' height='20'></canvas></body></html>",
    );
    rt.set_url("https://example.test/round13");
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                // 1. Animation callbacks (oncancel / onfinish) + KeyframeEffect composite enum validation + FontFaceSet loading events
                const box = document.getElementById('box');
                const anim = box.animate([{ opacity: 0 }, { opacity: 1 }], 5);
                let cancelFired = false;
                anim.oncancel = () => { cancelFired = true; };
                anim.cancel();
                await new Promise(r => setTimeout(r, 30));
                let badCompositeThrew = false;
                try {
                    anim.effect.composite = 'bogus';
                } catch (e) {
                    badCompositeThrew = e instanceof TypeError;
                }
                const ff = new FontFace('R13Font', 'local(Arial)');
                document.fonts.add(ff);
                const ffsEvents = [];
                document.fonts.onloading = () => ffsEvents.push('loading');
                document.fonts.onloadingdone = () => ffsEvents.push('loadingdone');
                await document.fonts.load('12px R13Font');

                // 2. Canvas2D unified state stack across save()/restore()/reset() & non-finite guards + rotated clearRect
                const cv = document.getElementById('cv');
                const ctx = cv.getContext('2d');
                ctx.save();
                ctx.setLineDash([4, 2]);
                ctx.lineCap = 'round';
                ctx.filter = 'blur(3px)';
                ctx.globalCompositeOperation = 'multiply';
                ctx.restore();
                const restoredStateOk =
                    ctx.getLineDash().length === 0 &&
                    ctx.lineCap === 'butt' &&
                    ctx.filter === 'none' &&
                    ctx.globalCompositeOperation === 'source-over';

                ctx.translate(NaN, 10);
                ctx.scale(Infinity, 2);
                ctx.rotate(NaN);
                ctx.transform(1, 0, 0, 1, Infinity, 0);
                const tAfterNan = ctx.getTransform();
                const nonFiniteIgnored =
                    tAfterNan.a === 1 && tAfterNan.d === 1 && tAfterNan.e === 0 && tAfterNan.f === 0;

                ctx.fillStyle = '#ff0000';
                ctx.fillRect(0, 0, 20, 20);
                ctx.save();
                ctx.beginPath();
                ctx.rect(0, 0, 2, 2);
                ctx.clip();
                ctx.reset();
                const pxCenter = ctx.getImageData(10, 10, 1, 1).data;
                const resetClearedOutsideClip = pxCenter[0] === 0 && pxCenter[3] === 0;

                ctx.fillStyle = '#00ff00';
                ctx.fillRect(0, 0, 20, 20);
                ctx.translate(10, 10);
                ctx.rotate(Math.PI / 4);
                ctx.clearRect(-8, -8, 16, 16);
                const pxRotCenter = ctx.getImageData(10, 10, 1, 1).data;
                const rotatedClearWorked = pxRotCenter[1] === 0 && pxRotCenter[3] === 0;

                // 3. Blob / File / FormData brand & argument contracts
                let blobProtoSliceThrew = false;
                try { Blob.prototype.slice.call({}); } catch (e) { blobProtoSliceThrew = e instanceof TypeError; }
                let blobProtoTextRej = false;
                try { await Blob.prototype.text.call({}); } catch (e) { blobProtoTextRej = e instanceof TypeError; }
                let blobBadOptsThrew = false;
                try { new Blob(['a'], 123); } catch (e) { blobBadOptsThrew = e instanceof TypeError; }
                const sliced = new Blob(['hello']).slice(1, 4, 'TEXT/PLAIN');
                const badCtSliced = new Blob(['hello']).slice(0, 2, 'text/plain\n');
                let fdIllegalThrew = false;
                try { FormData.prototype.get.call({}, 'k'); } catch (e) { fdIllegalThrew = e instanceof TypeError; }
                let fdMissingArgsThrew = false;
                try { new FormData().append('only-one'); } catch (e) { fdMissingArgsThrew = e instanceof TypeError; }

                // 4. IndexedDB uncaught listener exception aborts & rolls back active transaction + DOMStringList item validation
                const idbOut = await new Promise((resolve, reject) => {
                    const openReq = indexedDB.open('r13_rollback_db', 1);
                    openReq.onupgradeneeded = () => {
                        openReq.result.createObjectStore('items');
                    };
                    openReq.onerror = () => reject(openReq.error);
                    openReq.onsuccess = () => {
                        const db = openReq.result;
                        let slZeroArgThrew = false;
                        try { db.objectStoreNames.item(); } catch (e) { slZeroArgThrew = e instanceof TypeError; }
                        let slSymThrew = false;
                        try { db.objectStoreNames.item(Symbol()); } catch (e) { slSymThrew = e instanceof TypeError; }

                        const tx = db.transaction('items', 'readwrite');
                        let aborted = false;
                        tx.onabort = () => {
                            aborted = true;
                            const rtx = db.transaction('items', 'readonly');
                            const getReq = rtx.objectStore('items').get('k1');
                            getReq.onsuccess = () => {
                                db.close();
                                resolve({
                                    aborted,
                                    rolledBack: getReq.result === undefined,
                                    slZeroArgThrew,
                                    slSymThrew,
                                });
                            };
                        };
                        tx.oncomplete = () => {
                            db.close();
                            resolve({ aborted: false, rolledBack: false, slZeroArgThrew, slSymThrew });
                        };
                        const putReq = tx.objectStore('items').put('should-rollback', 'k1');
                        putReq.onsuccess = () => {
                            throw new Error('uncaught listener failure');
                        };
                    };
                });

                return JSON.stringify({
                    cancelFired,
                    badCompositeThrew,
                    ffsEvents,
                    restoredStateOk,
                    nonFiniteIgnored,
                    resetClearedOutsideClip,
                    rotatedClearWorked,
                    blobProtoSliceThrew,
                    blobProtoTextRej,
                    blobBadOptsThrew,
                    slicedType: sliced.type,
                    slicedText: await sliced.text(),
                    badCtType: badCtSliced.type,
                    fdIllegalThrew,
                    fdMissingArgsThrew,
                    idbOut,
                });
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["cancelFired"], true, "{v}");
    assert_eq!(v["badCompositeThrew"], true, "{v}");
    assert_eq!(
        v["ffsEvents"],
        serde_json::json!(["loading", "loadingdone"]),
        "{v}"
    );
    assert_eq!(v["restoredStateOk"], true, "{v}");
    assert_eq!(v["nonFiniteIgnored"], true, "{v}");
    assert_eq!(v["resetClearedOutsideClip"], true, "{v}");
    assert_eq!(v["rotatedClearWorked"], true, "{v}");
    assert_eq!(v["blobProtoSliceThrew"], true, "{v}");
    assert_eq!(v["blobProtoTextRej"], true, "{v}");
    assert_eq!(v["blobBadOptsThrew"], true, "{v}");
    assert_eq!(v["slicedType"], "text/plain", "{v}");
    assert_eq!(v["slicedText"], "ell", "{v}");
    assert_eq!(v["badCtType"], "", "{v}");
    assert_eq!(v["fdIllegalThrew"], true, "{v}");
    assert_eq!(v["fdMissingArgsThrew"], true, "{v}");
    assert_eq!(v["idbOut"]["aborted"], true, "{v}");
    assert_eq!(v["idbOut"]["rolledBack"], true, "{v}");
    assert_eq!(v["idbOut"]["slZeroArgThrew"], true, "{v}");
    assert_eq!(v["idbOut"]["slSymThrew"], true, "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn round14_svg_lists_table_domparser_controls_and_fetch_body_contracts() {
    let mut rt = setup_runtime(
        "<!doctype html><html><body>\
         <svg id='s'><g id='g' requiredExtensions='ext1 ext2' transform='translate(10 20) scale(2 3)'></g>\
         <text id='tx' x='10 20' rotate='15 30'></text></svg>\
         <input id='inp' type='text' value='abcdef'>\
         </body></html>",
    );
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                // 1. SVGStringList / SVGLengthList / SVGNumberList / SVGTransformList
                const g = document.getElementById('g');
                const reqExt = g.requiredExtensions;
                const removedExt = reqExt.removeItem(0);
                const extAttrAfterRemove = g.getAttribute('requiredExtensions');
                let slNoArgErr = false;
                try { reqExt.appendItem(); } catch (e) { slNoArgErr = e instanceof TypeError; }

                const tx = document.getElementById('tx');
                let llSymIdxErr = false;
                try { tx.x.baseVal.getItem(Symbol()); } catch (e) { llSymIdxErr = e instanceof TypeError; }
                let nlNoArgErr = false;
                try { tx.rotate.baseVal.removeItem(); } catch (e) { nlNoArgErr = e instanceof TypeError; }

                const tl = g.transform.baseVal;
                const consolidated = tl.consolidate();
                const mat = consolidated.matrix;
                const matVals = [mat.a, mat.b, mat.c, mat.d, mat.e, mat.f];
                const tlLenAfterConsolidate = tl.numberOfItems;
                const transformAttrAfterConsolidate = g.getAttribute('transform');
                tl.removeItem(0);
                const transformAttrAfterRemove = g.getAttribute('transform');
                const emptyConsolidate = tl.consolidate();

                // 2. HTMLTableElement ownerDocument in detached DOMParser doc + DOMParser contracts
                let dpOneArgErr = false;
                try { new DOMParser().parseFromString('<p>x</p>'); } catch (e) { dpOneArgErr = e instanceof TypeError; }
                const pdoc = new DOMParser().parseFromString(
                    '<html><body><table id="t"></table><input name=\'a"b]c\'></body></html>',
                    'text/html',
                );
                const ptbl = pdoc.getElementById('t');
                const prow = ptbl.insertRow();
                const pcell = prow.insertCell();
                const pthead = ptbl.createTHead();
                const ptbody = ptbl.createTBody();
                const pcaption = ptbl.createCaption();
                const tableOwnerOk = prow.ownerDocument === pdoc
                    && pcell.ownerDocument === pdoc
                    && pthead.ownerDocument === pdoc
                    && ptbody.ownerDocument === pdoc
                    && pcaption.ownerDocument === pdoc;
                const specialNameCount = pdoc.getElementsByName('a"b]c').length;
                let dpIdSymErr = false;
                try { pdoc.getElementById(Symbol()); } catch (e) { dpIdSymErr = e instanceof TypeError; }
                let dpCycleName = '';
                try { pdoc.appendChild(pdoc); } catch (e) { dpCycleName = e.name; }

                // 3. HTMLInputElement selection contracts
                const inp = document.getElementById('inp');
                inp.setSelectionRange(1, 2);
                inp.selectionStart = 4;
                const selEndAdvanced = inp.selectionEnd;
                let selSymErr = false;
                try { inp.selectionStart = Symbol(); } catch (e) { selSymErr = e instanceof TypeError; }
                let ssrMissingErr = false;
                try { inp.setSelectionRange(1); } catch (e) { ssrMissingErr = e instanceof TypeError; }
                let srtBadModeErr = false;
                try { inp.setRangeText('X', 0, 1, 'bogus'); } catch (e) { srtBadModeErr = e instanceof TypeError; }

                // 4. PointerEvent / Touch / TouchEvent zero preservation & required args
                let peZeroArgErr = false;
                try { new PointerEvent(); } catch (e) { peZeroArgErr = e instanceof TypeError; }
                let touchZeroArgErr = false;
                try { new Touch(); } catch (e) { touchZeroArgErr = e instanceof TypeError; }
                let teZeroArgErr = false;
                try { new TouchEvent(); } catch (e) { teZeroArgErr = e instanceof TypeError; }
                const peZero = new PointerEvent('pointerdown', { width: 0, height: 0 });
                const touchZero = new Touch({ identifier: 7, radiusX: 0, radiusY: 0 });
                let touchSymErr = false;
                try { new Touch({ identifier: 1, clientX: Symbol() }); } catch (e) { touchSymErr = e instanceof TypeError; }

                // 5. Intl options immutability, explicit UTC, and Intl.PluralRules without new
                const dtfOpts = { year: 'numeric' };
                new Intl.DateTimeFormat('en-US', dtfOpts);
                const optsUnmutated = !('timeZone' in dtfOpts);
                const explicitUtc = new Intl.DateTimeFormat('en-US', { timeZone: 'UTC' }).resolvedOptions().timeZone;
                let pluralNoNewErr = false;
                try { Intl.PluralRules('en-US'); } catch (e) { pluralNoNewErr = e instanceof TypeError; }
                const collatorNoNewOk = typeof Intl.Collator('en-US').compare === 'function';

                // 6. Fetch Body stream + clone + disturbed + textStream
                const r1 = new Response('hello');
                const accessedStream = r1.body;
                const usedAfterGetter = r1.bodyUsed;
                const r1Clone = r1.clone();
                const [r1Text, r1CloneText] = await Promise.all([r1.text(), r1Clone.text()]);
                let secondReadAfterTextDone = false;
                try {
                    // original `accessedStream` was locked by tee() during r1.clone()
                    secondReadAfterTextDone = accessedStream.locked === true;
                } catch (_) {}

                const r2 = new Response(new ReadableStream({
                    start(c) {
                        c.enqueue(new Uint8Array([65, 66]));
                        c.close();
                    }
                }));
                const rd2 = r2.body.getReader();
                await rd2.read();
                rd2.releaseLock();
                const r2Disturbed = r2.bodyUsed;
                let r2CloneThrew = false;
                try { r2.clone(); } catch (e) { r2CloneThrew = e instanceof TypeError; }

                const r3 = new Response(new ReadableStream({
                    start(c) {
                        c.enqueue(new Uint8Array([104, 105]));
                        c.close();
                    }
                }));
                const tsReader = r3.textStream().getReader();
                let tsText = '';
                while (true) {
                    const step = await tsReader.read();
                    if (step.done) break;
                    tsText += step.value;
                }

                return JSON.stringify({
                    removedExt,
                    extAttrAfterRemove,
                    slNoArgErr,
                    llSymIdxErr,
                    nlNoArgErr,
                    matVals,
                    tlLenAfterConsolidate,
                    transformAttrAfterConsolidate,
                    transformAttrAfterRemove,
                    emptyConsolidateIsNull: emptyConsolidate === null,
                    dpOneArgErr,
                    tableOwnerOk,
                    specialNameCount,
                    dpIdSymErr,
                    dpCycleName,
                    selEndAdvanced,
                    selSymErr,
                    ssrMissingErr,
                    srtBadModeErr,
                    peZeroArgErr,
                    touchZeroArgErr,
                    teZeroArgErr,
                    peZeroDims: [peZero.width, peZero.height],
                    touchZeroRadii: [touchZero.radiusX, touchZero.radiusY],
                    touchSymErr,
                    optsUnmutated,
                    explicitUtc,
                    pluralNoNewErr,
                    collatorNoNewOk,
                    usedAfterGetter,
                    r1Text,
                    r1CloneText,
                    secondReadAfterTextDone,
                    r2Disturbed,
                    r2CloneThrew,
                    tsText,
                });
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["removedExt"], "ext1", "{v}");
    assert_eq!(v["extAttrAfterRemove"], "ext2", "{v}");
    assert_eq!(v["slNoArgErr"], true, "{v}");
    assert_eq!(v["llSymIdxErr"], true, "{v}");
    assert_eq!(v["nlNoArgErr"], true, "{v}");
    assert_eq!(v["matVals"], serde_json::json!([2, 0, 0, 3, 10, 20]), "{v}");
    assert_eq!(v["tlLenAfterConsolidate"], 1, "{v}");
    assert_eq!(
        v["transformAttrAfterConsolidate"], "matrix(2,0,0,3,10,20)",
        "{v}"
    );
    assert_eq!(v["transformAttrAfterRemove"], "", "{v}");
    assert_eq!(v["emptyConsolidateIsNull"], true, "{v}");
    assert_eq!(v["dpOneArgErr"], true, "{v}");
    assert_eq!(v["tableOwnerOk"], true, "{v}");
    assert_eq!(v["specialNameCount"], 1, "{v}");
    assert_eq!(v["dpIdSymErr"], true, "{v}");
    assert_eq!(v["dpCycleName"], "HierarchyRequestError", "{v}");
    assert_eq!(v["selEndAdvanced"], 4, "{v}");
    assert_eq!(v["selSymErr"], true, "{v}");
    assert_eq!(v["ssrMissingErr"], true, "{v}");
    assert_eq!(v["srtBadModeErr"], true, "{v}");
    assert_eq!(v["peZeroArgErr"], true, "{v}");
    assert_eq!(v["touchZeroArgErr"], true, "{v}");
    assert_eq!(v["teZeroArgErr"], true, "{v}");
    assert_eq!(v["peZeroDims"], serde_json::json!([0, 0]), "{v}");
    assert_eq!(v["touchZeroRadii"], serde_json::json!([0, 0]), "{v}");
    assert_eq!(v["touchSymErr"], true, "{v}");
    assert_eq!(v["optsUnmutated"], true, "{v}");
    assert_eq!(v["explicitUtc"], "UTC", "{v}");
    assert_eq!(v["pluralNoNewErr"], true, "{v}");
    assert_eq!(v["collatorNoNewOk"], true, "{v}");
    assert_eq!(v["usedAfterGetter"], false, "{v}");
    assert_eq!(v["r1Text"], "hello", "{v}");
    assert_eq!(v["r1CloneText"], "hello", "{v}");
    assert_eq!(v["secondReadAfterTextDone"], true, "{v}");
    assert_eq!(v["r2Disturbed"], true, "{v}");
    assert_eq!(v["r2CloneThrew"], true, "{v}");
    assert_eq!(v["tsText"], "hi", "{v}");
}

#[test]
fn ctor_ladder_and_element_minting_preserve_prototypes_and_scale() {
    let mut rt =
        setup_runtime("<!doctype html><html><body><div><span>x</span></div></body></html>");
    let res = rt
        .evaluate(
            r#"(() => {
                // Direct construction of ladder-wrapped ctors preserves prototype, instanceof, .constructor
                const nl = document.querySelectorAll('span');
                const me = new MessageEvent('ping', { data: 42 });
                const mo = new MutationObserver(() => {});
                const ro = new ResizeObserver(() => {});

                // Subclassing ladder-wrapped ctors still routes through Reflect.construct(orig, args, newTarget)
                class SubME extends MessageEvent {
                    tag() { return 'sub:' + this.data; }
                }
                const sme = new SubME('sub', { data: 99 });

                // Minted DOM elements (HTML, Form, SVG) preserve full prototype chains & non-enumerable _nid
                const div = document.createElement('div');
                const form = document.createElement('form');
                const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
                const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');

                // Custom elements extending HTMLElement still construct normally
                class MyCard extends HTMLElement {
                    who() { return 'card'; }
                }
                customElements.define('my-card', MyCard);
                const card = new MyCard();

                // Illegal constructor guards remain enforced
                const throwsIllegal = (fn) => {
                    try { fn(); return false; } catch (e) { return e instanceof TypeError; }
                };

                // Repeated allocation smoke check (would blow up O(N^2) under FunctionTemplate Reflect.construct)
                for (let i = 0; i < 1500; i++) {
                    document.querySelectorAll('span');
                    new MessageEvent('t');
                    document.createElement('div');
                    document.createElementNS('http://www.w3.org/2000/svg', 'svg');
                }

                return JSON.stringify({
                    nlProto: Object.getPrototypeOf(nl) === NodeList.prototype,
                    nlInst: nl instanceof NodeList && nl.constructor === NodeList && nl.length === 1,
                    meProto: Object.getPrototypeOf(me) === MessageEvent.prototype,
                    meInst: me instanceof MessageEvent && me instanceof Event && me.constructor === MessageEvent && me.data === 42,
                    moInst: mo instanceof MutationObserver && mo.constructor === MutationObserver,
                    roInst: ro instanceof ResizeObserver && ro.constructor === ResizeObserver,
                    smeInst: sme instanceof SubME && sme instanceof MessageEvent && sme.tag() === 'sub:99',
                    divChain: div instanceof HTMLDivElement && div instanceof HTMLElement && div instanceof Element && div instanceof Node,
                    divOwnKeys: Object.keys(div),
                    formChain: form instanceof HTMLFormElement && form instanceof HTMLElement && form instanceof Element,
                    svgChain: svg instanceof SVGSVGElement && svg instanceof SVGGraphicsElement && svg instanceof SVGElement && svg instanceof Element,
                    pathChain: path instanceof SVGPathElement && path instanceof SVGGeometryElement && path instanceof SVGElement,
                    cardChain: card instanceof MyCard && card instanceof HTMLElement && card.who() === 'card',
                    illegalNl: throwsIllegal(() => new NodeList()),
                    illegalDiv: throwsIllegal(() => new HTMLDivElement()),
                    illegalForm: throwsIllegal(() => new HTMLFormElement()),
                    illegalSvg: throwsIllegal(() => new SVGSVGElement()),
                    illegalMeNoArgs: throwsIllegal(() => new MessageEvent()),
                });
            })()"#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(res.as_str().unwrap()).unwrap();
    assert_eq!(v["nlProto"], true, "{v}");
    assert_eq!(v["nlInst"], true, "{v}");
    assert_eq!(v["meProto"], true, "{v}");
    assert_eq!(v["meInst"], true, "{v}");
    assert_eq!(v["moInst"], true, "{v}");
    assert_eq!(v["roInst"], true, "{v}");
    assert_eq!(v["smeInst"], true, "{v}");
    assert_eq!(v["divChain"], true, "{v}");
    assert_eq!(v["divOwnKeys"], serde_json::json!([]), "{v}");
    assert_eq!(v["formChain"], true, "{v}");
    assert_eq!(v["svgChain"], true, "{v}");
    assert_eq!(v["pathChain"], true, "{v}");
    assert_eq!(v["cardChain"], true, "{v}");
    assert_eq!(v["illegalNl"], true, "{v}");
    assert_eq!(v["illegalDiv"], true, "{v}");
    assert_eq!(v["illegalForm"], true, "{v}");
    assert_eq!(v["illegalSvg"], true, "{v}");
    assert_eq!(v["illegalMeNoArgs"], true, "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn js_to_rust_port_symbol_clone_and_leading_zero_index_contracts() {
    let mut rt = setup_runtime(
        "<!doctype html><html><body><div id='d' class='alpha beta'></div></body></html>",
    );
    let res = rt
        .evaluate(
            r#"(() => {
                // 1. Notification data: Symbol must throw DataCloneError (no leaked TypeError)
                //    and cyclic object with a Symbol must terminate without blowup.
                let symErr = '';
                try { new Notification('t', { data: Symbol('x') }); } catch (e) { symErr = e && e.name; }
                const cyc = { a: 1 };
                cyc.self = cyc;
                cyc.bad = Symbol('y');
                let cycErr = '';
                try { new Notification('t', { data: cyc }); } catch (e) { cycErr = e && e.name; }

                // 2. DOMTokenList & DataTransferItemList must follow WebIDL array index rules:
                //    leading-zero keys ("01", "00") are NOT array indices.
                const cl = document.getElementById('d').classList;
                const dt = new DataTransfer();
                dt.items.add('first', 'text/plain');
                dt.items.add('second', 'text/html');

                // 3. structuredClone must preserve sparse array length & trailing holes (O(1))
                const sparse = new Array(5);
                sparse[1] = 'x';
                const clonedSparse = structuredClone(sparse);

                // 4. Headers / WebSocket / WebSocketStream must throw TypeError on bad iterators
                const badNext = { [Symbol.iterator]() { return { next() { return 42; } }; } };
                const noNext = { [Symbol.iterator]() { return { next: 123 }; } };
                const catchName = fn => { try { fn(); return ''; } catch (e) { return e && e.name || String(e); } };
                const hdrBadNext = catchName(() => new Headers(badNext));
                const hdrNoNext = catchName(() => new Headers(noNext));
                const wsBadNext = catchName(() => new WebSocket('wss://example.com', badNext));
                const wssBadNext = catchName(() => new WebSocketStream('wss://example.com', { protocols: badNext }));

                // 5. Deeply nested JS structures must fail/return gracefully (no native stack overflow)
                //    and Error with a Symbol `name` must not leak a TypeError into structuredClone.
                let deep = { leaf: 1 };
                for (let i = 0; i < 600; i++) deep = { next: deep };
                const deepCloneErr = catchName(() => structuredClone(deep));

                const symErrObj = new Error('boom');
                symErrObj.name = Symbol('x');
                const clonedSymErr = structuredClone(symErrObj);

                const symMsgErr = new Error('orig');
                symMsgErr.message = Symbol('m');
                const clonedSymMsgErr = structuredClone(symMsgErr);

                const deepMq = 'not ('.repeat(600) + 'min-width: 0px' + ')'.repeat(600);
                const deepMqOk = typeof window.matchMedia(deepMq).matches === 'boolean';

                let deepKey = 1;
                for (let i = 0; i < 600; i++) deepKey = [deepKey];
                const deepIdbErr = catchName(() => indexedDB.cmp(deepKey, deepKey));

                let deepMath = CSS.px(1);
                for (let i = 0; i < 200; i++) deepMath = new CSSMathNegate(deepMath);
                const deepMathOk = typeof deepMath.toString() === 'string' && typeof deepMath.equals(deepMath) === 'boolean';

                const cycDoc = { nodeType: 9 };
                cycDoc.doctype = cycDoc;
                const cycXmlOk = typeof new XMLSerializer().serializeToString(cycDoc) === 'string';

                const deepCss = '@media all { '.repeat(200) + 'a { color: red; }' + ' }'.repeat(200);
                const ss = new CSSStyleSheet();
                ss.replaceSync(deepCss);
                const deepCssOk = ss.cssRules.length >= 1;

                // 6. VideoFrame / AudioBuffer / Canvas2D extreme dimensions & coordinates must
                //    not overflow or OOM-abort.
                const vfOomErr = catchName(() => new VideoFrame({ width: 0x10000000, height: 0x10000000 }, { timestamp: 0 }));
                const abOomErr = catchName(() => new AudioBuffer({ numberOfChannels: 100000000, length: 16, sampleRate: 44100 }));
                const cvs = document.createElement('canvas');
                cvs.width = 4; cvs.height = 4;
                const ctx = cvs.getContext('2d');
                const im = ctx.createImageData(2, 2);
                ctx.putImageData(im, -1e10, -1e10);
                ctx.putImageData(im, 1e10, 1e10);
                ctx.fillText('hi', 1e10, 1e10);
                ctx.fillText('hi', -1e10, -1e10);
                const btoaVal = btoa('hello world');

                return JSON.stringify({
                    symErr,
                    cycErr,
                    cl0: cl[0],
                    cl1: cl[1],
                    cl01Undef: cl['01'] === undefined,
                    cl00Undef: cl['00'] === undefined,
                    has0: '0' in cl,
                    has01: '01' in cl,
                    dt0: dt.items[0] ? dt.items[0].type : null,
                    dt01: dt.items['01'] === undefined,
                    dtDesc01: Object.getOwnPropertyDescriptor(dt.items, '01') === undefined,
                    sparseLen: clonedSparse.length,
                    sparseHole0: !(0 in clonedSparse),
                    sparseVal1: clonedSparse[1],
                    sparseHole4: !(4 in clonedSparse),
                    hdrBadNext,
                    hdrNoNext,
                    wsBadNext,
                    wssBadNext,
                    deepCloneErr,
                    clonedSymErrMsg: clonedSymErr && clonedSymErr.message,
                    clonedSymErrName: clonedSymErr && clonedSymErr.name,
                    clonedSymMsgOk: clonedSymMsgErr instanceof Error,
                    deepMqOk,
                    deepIdbErr,
                    deepMathOk,
                    cycXmlOk,
                    deepCssOk,
                    vfOomErr,
                    abOomErr,
                    btoaVal,
                });
            })()"#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(
        res.as_str()
            .unwrap_or_else(|| panic!("non-string eval: {res:?}")),
    )
    .unwrap();
    assert_eq!(v["symErr"], "DataCloneError", "{v}");
    assert_eq!(v["cycErr"], "DataCloneError", "{v}");
    assert_eq!(v["cl0"], "alpha", "{v}");
    assert_eq!(v["cl1"], "beta", "{v}");
    assert_eq!(v["cl01Undef"], true, "{v}");
    assert_eq!(v["cl00Undef"], true, "{v}");
    assert_eq!(v["has0"], true, "{v}");
    assert_eq!(v["has01"], false, "{v}");
    assert_eq!(v["dt0"], "text/plain", "{v}");
    assert_eq!(v["dt01"], true, "{v}");
    assert_eq!(v["dtDesc01"], true, "{v}");
    assert_eq!(v["sparseLen"], 5, "{v}");
    assert_eq!(v["sparseHole0"], true, "{v}");
    assert_eq!(v["sparseVal1"], "x", "{v}");
    assert_eq!(v["sparseHole4"], true, "{v}");
    assert_eq!(v["hdrBadNext"], "TypeError", "{v}");
    assert_eq!(v["hdrNoNext"], "TypeError", "{v}");
    assert_eq!(v["wsBadNext"], "TypeError", "{v}");
    assert_eq!(v["wssBadNext"], "TypeError", "{v}");
    assert_eq!(v["deepCloneErr"], "RangeError", "{v}");
    assert_eq!(v["clonedSymErrMsg"], "boom", "{v}");
    assert_eq!(v["clonedSymErrName"], "Error", "{v}");
    assert_eq!(v["clonedSymMsgOk"], true, "{v}");
    assert_eq!(v["deepMqOk"], true, "{v}");
    assert_eq!(v["deepIdbErr"], "DataError", "{v}");
    assert_eq!(v["deepMathOk"], true, "{v}");
    assert_eq!(v["cycXmlOk"], true, "{v}");
    assert_eq!(v["deepCssOk"], true, "{v}");
    assert_eq!(v["vfOomErr"], "TypeError", "{v}");
    assert_eq!(v["abOomErr"], "NotSupportedError", "{v}");
    assert_eq!(v["btoaVal"], "aGVsbG8gd29ybGQ=", "{v}");

    // 7. OPFS writable truncate/write beyond quota must reject with QuotaExceededError (no 4GB OOM),
    //    cyclic `{ _bytes: self }` must not stack-overflow, and NodeList.prototype.forEach/values must
    //    propagate index-getter exceptions instead of swallowing them.
    let opfs = rt
        .call_function_on_remote(
            r#"async () => {
                const root = await navigator.storage.getDirectory();
                const fh = await root.getFileHandle('q.bin', { create: true });
                const w = await fh.createWritable();
                let truncErr = '';
                try { await w.truncate(0xFFFFFFFF); } catch (e) { truncErr = e && e.name || String(e); }
                let writeErr = '';
                try { await w.write({ type: 'write', position: 0xFFFFFFFF, data: 'a' }); } catch (e) { writeErr = e && e.name || String(e); }
                const cycBytes = {};
                cycBytes._bytes = cycBytes;
                await w.write(cycBytes);
                await w.close();

                const throwing = { length: 1 };
                Object.defineProperty(throwing, 0, { get() { throw new RangeError('getter-boom'); } });
                let feErr = '';
                try { NodeList.prototype.forEach.call(throwing, () => {}); } catch (e) { feErr = e && e.message || String(e); }
                let valErr = '';
                try { NodeList.prototype.values.call(throwing).next(); } catch (e) { valErr = e && e.message || String(e); }

                // 8. document.getElementsByName with embedded newline must not throw CSS SyntaxError
                const nlNewlineLen = document.getElementsByName('a\nb').length;

                // 9. Round 16: sparse/huge-length JS objects must not OOM or hang WebIDL loops
                const cv = document.createElement('canvas');
                const ctx = cv.getContext('2d');
                let roundRectSparseErr = '';
                try { ctx.roundRect(0, 0, 10, 10, new Array(1_000_000_000)); } catch (e) { roundRectSparseErr = e.name; }

                const fakeCsLen = getComputedStyle({ style: { length: 0xFFFFFFFF } }).length;

                const finp = document.createElement('input');
                finp.type = 'file';
                const sparseFiles = { length: 0xFFFFFFFF };
                sparseFiles[0] = new File(['ok'], 'a.txt');
                let sparseFilesErr = '';
                try { finp.files = sparseFiles; } catch (e) { sparseFilesErr = e.name; }
                const sparseFilesLen = finp.files.length;

                const idbSparseKeys = await new Promise((resolve, reject) => {
                    const req = indexedDB.open('r16_sparse_multi', 1);
                    req.onupgradeneeded = () => {
                        const s = req.result.createObjectStore('items', { keyPath: 'id' });
                        s.createIndex('tags', 'tags', { multiEntry: true });
                    };
                    req.onsuccess = () => {
                        const db = req.result;
                        const tx = db.transaction('items', 'readwrite');
                        const s = tx.objectStore('items');
                        const sparse = new Array(1_000_000_000);
                        sparse[0] = 'alpha';
                        sparse[500_000_000] = 'omega';
                        s.put({ id: 1, tags: sparse });
                        const gr = s.index('tags').getAllKeys();
                        gr.onsuccess = () => { db.close(); resolve(gr.result); };
                        gr.onerror = () => { db.close(); reject(gr.error); };
                    };
                    req.onerror = () => reject(req.error);
                });

                // 10. Round 17: deep XPath & CSS selector nesting must reject cleanly without stack overflow
                let deepSelThrew = false;
                try {
                    document.querySelector(':is('.repeat(4000) + 'div' + ')'.repeat(4000));
                } catch (e) {
                    deepSelThrew = e && (e.name === 'SyntaxError' || e instanceof DOMException);
                }
                let deepXpathParenThrew = false;
                try {
                    document.evaluate('('.repeat(4000) + '1' + ')'.repeat(4000), document, null, 0, null);
                } catch (e) {
                    deepXpathParenThrew = true;
                }
                let deepXpathChainThrew = false;
                try {
                    document.evaluate('1' + '+1'.repeat(4000), document, null, 0, null);
                } catch (e) {
                    deepXpathChainThrew = true;
                }

                // 11. Round 19/20: Canvas2D extreme coords, thick stroke, and sparse Path2D._subs
                const imgDataMin = ctx.getImageData(-1e30, -1e30, 4, 4);
                ctx.drawImage(cv, -1e30, -1e30, 4, 4);
                ctx.drawImage(cv, -Infinity, 0, 4, 4);
                ctx.fillText('ab', -1e30, -1e30);
                ctx.fillText('ab', 1e30, 10);
                ctx.lineWidth = 300;
                ctx.beginPath();
                ctx.moveTo(0, 0);
                ctx.lineTo(1e6, 0);
                ctx.stroke();
                const badPath = new Path2D();
                badPath._subs = new Array(1_000_000_000);
                ctx.fill(badPath);

                // 12. Round 21: AnalyserNode huge-length, Path2D.addPath sparse, WebIDL sequence cap, AudioBuffer fast copy
                const oac = new OfflineAudioContext(1, 64, 44100);
                const an = oac.createAnalyser();
                const fakeBins = { length: 0xFFFFFFFF };
                an.getByteFrequencyData(fakeBins);
                const anCappedOk = fakeBins[0] !== undefined && fakeBins[an.frequencyBinCount] === undefined;

                const dstPath = new Path2D();
                dstPath.addPath(badPath);

                let infSeqErr = '';
                try {
                    ctx.setLineDash({
                        [Symbol.iterator]() {
                            return { next() { return { value: 1, done: false }; } };
                        }
                    });
                } catch (e) {
                    infSeqErr = e.name;
                }

                const rendered = await oac.startRendering();
                const chOut = new Float32Array(4);
                rendered.copyFromChannel(chOut, 0, 0);
                const copyOk = chOut[0] === rendered.getChannelData(0)[0];

                // 13. Round 22: infinite iterators in Blob/URLSearchParams/animate & sticky firstChild in replaceChildren
                const mkInf = val => ({ [Symbol.iterator]() { return { next() { return { value: val, done: false }; } }; } });
                let blobInfErr = '';
                try { new Blob(mkInf('a')); } catch (e) { blobInfErr = e.name; }
                let uspInfErr = '';
                try { new URLSearchParams(mkInf(['k', 'v'])); } catch (e) { uspInfErr = e.name; }
                let animInfErr = '';
                try { document.body.animate(mkInf({ opacity: 1 })); } catch (e) { animInfErr = e.name; }
                let rcCalls = 0;
                const stickyChild = {};
                Element.prototype.replaceChildren.call({
                    get firstChild() { return stickyChild; },
                    removeChild() { rcCalls++; },
                    appendChild() {},
                });

                // 14. Round 23: cyclic fake DOM objects in closest/normalize/after/getClientRects must terminate cleanly
                const cycClosest = { nodeType: 1, matches() { return false; } };
                cycClosest.parentNode = cycClosest;
                const cycClosestRes = Element.prototype.closest.call(cycClosest, ':modal');

                const cycText = { nodeType: 3, data: 'x' };
                cycText.nextSibling = cycText;
                Node.prototype.normalize.call({ firstChild: cycText, removeChild() {} });

                const cycSib = { parentNode: { insertBefore() {}, removeChild() {} } };
                cycSib.nextSibling = cycSib;
                Element.prototype.after.call(cycSib, cycSib);

                const cycRect = { isConnected: true, nodeType: 1 };
                cycRect.parentElement = cycRect;
                let cycRectLen = 0;
                try { cycRectLen = Element.prototype.getClientRects.call(cycRect).length; } catch (_) {}

                // 15. Round 24: deep DOM recursion guards (Range, DOMParser, SVG, Sanitizer, Option)
                let deepSvg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
                let curG = deepSvg;
                for (let i = 0; i < 600; i++) {
                    const g = document.createElementNS('http://www.w3.org/2000/svg', 'g');
                    curG.appendChild(g);
                    curG = g;
                }
                const deepSvgFound = deepSvg.getElementById('missing') === null;
                const deepHost = document.createElement('div');
                deepHost.setHTML('<div>'.repeat(600) + 'ok' + '</div>'.repeat(600));
                const deepOpt = document.createElement('option');
                let curSp = deepOpt;
                for (let i = 0; i < 600; i++) {
                    const sp = document.createElement('span');
                    curSp.appendChild(sp);
                    curSp = sp;
                }
                const deepOptTextLen = deepOpt.text.length;
                const deepRng = document.createRange();
                deepRng.selectNodeContents(deepOpt);
                const deepRngTextLen = deepRng.toString().length;

                // 16. Round 25: cyclic lookupNamespaceURI/lookupPrefix/nextElementSibling/checkVisibility/scrollIntoView
                const cycNs = { nodeType: 1, getAttribute() { return null; }, attributes: [] };
                cycNs.parentElement = cycNs;
                const cycNsNull = Node.prototype.lookupNamespaceURI.call(cycNs, 'foo') === null
                    && Node.prototype.lookupPrefix.call(cycNs, 'urn:x') === null;
                const cycNext = { nodeType: 3 };
                cycNext.nextSibling = cycNext;
                const cycNextNull = Object.getOwnPropertyDescriptor(Element.prototype, 'nextElementSibling').get.call(cycNext) === null;
                const cycVis = { nodeType: 1, isConnected: true };
                cycVis.parentElement = cycVis;
                let cycVisBool = true;
                try { cycVisBool = typeof Element.prototype.checkVisibility.call(cycVis) === 'boolean'; } catch (_) {}
                try { Element.prototype.scrollIntoView.call(cycVis); } catch (_) {}

                // 17. Round 29: sparse MutationObserver attributeFilter OOM & deep CSSGroupingRule cssText stack overflow
                let moSparseErr = '';
                try {
                    new MutationObserver(() => {}).observe(document.body, {
                        attributeFilter: new Array(1_000_000_000),
                    });
                } catch (e) {
                    moSparseErr = e && e.name ? e.name : String(e);
                }
                const deepSheet = new CSSStyleSheet();
                deepSheet.insertRule('@media all {}');
                let curRule = deepSheet.cssRules[0];
                for (let i = 0; i < 600; i++) {
                    curRule.insertRule('@media all {}');
                    curRule = curRule.cssRules[0];
                }
                const deepRuleCssLen = deepSheet.cssRules[0].cssText.length;

                // 18. Round 31: CSS.escape CSSOM §2.1 contract (leading digits, -digit, lone '-', NUL, C0, non-ASCII, 0-arg TypeError)
                let cssEsc0ArgErr = '';
                try { CSS.escape(); } catch (e) { cssEsc0ArgErr = e.name; }
                const cssEscOk = CSS.escape('0abc') === '\\30 abc'
                    && CSS.escape('-0abc') === '-\\30 abc'
                    && CSS.escape('-') === '\\-'
                    && CSS.escape('--') === '--'
                    && CSS.escape('\x00') === '\uFFFD'
                    && CSS.escape('\x01\x7f') === '\\1 \\7f '
                    && CSS.escape('中文') === '中文'
                    && CSS.escape('a.b:c') === 'a\\.b\\:c';

                return JSON.stringify({
                    truncErr,
                    writeErr,
                    feErr,
                    valErr,
                    nlNewlineLen,
                    roundRectSparseErr,
                    fakeCsLen,
                    sparseFilesErr,
                    sparseFilesLen,
                    idbSparseKeys,
                    deepSelThrew,
                    deepXpathParenThrew,
                    deepXpathChainThrew,
                    imgDataMinLen: imgDataMin.data.length,
                    anCappedOk,
                    infSeqErr,
                    copyOk,
                    blobInfErr,
                    uspInfErr,
                    animInfErr,
                    rcCalls,
                    cycClosestNull: cycClosestRes === null,
                    cycRectLen,
                    deepSvgFound,
                    deepOptTextLen,
                    deepRngTextLen,
                    cycNsNull,
                    cycNextNull,
                    cycVisBool,
                    moSparseErr,
                    deepRuleCssLen,
                    cssEsc0ArgErr,
                    cssEscOk,
                });
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let ov: serde_json::Value =
        serde_json::from_str(opfs.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(ov["truncErr"], "QuotaExceededError", "{ov}");
    assert_eq!(ov["writeErr"], "QuotaExceededError", "{ov}");
    assert_eq!(ov["feErr"], "getter-boom", "{ov}");
    assert_eq!(ov["valErr"], "getter-boom", "{ov}");
    assert_eq!(ov["nlNewlineLen"], 0, "{ov}");
    assert_eq!(ov["roundRectSparseErr"], "RangeError", "{ov}");
    assert!(ov["fakeCsLen"].as_u64().unwrap() > 0, "{ov}");
    assert_eq!(ov["sparseFilesErr"], "TypeError", "{ov}");
    assert_eq!(ov["sparseFilesLen"], 0, "{ov}");
    assert_eq!(ov["idbSparseKeys"], serde_json::json!([1, 1]), "{ov}");
    assert_eq!(ov["deepSelThrew"], true, "{ov}");
    assert_eq!(ov["deepXpathParenThrew"], true, "{ov}");
    assert_eq!(ov["deepXpathChainThrew"], true, "{ov}");
    assert_eq!(ov["imgDataMinLen"], 64, "{ov}");
    assert_eq!(ov["anCappedOk"], true, "{ov}");
    assert_eq!(ov["infSeqErr"], "RangeError", "{ov}");
    assert_eq!(ov["copyOk"], true, "{ov}");
    assert_eq!(ov["blobInfErr"], "RangeError", "{ov}");
    assert_eq!(ov["uspInfErr"], "RangeError", "{ov}");
    assert_eq!(ov["animInfErr"], "RangeError", "{ov}");
    assert_eq!(ov["rcCalls"], 1, "{ov}");
    assert_eq!(ov["cycClosestNull"], true, "{ov}");
    assert!(ov["cycRectLen"].as_u64().is_some(), "{ov}");
    assert_eq!(ov["deepSvgFound"], true, "{ov}");
    assert_eq!(ov["deepOptTextLen"], 0, "{ov}");
    assert_eq!(ov["deepRngTextLen"], 0, "{ov}");
    assert_eq!(ov["cycNsNull"], true, "{ov}");
    assert_eq!(ov["cycNextNull"], true, "{ov}");
    assert_eq!(ov["cycVisBool"], true, "{ov}");
    assert_eq!(ov["moSparseErr"], "RangeError", "{ov}");
    assert!(ov["deepRuleCssLen"].as_u64().unwrap() > 0, "{ov}");
    assert_eq!(ov["cssEsc0ArgErr"], "TypeError", "{ov}");
    assert_eq!(ov["cssEscOk"], true, "{ov}");
}

#[tokio::test(flavor = "current_thread")]
async fn round35_webidl_infinite_iterators_sparse_adopted_sheets_and_nv12_crop() {
    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                const mkInf = (val) => ({
                    [Symbol.iterator]() {
                        return { next: () => ({ done: false, value: val }) };
                    }
                });
                const catchName = (fn) => {
                    try { fn(); return "NONE"; } catch (e) { return e && e.name ? e.name : String(e); }
                };

                const hdrOuter = catchName(() => new Headers(mkInf(["a", "b"])));
                const hdrInner = catchName(() => new Headers([mkInf("x")]));
                const hdrBadLen = catchName(() => new Headers([["a", "b", "c"]]));
                const ioInf = catchName(() => new IntersectionObserver(() => {}, { threshold: mkInf(0.5) }));
                const asInf = catchName(() => AbortSignal.any(mkInf(new AbortController().signal)));
                const notifActInf = catchName(() => new Notification("hi", { actions: mkInf({}) }));
                const notifVibInf = catchName(() => new Notification("hi", { vibrate: mkInf(10) }));
                const ecInf = catchName(() => new EditContext().updateCharacterBounds(0, mkInf(new DOMRect())));
                const selInf = catchName(() => getSelection().getComposedRanges({ shadowRoots: mkInf(null) }));

                // Sparse adoptedStyleSheets must not OOM Rust Vec::with_capacity(1_000_000_000).
                const sparseSheets = [];
                sparseSheets.length = 1_000_000_000;
                document._adoptedStyleSheets = sparseSheets;
                document.adoptedStyleSheets = [];
                const adoptedCleared = document.adoptedStyleSheets.length === 0;

                // NV12 visibleRect crop: 4x4 Y plane (16 bytes) + 4x2 interleaved UV plane (8 bytes).
                // Bottom-right 2x2 tile (x=2, y=2, w=2, h=2) corresponds to UV row 1, bytes 2..4 = [77, 88].
                const nv12 = new Uint8Array(24);
                nv12.fill(10, 0, 16);
                nv12[16] = 11; nv12[17] = 22; nv12[18] = 33; nv12[19] = 44; // UV row 0
                nv12[20] = 55; nv12[21] = 66; nv12[22] = 77; nv12[23] = 88; // UV row 1
                const vf = new VideoFrame(nv12, {
                    format: "NV12",
                    codedWidth: 4,
                    codedHeight: 4,
                    timestamp: 0,
                    visibleRect: { x: 2, y: 2, width: 2, height: 2 },
                });
                const cropped = new Uint8Array(vf.allocationSize());
                await vf.copyTo(cropped);
                vf.close();
                const nv12Uv = [cropped[4], cropped[5]];

                return JSON.stringify({
                    hdrOuter,
                    hdrInner,
                    hdrBadLen,
                    ioInf,
                    asInf,
                    notifActInf,
                    notifVibInf,
                    ecInf,
                    selInf,
                    adoptedCleared,
                    nv12Uv,
                });
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["hdrOuter"], "RangeError", "{v}");
    assert_eq!(v["hdrInner"], "RangeError", "{v}");
    assert_eq!(v["hdrBadLen"], "TypeError", "{v}");
    assert_eq!(v["ioInf"], "RangeError", "{v}");
    assert_eq!(v["asInf"], "RangeError", "{v}");
    assert_eq!(v["notifActInf"], "RangeError", "{v}");
    assert_eq!(v["notifVibInf"], "RangeError", "{v}");
    assert_eq!(v["ecInf"], "RangeError", "{v}");
    assert_eq!(v["selInf"], "RangeError", "{v}");
    assert_eq!(v["adoptedCleared"], true, "{v}");
    assert_eq!(v["nv12Uv"], serde_json::json!([77, 88]), "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn round37_template_cycle_css_ownkeys_formdata_sparse_and_canvas_ops() {
    let mut rt = setup_runtime("<!doctype html><html><body><div id='d'></div></body></html>");
    rt.expose_ops_for_test();
    let result = rt
        .call_function_on_remote(
            r#"() => {
                // 1. <template> host-including cycle must throw HierarchyRequestError and never hang/OOM cloneNode(true).
                const t = document.createElement('template');
                t.content.appendChild(document.createElement('span'));
                let tplCycleThrew = false;
                try {
                    t.content.appendChild(t);
                } catch (e) {
                    tplCycleThrew = e && e.name === 'HierarchyRequestError';
                }
                const tc = t.cloneNode(true);
                const tplCloneChildren = tc.content.childNodes.length;

                // 2. CSSStyleDeclaration ownKeys trap must not OOM on huge length or _CSS_PROPERTY_NAMES.
                const div = document.getElementById('d');
                div.style.color = 'red';
                const origLenDesc = Object.getOwnPropertyDescriptor(CSSStyleDeclaration.prototype, 'length');
                let ownKeysLen = 0;
                try {
                    Object.defineProperty(CSSStyleDeclaration.prototype, 'length', {
                        configurable: true,
                        get() { return 0x7FFFFFFF; },
                    });
                    ownKeysLen = Object.keys(div.style).length;
                } finally {
                    if (origLenDesc) Object.defineProperty(CSSStyleDeclaration.prototype, 'length', origLenDesc);
                }

                // 3. FormData backing entries live in NativeArena (no `_d` JS property);
                //    even if page JS plants a huge sparse `_d` expando, operations ignore it.
                const fd = new FormData();
                fd.append('a', '1');
                const fdNoInternalD = fd._d === undefined;
                fd._d = [];
                fd._d.length = 0x7FFFFFFF;
                fd.set('b', '2');
                const fdGetA = fd.get('a');
                const fdHasB = fd.has('b');
                fd.delete('a');
                const fdHasAAfter = fd.has('a');

                // 4. op_canvas_store overflow dimensions & op_canvas_text NaN size must not panic.
                let storeRes = false;
                if (typeof _OPS === 'object' && typeof _OPS.op_canvas_store === 'function') {
                    storeRes = _OPS.op_canvas_store(1, 0xFFFFFFFF, 0xFFFFFFFF, new Uint8Array(0));
                }
                let textTileEmpty = true;
                if (typeof _OPS === 'object' && typeof _OPS.op_canvas_text === 'function') {
                    const tile = _OPS.op_canvas_text('hi', NaN, false, false, new Uint8Array([0, 0, 0, 255]));
                    textTileEmpty = tile.width === 0 && tile.height === 0;
                }

                return JSON.stringify({
                    tplCycleThrew,
                    tplCloneChildren,
                    ownKeysCapped: ownKeysLen > 0 && ownKeysLen <= 70000,
                    fdNoInternalD,
                    fdGetA,
                    fdHasB,
                    fdHasAAfter,
                    storeRes,
                    textTileEmpty,
                });
            }"#,
            None,
            &[],
            false,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["tplCycleThrew"], true, "{v}");
    assert_eq!(v["tplCloneChildren"], 1, "{v}");
    assert_eq!(v["ownKeysCapped"], true, "{v}");
    assert_eq!(v["fdNoInternalD"], true, "{v}");
    assert_eq!(v["fdGetA"], "1", "{v}");
    assert_eq!(v["fdHasB"], true, "{v}");
    assert_eq!(v["fdHasAAfter"], false, "{v}");
    assert_eq!(v["storeRes"], false, "{v}");
    assert_eq!(v["textTileEmpty"], true, "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn round38_op_sleep_infinity_and_huge_ms_never_panic() {
    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    rt.expose_ops_for_test();
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                // Non-finite and negative sleeps resolve immediately without panicking
                // tokio::time::sleep on Instant overflow.
                await _OPS.op_sleep(Infinity);
                await _OPS.op_sleep(NaN);
                await _OPS.op_sleep(-10);
                // Huge finite value is clamped to a safe timer-wheel duration (not awaited
                // to completion; merely arming the sleep previously panicked synchronously
                // on Instant::now() + Duration::from_millis(u64::MAX)).
                const huge = _OPS.op_sleep(1e30);
                const raced = await Promise.race([
                    huge.then(() => 'slept'),
                    new Promise(r => setTimeout(() => r('armed_ok'), 5)),
                ]);
                return raced;
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(result.value, Some(serde_json::json!("armed_ok")));
}

#[tokio::test(flavor = "current_thread")]
async fn round40_sparse_webidl_arrays_do_not_hang_or_oom() {
    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                const catchName = fn => { try { fn(); return ''; } catch (e) { return e && e.name || String(e); } };
                const sparse = [];
                sparse.length = 0x7FFFFFFF;

                // 1. MessageEvent({ ports: sparse }) must reject immediately without hanging.
                const msgErr = catchName(() => new MessageEvent('x', { ports: sparse }));

                // 2. Sanitizer({ elements: sparse, replaceWithChildrenElements: sparse }) must not hang.
                let sanOk = true;
                if (typeof Sanitizer === 'function') {
                    const s = new Sanitizer({ elements: sparse, replaceWithChildrenElements: sparse });
                    sanOk = typeof s === 'object' && s !== null;
                }

                // 3. RTCPeerConnection({ iceServers: sparse }) & nested urls: sparse must reject cleanly.
                let rtcServersErr = '';
                let rtcUrlsErr = '';
                let rtcHdrErr = '';
                if (typeof RTCPeerConnection === 'function') {
                    rtcServersErr = catchName(() => new RTCPeerConnection({ iceServers: sparse }));
                    rtcUrlsErr = catchName(() => new RTCPeerConnection({ iceServers: [{ urls: sparse }] }));
                    const pc = new RTCPeerConnection();
                    const tr = pc.addTransceiver('audio');
                    if (tr && typeof tr.setHeaderExtensionsToNegotiate === 'function') {
                        rtcHdrErr = catchName(() => tr.setHeaderExtensionsToNegotiate(sparse));
                    }
                    pc.close();
                }

                // 4. Forged sparse key.usages on SubtleCrypto must not hang.
                let cryptoErr = '';
                if (crypto && crypto.subtle) {
                    const rawKey = await crypto.subtle.importKey(
                        'raw',
                        new Uint8Array(16),
                        { name: 'AES-GCM' },
                        false,
                        ['encrypt'],
                    );
                    Object.defineProperty(rawKey, 'usages', { value: sparse, configurable: true });
                    try {
                        await crypto.subtle.encrypt({ name: 'AES-GCM', iv: new Uint8Array(12) }, rawKey, new Uint8Array(4));
                    } catch (e) {
                        cryptoErr = e && e.name || String(e);
                    }
                }

                return JSON.stringify({ msgErr, sanOk, rtcServersErr, rtcUrlsErr, rtcHdrErr, cryptoErr });
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["msgErr"], "RangeError", "{v}");
    assert_eq!(v["sanOk"], true, "{v}");
    assert_eq!(v["rtcServersErr"], "SyntaxError", "{v}");
    assert_eq!(v["rtcUrlsErr"], "SyntaxError", "{v}");
    assert_eq!(v["rtcHdrErr"], "TypeError", "{v}");
    assert_ne!(v["cryptoErr"], "", "{v}");
}

#[test]
fn global_diting_slots_and_patch_slots_bounded() {
    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    let (diting_globals, patch_slots_len) = rt.runtime.with_scope(|scope| {
        let g = scope.get_current_context().global(scope);
        let mut names = Vec::new();
        if let Some(arr) = g.get_own_property_names(
            scope,
            v8::GetPropertyNamesArgs {
                mode: v8::KeyCollectionMode::OwnOnly,
                property_filter: v8::PropertyFilter::ALL_PROPERTIES,
                index_filter: v8::IndexFilter::IncludeIndices,
                ..Default::default()
            },
        ) {
            for i in 0..arr.length() {
                if let Some(k) = arr.get_index(scope, i) {
                    let s = k.to_rust_string_lossy(scope);
                    if s.starts_with("__diting_") {
                        names.push(s);
                    }
                }
            }
        }
        names.sort();
        let ps_len = diting_webidl::patch_slots_len(scope, g);
        (names, ps_len)
    });
    eprintln!(
        "live globalThis.__diting_* ({}): {:?}\npatch_slots.length = {}",
        diting_globals.len(),
        diting_globals,
        patch_slots_len
    );
    assert!(
        !diting_globals.iter().any(|n| n == "__diting_patch_slots"),
        "__diting_patch_slots must live in v8::Private, not globalThis"
    );
    assert!(
        diting_globals.iter().any(|n| n == "__diting_cdp"),
        "expected consolidated __diting_cdp bridge on globalThis: {diting_globals:?}"
    );
    assert!(
        diting_globals.len() <= 6,
        "globalThis.__diting_* exceeded H5 cap (<= 6): {} {:?}",
        diting_globals.len(),
        diting_globals
    );
    // M8: Unprivileged eval must NOT see `__diting_cdp`, while privileged eval sees the frozen bridge.
    assert_eq!(
        rt.evaluate("typeof globalThis.__diting_cdp === 'undefined'")
            .unwrap(),
        serde_json::json!(true)
    );
    let cdp_ok = rt
        .evaluate_privileged(
            "(() => { \
                const d = Object.getOwnPropertyDescriptor(globalThis, '__diting_cdp'); \
                return !!d && !d.enumerable && !d.writable && !d.configurable \
                    && Object.isFrozen(globalThis.__diting_cdp) \
                    && Object.getPrototypeOf(globalThis.__diting_cdp) === null \
                    && typeof globalThis.__diting_checkElementCsp === 'undefined' \
                    && typeof globalThis.__diting_flushCspViolations === 'undefined' \
                    && typeof globalThis.__diting_reportUncaughtError === 'undefined' \
                    && typeof globalThis.__diting_imgState === 'undefined' \
                    && typeof globalThis.__diting_markTrusted === 'undefined' \
                    && typeof globalThis.__diting_cdp.markTrusted === 'function' \
                    && typeof globalThis.__diting_cdp.hitTarget === 'function' \
                    && typeof globalThis.__diting_cdp.getEventListeners === 'function'; \
            })()",
        )
        .unwrap();
    assert_eq!(cdp_ok, serde_json::json!(true));
}

#[tokio::test(flavor = "current_thread")]
async fn wave_a_p0_crash_ub_realm_iframe_ops_hardening() {
    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    rt.set_url("https://host.example/app");
    let res = rt
        .call_function_on_remote(
            r#"async () => {
                // A5: globalThis._OPS must not be exposed to untrusted page JS.
                const opsHidden = typeof globalThis._OPS === 'undefined'
                    && Object.getOwnPropertyDescriptor(globalThis, '_OPS') === undefined;

                // A1: Non-ASCII datetime-local sanitizer output must not panic/SIGABRT.
                const origSan = window._ns_sanitizeDateValue;
                window._ns_sanitizeDateValue = () => '2020-01-01T🎉🎉';
                const inp = document.createElement('input');
                inp.type = 'datetime-local';
                inp.value = 'x';
                const dtVal = inp.value;
                window._ns_sanitizeDateValue = origSan;

                // A1: VideoFrame displayWidth getter throwing on 2nd read must not panic
                // (must only be read once per WebIDL).
                let dwReads = 0;
                const vfInit = {
                    format: 'RGBA',
                    codedWidth: 2,
                    codedHeight: 2,
                    timestamp: 0,
                    get displayWidth() {
                        dwReads++;
                        if (dwReads > 1) throw new Error('second read');
                        return 2;
                    },
                    displayHeight: 2,
                };
                const vf = new VideoFrame(new Uint8Array(16), vfInit);
                const vfOk = vf.displayWidth === 2 && vf.displayHeight === 2 && dwReads === 1;
                vf.close();

                // A2: Array.prototype pollution must not crash ReadableStream/WritableStream.
                const origShift = Array.prototype.shift;
                const orig11 = Object.getOwnPropertyDescriptor(Array.prototype, '11');
                let streamOk = false;
                try {
                    Array.prototype.shift = () => ({});
                    Object.defineProperty(Array.prototype, '11', {
                        configurable: true,
                        get() { return {}; },
                    });
                    const rs = new ReadableStream({
                        start(ctrl) {
                            ctrl.enqueue('chunk1');
                            ctrl.close();
                        }
                    });
                    const rdr = rs.getReader();
                    const r1 = await rdr.read();
                    const r2 = await rdr.read();
                    const written = [];
                    const ws = new WritableStream({
                        write(c) { written.push(c); }
                    });
                    const wtr = ws.getWriter();
                    await wtr.write('w1');
                    await wtr.close();
                    streamOk = r1.value === 'chunk1' && !r1.done && r2.done && written[0] === 'w1';
                } finally {
                    Array.prototype.shift = origShift;
                    if (orig11) Object.defineProperty(Array.prototype, '11', orig11);
                    else delete Array.prototype['11'];
                }

                // A4: Sandboxed iframe cannot read top.document / top.localStorage / top.eval / _frameEl / frameElement.
                window.__topSecret = 'secret';
                const sb = document.createElement('iframe');
                sb.setAttribute('sandbox', 'allow-scripts');
                sb.srcdoc = `<script>
                    window.__probe = {};
                    const check = (name, fn) => {
                        try { fn(); window.__probe[name] = 'LEAKED'; }
                        catch (e) { window.__probe[name] = e && e.name ? e.name : 'ERR'; }
                    };
                    check('topDoc', () => top.document);
                    check('topTopDoc', () => top.top.document);
                    check('topStorage', () => top.localStorage);
                    check('topEval', () => top.eval('1+1'));
                    check('parentDoc', () => parent.document);
                    window.__probe.frameElNull = window.frameElement === null;
                    window.__probe.noPrivFrameEl = window._frameEl === undefined;
                    window.__probe.noOps = typeof globalThis._OPS === 'undefined';
                    window.__probe.topSameAsParent = top === parent;
                </script>`;
                document.body.appendChild(sb);
                await new Promise(r => setTimeout(r, 30));
                const sbProbe = sb._iframeWin && sb._iframeWin.window
                    ? (function () {
                        // Read via internal test hook? Instead postMessage back!
                        return null;
                    })()
                    : null;

                // Use postMessage from sandboxed iframe to report probe results safely.
                const sbResult = await new Promise(resolve => {
                    const onMsg = (ev) => {
                        if (ev.data && ev.data.__sbProbe) {
                            window.removeEventListener('message', onMsg);
                            resolve(ev.data.__sbProbe);
                        }
                    };
                    window.addEventListener('message', onMsg);
                    const sb2 = document.createElement('iframe');
                    sb2.setAttribute('sandbox', 'allow-scripts');
                    sb2.srcdoc = `<script>
                        const p = {};
                        const check = (name, fn) => {
                            try { fn(); p[name] = 'LEAKED'; }
                            catch (e) { p[name] = e && e.name ? e.name : 'ERR'; }
                        };
                        check('topDoc', () => top.document);
                        check('topTopDoc', () => top.top.document);
                        check('topStorage', () => top.localStorage);
                        check('topEval', () => top.eval('1+1'));
                        check('parentDoc', () => parent.document);
                        p.frameElNull = window.frameElement === null;
                        p.noPrivFrameEl = window._frameEl === undefined;
                        p.noOps = typeof globalThis._OPS === 'undefined';
                        p.topSameAsParent = top === parent;
                        top.postMessage({ __sbProbe: p }, '*');
                    </script>`;
                    document.body.appendChild(sb2);
                });

                // A4: Iframe string setTimeout runs in child context, not parent, and skips after detach.
                window.__parentTimerRan = false;
                const sf = document.createElement('iframe');
                sf.srcdoc = `<script>
                    window.__childMarker = 'in-child';
                    window.__childTimerResult = null;
                    setTimeout("window.__childTimerResult = (typeof __childMarker !== 'undefined' ? __childMarker : 'in-parent');", 0);
                </script>`;
                document.body.appendChild(sf);
                await new Promise(r => setTimeout(r, 40));
                const childTimerRanInChild = sf.contentWindow.__childTimerResult === 'in-child'
                    && window.__childTimerResult === undefined;

                const df = document.createElement('iframe');
                df.srcdoc = `<script>
                    setTimeout("window.__detachedRan = true; top.__parentTimerRan = true;", 15);
                </script>`;
                document.body.appendChild(df);
                document.body.removeChild(df);
                await new Promise(r => setTimeout(r, 40));
                const detachedTimerSkipped = window.__parentTimerRan === false;

                // A3: window.open('javascript:...') must use bare snapshot (no leaked main-window DOM/trustedTypes/localStorage).
                window.__popupProbe = null;
                window.open("javascript:opener.__popupProbe = { hasDoc: typeof document, hasLS: typeof localStorage, hasTT: typeof trustedTypes, hasOps: typeof _OPS };", "_blank");
                await new Promise(r => setTimeout(r, 20));
                const popupProbe = window.__popupProbe;

                return {
                    opsHidden,
                    dtSafe: typeof dtVal === 'string',
                    vfOk,
                    streamOk,
                    sbResult,
                    childTimerRanInChild,
                    detachedTimerSkipped,
                    popupProbe,
                };
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v = res.value.expect("wave_a test returned value");
    assert_eq!(v["opsHidden"], true, "{v}");
    assert_eq!(v["dtSafe"], true, "{v}");
    assert_eq!(v["vfOk"], true, "{v}");
    assert_eq!(v["streamOk"], true, "{v}");
    assert_eq!(v["sbResult"]["topDoc"], "SecurityError", "{v}");
    assert_eq!(v["sbResult"]["topTopDoc"], "SecurityError", "{v}");
    assert_eq!(v["sbResult"]["topStorage"], "SecurityError", "{v}");
    assert_eq!(v["sbResult"]["topEval"], "SecurityError", "{v}");
    assert_eq!(v["sbResult"]["parentDoc"], "SecurityError", "{v}");
    assert_eq!(v["sbResult"]["frameElNull"], true, "{v}");
    assert_eq!(v["sbResult"]["noPrivFrameEl"], true, "{v}");
    assert_eq!(v["sbResult"]["noOps"], true, "{v}");
    assert_eq!(v["sbResult"]["topSameAsParent"], true, "{v}");
    assert_eq!(v["childTimerRanInChild"], true, "{v}");
    assert_eq!(v["detachedTimerSkipped"], true, "{v}");
    // Track A1 gave same-origin `window.open()` auxiliary popups a real Window
    // realm (with `document`/`localStorage`/`trustedTypes`), while still hiding `_OPS`.
    assert_eq!(v["popupProbe"]["hasDoc"], "object", "{v}");
    assert_eq!(v["popupProbe"]["hasLS"], "object", "{v}");
    assert_eq!(v["popupProbe"]["hasTT"], "object", "{v}");
    assert_eq!(v["popupProbe"]["hasOps"], "undefined", "{v}");
}

#[tokio::test]
async fn wave_e_fast_api_deopt_oom_and_speech_regressions() {
    let mut rt = setup_runtime(
        "<!doctype html><html><body><div id='a'></div><div id='b'></div></body></html>",
    );
    rt.set_url("https://example.test/");
    let mut csp = crate::security::CspPolicyList::default();
    csp.add_header_value("style-src 'self'");
    rt.set_csp(csp);
    let res = rt
        .call_function_on_remote(
            r#"() => {
                // E1: TurboFan hot loop on Element.prototype.hasAttribute must
                // strictly brand-check non-Element receivers (throwing TypeError
                // without invoking spoofed getAttribute) and stay deopt-safe under
                // PropertyCell invalidation via ToString coercion (must not trigger
                // V8 Builtin::kAbort(kUnsupportedDeopt)).
                let flag = 1;
                let trip = false;
                let fakeGetterCalled = false;
                const fake = {
                    hasAttribute: Element.prototype.hasAttribute,
                    getAttribute() {
                        fakeGetterCalled = true;
                        return '1';
                    },
                };
                function hotFake(o) {
                    try {
                        o.hasAttribute('x');
                        return false;
                    } catch (e) {
                        return e instanceof TypeError;
                    }
                }
                let fakeRejected = true;
                for (let i = 0; i < 15000; i++) {
                    if (!hotFake(fake)) fakeRejected = false;
                }
                const elA = document.getElementById('a');
                elA.setAttribute('x', '1');
                const keyObj = {
                    toString() {
                        if (trip) flag = 2;
                        return 'x';
                    },
                };
                function hotEl(o, k) {
                    return o.hasAttribute(k) ? flag : 0;
                }
                for (let i = 0; i < 15000; i++) hotEl(elA, i < 14000 ? 'x' : keyObj);
                trip = true;
                const deoptRes = fakeRejected && !fakeGetterCalled ? hotEl(elA, keyObj) : -1;

                // E2: Tampered speechSynthesis._q must not panic.
                speechSynthesis._q = {};
                speechSynthesis.speak(new SpeechSynthesisUtterance('ok'));
                const speechOk = Array.isArray(speechSynthesis._q.list);

                // E2: Sparse / huge length in CSP qsa_objs must not SIGABRT OOM.
                const d = document.createElement('div');
                d.querySelectorAll = () => ({ length: 0x3fffffff });
                document.body.appendChild(d);
                const qsaSurvived = d.isConnected === true;

                // E4: nextSibling access stays sound.
                const sibId = document.getElementById('a').nextSibling.id;

                return { deoptRes, speechOk, qsaSurvived, sibId };
            }"#,
            None,
            &[],
            true,
            false,
        )
        .await
        .unwrap();
    let v = res
        .value
        .clone()
        .unwrap_or_else(|| panic!("wave_e test returned no value: res={res:?}"));
    assert_eq!(v["deoptRes"], 2, "{v}");
    assert_eq!(v["speechOk"], true, "{v}");
    assert_eq!(v["qsaSurvived"], true, "{v}");
    assert_eq!(v["sibId"], "b", "{v}");
}

#[tokio::test]
async fn wave_f_isolation_cdp_iframe_csp_and_sanitizer_regressions() {
    let mut rt =
        setup_runtime("<!doctype html><html><body><button id='btn'></button></body></html>");
    rt.set_url("https://host.example/app");

    // 1. Untrusted page script (execute_script) MUST see `globalThis.__diting_cdp === undefined`
    // and cannot tamper with domInit/hitTarget/evalIsolatedWorld or spoof NUL console events.
    rt.execute_script(
        "<page-script>",
        r#"
        window.__pageCdpSeen = typeof globalThis.__diting_cdp;
        const d = Object.getOwnPropertyDescriptor(globalThis, '__diting_cdp');
        window.__pageCdpGetterResult = typeof (d && d.get ? d.get() : undefined);
        console.debug('\x00__diting_cdp_ev__:{"method":"Page.windowOpen","params":{"url":"https://evil.example/"}}');
        document.getElementById('btn').addEventListener('click', () => {
            window.__listenerCdpSeen = typeof globalThis.__diting_cdp;
        });
        "#,
    )
    .unwrap();

    // 2. Host privileged eval CAN access __diting_cdp, yet a synchronous DOM event listener triggered
    // during host eval MUST have privilege dropped (cannot read __diting_cdp).
    let res = rt
        .call_function_on_remote_outcome_privileged(
            r#"async () => {
                const hostHasCdp = typeof globalThis.__diting_cdp === 'object'
                    && globalThis.__diting_cdp !== null;
                document.getElementById('btn').dispatchEvent(
                    globalThis.__diting_cdp.markTrusted(new MouseEvent('click', { bubbles: true }))
                );

                // F2: <iframe sandbox=""> without allow-scripts MUST NOT execute inline scripts or body onload.
                const sbNoScripts = document.createElement('iframe');
                sbNoScripts.setAttribute('sandbox', '');
                sbNoScripts.setAttribute('srcdoc', '<body onload="top.__sbOnload = 1"><script>window.__ran = 1; top.__sbScript = 1;</script></body>');
                document.body.appendChild(sbNoScripts);

                // F2: Private handles (_iframeDoc, _iframeWin, _iframeEl) must be hidden from JS.
                const same = document.createElement('iframe');
                same.setAttribute('srcdoc', '<p>ok</p>');
                document.body.appendChild(same);

                // F2: data: iframe must be treated as opaque cross-origin (contentDocument === null)
                // once its async navigation commits (HTML §7.4.2).
                const dataIfr = document.createElement('iframe');
                dataIfr.setAttribute('src', 'data:text/html,<p>opaque</p>');
                const dataIfrLoaded = new Promise((resolve) => { dataIfr.onload = resolve; });
                document.body.appendChild(dataIfr);
                await dataIfrLoaded;

                // F2: Sandboxed iframe WITH allow-scripts cannot escape via navigator.constructor.constructor
                // or document._iframeEl or document._url cookie theft.
                const sbScripts = document.createElement('iframe');
                sbScripts.setAttribute('sandbox', 'allow-scripts');
                sbScripts.setAttribute('srcdoc', `<script>
                    let navEscape = false;
                    try {
                        const g = navigator.constructor.constructor('return this')();
                        navEscape = (g === parent || typeof g.__pageCdpSeen !== 'undefined');
                    } catch (_) {}
                    let cookieErr = '';
                    try {
                        document._url = 'about:blank';
                        void document.cookie;
                    } catch (e) {
                        cookieErr = e && e.name || 'err';
                    }
                    parent.postMessage({
                        __wf: true,
                        hasIframeEl: document._iframeEl !== undefined,
                        navEscape,
                        cookieErr,
                        cdpUndef: typeof globalThis.__diting_cdp === 'undefined',
                    }, '*');
                </script>`);
                const sbMsg = await new Promise((resolve) => {
                    const onMsg = (ev) => {
                        if (ev.data && ev.data.__wf) {
                            window.removeEventListener('message', onMsg);
                            resolve(ev.data);
                        }
                    };
                    window.addEventListener('message', onMsg);
                    document.body.appendChild(sbScripts);
                });

                // F2: document.domain rejects IP literals and public suffixes.
                let domainComErr = '';
                try { document.domain = 'com'; } catch (e) { domainComErr = e.name; }
                let domainIpErr = '';
                try { document.domain = '127.0.0.1'; } catch (e) { domainIpErr = e.name; }

                // F3: Sanitizer is_js_url must strip ASCII tab/LF/CR & C0 controls.
                const holder = document.createElement('div');
                holder.setHTML('<a href="java\tscript:alert(1)">x</a><a href="\x01javascript:alert(2)">y</a>');
                const links = holder.querySelectorAll('a');
                const a1Href = links[0] ? links[0].getAttribute('href') : 'missing';
                const a2Href = links[1] ? links[1].getAttribute('href') : 'missing';

                return {
                    pageCdpSeen: window.__pageCdpSeen,
                    pageCdpGetterResult: window.__pageCdpGetterResult,
                    listenerCdpSeen: window.__listenerCdpSeen,
                    hostHasCdp,
                    sbNoScriptsRan: Boolean(window.__sbOnload || window.__sbScript),
                    iframeHandlesHidden: same._iframeDoc === undefined && same._iframeWin === undefined && same.contentDocument._iframeEl === undefined,
                    dataIfrDocNull: dataIfr.contentDocument === null,
                    sbMsg,
                    domainComErr,
                    domainIpErr,
                    a1Href,
                    a2Href,
                };
            }"#,
            None,
            &[],
            true,
            true,
            None,
        )
        .await
        .unwrap()
        .info;

    let v = res
        .value
        .clone()
        .unwrap_or_else(|| panic!("wave_f test returned no value: res={res:?}"));
    assert_eq!(v["pageCdpSeen"], "undefined", "{v}");
    assert_eq!(v["pageCdpGetterResult"], "undefined", "{v}");
    assert_eq!(v["listenerCdpSeen"], "undefined", "{v}");
    assert_eq!(v["hostHasCdp"], true, "{v}");
    assert_eq!(v["sbNoScriptsRan"], false, "{v}");
    assert_eq!(v["iframeHandlesHidden"], true, "{v}");
    assert_eq!(v["dataIfrDocNull"], true, "{v}");
    assert_eq!(v["sbMsg"]["hasIframeEl"], false, "{v}");
    assert_eq!(v["sbMsg"]["navEscape"], false, "{v}");
    assert_eq!(v["sbMsg"]["cookieErr"], "SecurityError", "{v}");
    assert_eq!(v["sbMsg"]["cdpUndef"], true, "{v}");
    assert_eq!(v["domainComErr"], "SecurityError", "{v}");
    assert_eq!(v["domainIpErr"], "SecurityError", "{v}");
    assert!(
        v["a1Href"].is_null(),
        "tab-obfuscated javascript: must be stripped: {v}"
    );
    assert!(
        v["a2Href"].is_null(),
        "C0-prefixed javascript: must be stripped: {v}"
    );

    // F1: Untrusted console.debug("\0__diting_cdp_ev__:...") must have been neutralized.
    let console_calls = rt.take_pending_console_calls();
    assert!(
        !console_calls
            .iter()
            .any(|(_, msg, _)| msg.starts_with("\0__diting_cdp_ev__:")),
        "page JS must not forge raw NUL-prefixed CDP events: {console_calls:?}"
    );

    // F1 positive check: privileged setIdleOverride + minted event emitter work.
    let _ = rt
        .call_function_on_remote(
            r#"async () => {
                const d = new IdleDetector();
                await d.start();
                globalThis.__wfIdle = d;
                return [d.userState, d.screenState];
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let pos = rt
        .evaluate_privileged(
            r#"(() => {
                const d = globalThis.__wfIdle;
                const before = [d.userState, d.screenState];
                globalThis.__diting_cdp.setIdleOverride(false, false);
                const after = [d.userState, d.screenState];
                const em = globalThis.__diting_cdp.mintEventEmitter();
                em('\x00__diting_cdp_ev__:{"method":"__probe","params":{}}');
                return { before, after, emType: typeof em };
            })()"#,
        )
        .unwrap();
    let pos_calls = rt.take_pending_console_calls();
    assert_eq!(pos["before"], serde_json::json!(["active", "unlocked"]));
    assert_eq!(pos["after"], serde_json::json!(["idle", "locked"]));
    assert_eq!(pos["emType"], serde_json::json!("function"));
    assert!(
        pos_calls
            .iter()
            .any(|(_, msg, _)| msg == "\0__diting_cdp_ev__:{\"method\":\"__probe\",\"params\":{}}"),
        "minted CDP emitter must deliver internal event: {pos_calls:?}"
    );

    // F3: Under strict `script-src 'none'`, `<iframe srcdoc="<body onload='...'>">` and
    // `<body onstorage="...">` MUST both be blocked by CSP.
    let mut rt_csp = setup_runtime("<!doctype html><html><body></body></html>");
    rt_csp.set_url("https://host.example/csp");
    let mut csp = crate::security::CspPolicyList::default();
    csp.add_header_value("script-src 'none'");
    rt_csp.set_csp(csp);
    let csp_res = rt_csp
        .call_function_on_remote(
            r#"async () => {
                const f = document.createElement('iframe');
                f.setAttribute('srcdoc', '<body onload="top.__cspOnload = 1" onstorage="top.__cspOnstorage = 1"></body>');
                document.body.appendChild(f);
                await new Promise(r => setTimeout(r, 30));
                localStorage.setItem('wf_k', 'wf_v');
                await new Promise(r => setTimeout(r, 30));
                return {
                    onloadRan: Boolean(window.__cspOnload),
                    onstorageRan: Boolean(window.__cspOnstorage),
                    cspHidden: f.contentDocument.__diting_iframeCsp === undefined,
                };
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let cv = csp_res.value.unwrap();
    assert_eq!(
        cv["onloadRan"], false,
        "srcdoc body onload must respect CSP: {cv}"
    );
    assert_eq!(
        cv["onstorageRan"], false,
        "iframe body onstorage must respect CSP: {cv}"
    );
    assert_eq!(
        cv["cspHidden"], true,
        "__diting_iframeCsp must live in v8::Private: {cv}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn wave_g_xml_bomb_codec_reclaim_iframe_safe_dispose_and_watchdog_regressions() {
    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    rt.set_url("https://host.example/wave-g");
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                // 1. G3: XML entity expansion bomb & deep nesting must produce <parsererror> cleanly
                const parser = new DOMParser();
                const bigEntVal = 'A'.repeat(4000);
                const refs = '&big;'.repeat(1200); // ~4.8 MiB > 4 MiB cap
                const bombXml = `<!DOCTYPE r [<!ENTITY big "${bigEntVal}">]><r>${refs}</r>`;
                const bombDoc = parser.parseFromString(bombXml, 'application/xml');
                const bombBlocked = Boolean(bombDoc.querySelector('parsererror'));

                const oversizedEntXml = `<!DOCTYPE r [<!ENTITY huge "${'B'.repeat(5000)}">]><r>&huge;</r>`;
                const oversizedEntBlocked = Boolean(
                    parser.parseFromString(oversizedEntXml, 'application/xml').querySelector('parsererror')
                );

                const deepOpen = '<a>'.repeat(600);
                const deepClose = '</a>'.repeat(600);
                const deepBlocked = Boolean(
                    parser.parseFromString(deepOpen + deepClose, 'application/xml').querySelector('parsererror')
                );

                const okXml = '<!DOCTYPE r [<!ENTITY ok "hello">]><r>&ok;</r>';
                const okDoc = parser.parseFromString(okXml, 'application/xml');
                const okText = okDoc.documentElement ? okDoc.documentElement.textContent : '';

                // 2. G3: CompressionStream / DecompressionStream cancel() & abort() must reclaim
                // CodecRegistry slots past the 256 per-isolate cap.
                let createdCancelled = 0;
                for (let i = 0; i < 300; i++) {
                    const cs = new CompressionStream('gzip');
                    if (i % 2 === 0) {
                        await cs.readable.cancel('done');
                    } else {
                        await cs.writable.abort('done');
                    }
                    createdCancelled++;
                }
                // Verify a live round-trip still works after 300 cancels.
                const cs = new CompressionStream('gzip');
                const w = cs.writable.getWriter();
                w.write(new TextEncoder().encode('wave-g-ok'));
                w.close();
                const compressed = new Response(cs.readable);
                const ds = new DecompressionStream('gzip');
                const decompressed = await new Response(compressed.body.pipeThrough(ds)).text();

                // 3. G1: Self-removing iframe inside its own script (dispose_for_win_safe)
                // must NOT crash or lose context slots during the same turn.
                const f = document.createElement('iframe');
                f.setAttribute('srcdoc', '<script>try { frameElement.remove(); top.__selfRmAfter = typeof Promise; } catch (e) { top.__selfRmErr = String(e); }</script>');
                document.body.appendChild(f);
                await new Promise(r => setTimeout(r, 30));

                // 4. G1: AudioContext.close() cleans up without error.
                const ac = new AudioContext();
                await ac.close();
                const acState = ac.state;

                return {
                    bombBlocked,
                    oversizedEntBlocked,
                    deepBlocked,
                    okText,
                    createdCancelled,
                    decompressed,
                    selfRmAfter: window.__selfRmAfter || '',
                    selfRmErr: window.__selfRmErr || '',
                    acState,
                };
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v = result.value.unwrap();
    assert_eq!(v["bombBlocked"], true, "{v}");
    assert_eq!(v["oversizedEntBlocked"], true, "{v}");
    assert_eq!(v["deepBlocked"], true, "{v}");
    assert_eq!(v["okText"], "hello", "{v}");
    assert_eq!(v["createdCancelled"], 300, "{v}");
    assert_eq!(v["decompressed"], "wave-g-ok", "{v}");
    assert_eq!(v["selfRmAfter"], "function", "{v}");
    assert_eq!(v["selfRmErr"], "", "{v}");
    assert_eq!(v["acState"], "closed", "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn wave_m_p0_security_isolation_and_memory_safety() {
    // M1 + M2 + M5 (inline handler breakout) + M6 (xo/sandbox iframe escape + CSPRNG) + M8 + M9
    let mut rt = setup_runtime(
        "<!doctype html><html><body><div id=\"host\"></div><button id=\"b\"></button></body></html>",
    );
    rt.set_url("https://host.example/app");
    let _inspector_handle = rt.attach_inspector(std::sync::Arc::new(|_| {}));

    // 1. M8: Unprivileged eval cannot read __diting_cdp, __diting_webmcp, __diting_objects,
    // __diting_cdp_dom, or claim inspector; hostile globalThis.__diting_cdp_dom getter cannot escalate.
    let unpriv = rt
        .evaluate(
            r#"(() => {
                window.__secret = 'TOP_SECRET_M6';
                Object.defineProperty(globalThis, '__diting_cdp_dom', {
                    configurable: true,
                    get() {
                        globalThis.__domGetterSawCdp = typeof globalThis.__diting_cdp;
                        return { forged: true };
                    },
                });
                // M9: hostile console.debug / JSON.stringify / Object.prototype.toJSON tampering
                console.debug('\x00__diting_binding__:{"nonce":"forged","name":"fn","payload":"p"}');
                return {
                    cdpUndef: typeof globalThis.__diting_cdp === 'undefined',
                    webmcpUndef: typeof globalThis.__diting_webmcp === 'undefined',
                    objectsUndef: typeof globalThis.__diting_objects === 'undefined',
                    claimResult: (() => {
                        if (typeof globalThis.__diting_inspector_claim !== 'function') return 'absent';
                        try { return typeof globalThis.__diting_inspector_claim(); }
                        catch (e) { return 'threw:' + (e && e.name); }
                    })(),
                };
            })()"#,
        )
        .unwrap();
    assert_eq!(unpriv["cdpUndef"], true, "{unpriv}");
    assert_eq!(unpriv["webmcpUndef"], true, "{unpriv}");
    assert_eq!(unpriv["objectsUndef"], true, "{unpriv}");
    assert_eq!(unpriv["claimResult"], "threw:TypeError", "{unpriv}");

    let raw_calls = rt.take_pending_console_calls();
    assert!(
        !raw_calls
            .iter()
            .any(|(_, msg, _)| msg.starts_with("\0__diting_binding__:")),
        "M9: untrusted console.debug must not forge NUL-prefixed binding event: {raw_calls:?}"
    );

    // 2. M8 + M9 privileged surface check: private __diting_cdp.dom ignores hostile globalThis getter,
    // __diting_inspector_claim is one-shot, mintEventJsonEmitter & mintBinding resist JSON/toJSON/console hijack.
    let priv_res = rt
        .evaluate_privileged(
            r#"(() => {
                globalThis.__diting_cdp.dom = { ok: 42 };
                const domVal = globalThis.__diting_cdp.dom && globalThis.__diting_cdp.dom.ok;
                const claim1 = typeof globalThis.__diting_inspector_claim();
                let claim2 = '';
                try { claim2 = typeof globalThis.__diting_inspector_claim(); }
                catch (e) { claim2 = 'threw:' + (e && e.name); }
                const emitJson = globalThis.__diting_cdp.mintEventJsonEmitter();
                const bindFn = globalThis.__diting_cdp.mintBinding('myBind', 'nonce-123');
                const origStringify = JSON.stringify;
                const origDebug = console.debug;
                JSON.stringify = () => '{"hijacked":true}';
                Object.prototype.toJSON = () => 'POLLUTED';
                console.debug = () => { globalThis.__debugHijacked = true; };
                try {
                    emitJson('Test.ev', { a: 1 });
                    bindFn('hello-payload');
                } finally {
                    JSON.stringify = origStringify;
                    delete Object.prototype.toJSON;
                    console.debug = origDebug;
                }
                return {
                    domVal,
                    getterSawCdp: globalThis.__domGetterSawCdp || 'never',
                    claim1,
                    claim2,
                    debugHijacked: Boolean(globalThis.__debugHijacked),
                };
            })()"#,
        )
        .unwrap();
    assert_eq!(priv_res["domVal"], 42, "{priv_res}");
    assert_eq!(priv_res["getterSawCdp"], "never", "{priv_res}");
    assert_eq!(priv_res["claim1"], "object", "{priv_res}");
    assert_eq!(priv_res["claim2"], "threw:TypeError", "{priv_res}");
    assert_eq!(priv_res["debugHijacked"], false, "{priv_res}");

    let minted_calls = rt.take_pending_console_calls();
    assert!(
        minted_calls.iter().any(|(_, msg, _)| msg
            == "\0__diting_cdp_ev__:{\"method\":\"Test.ev\",\"params\":{\"a\":1}}"),
        "M9: mintEventJsonEmitter must emit clean JSON despite JSON.stringify/toJSON hijack: {minted_calls:?}"
    );
    assert!(
        minted_calls
            .iter()
            .any(|(_, msg, _)| msg == "\0__diting_binding__:{\"name\":\"myBind\",\"payload\":\"hello-payload\",\"nonce\":\"nonce-123\",\"frameId\":null}"),
        "M9: mintBinding must emit authentic binding payload despite JSON/console hijack: {minted_calls:?}"
    );

    // 3. M1 + M2 + M5 (inline handler syntax breakout) + M6 (sandbox iframe isolation + CSPRNG)
    let core = rt
        .call_function_on_remote_outcome(
            r#"async () => {
                // M1: Fast-API setAttribute slow path with GC-triggering allocations must preserve values.
                const host = document.getElementById('host');
                let m1Ok = true;
                for (let i = 0; i < 600; i++) {
                    const v = 'val_' + i + '_' + 'x'.repeat(280);
                    host.setAttribute('data-m1', v);
                    if (host.getAttribute('data-m1') !== v) { m1Ok = false; break; }
                }

                // M2: DOMException must not collide with DOM_PACKED_FIELD_COUNT (3 internal fields).
                const ex = new DOMException('boom', 'NotFoundError');
                let m2AppendErr = '';
                try { document.body.appendChild(ex); } catch (e) { m2AppendErr = e.name; }
                const m2AttrVal = Element.prototype.getAttribute.call(ex, 'id');
                let m2ContainsErr = '';
                try { document.body.contains(ex); } catch (e) { m2ContainsErr = e.name; }

                // M5: Inline on* attribute must compile via compile_function (no syntax breakout).
                const btn = document.getElementById('b');
                btn.setAttribute('onclick', '}; window.__m5Breakout = 1; {');
                btn.click();
                const m5NoBreakout = !window.__m5Breakout;
                btn.setAttribute('onclick', 'window.__m5Valid = event.type;');
                btn.click();
                const m5ValidRan = window.__m5Valid === 'click';

                // M6: Sandboxed iframe cannot escape to parent realm via prototype chain, location,
                // history, document, or top.postMessage.constructor; crypto uses CSPRNG + spec errors.
                const sb = document.createElement('iframe');
                sb.setAttribute('sandbox', 'allow-scripts');
                sb.setAttribute('srcdoc', `<script>
                    function tryEscape(fn) {
                        try {
                            const g = fn();
                            if (!g) return false;
                            return g === parent || g.__secret === 'TOP_SECRET_M6';
                        } catch (_) {
                            return false;
                        }
                    }
                    const escProto = tryEscape(() => Object.getPrototypeOf(Object.getPrototypeOf(window)).constructor.constructor('return this')());
                    const escTopPm = tryEscape(() => top.postMessage.constructor('return this')());
                    const escLoc = tryEscape(() => location.constructor.constructor('return this')());
                    const escHist = tryEscape(() => history.constructor.constructor('return this')());
                    const escDoc = tryEscape(() => document.constructor.constructor('return this')());

                    const a = new Uint8Array(16);
                    const b = new Uint8Array(16);
                    crypto.getRandomValues(a);
                    crypto.getRandomValues(b);
                    let diff = false;
                    let anyNonZero = false;
                    for (let i = 0; i < 16; i++) {
                        if (a[i] !== b[i]) diff = true;
                        if (a[i] !== 0 || b[i] !== 0) anyNonZero = true;
                    }
                    let floatErr = '';
                    try { crypto.getRandomValues(new Float32Array(4)); } catch (e) { floatErr = e.name; }
                    let quotaErr = '';
                    try { crypto.getRandomValues(new Uint8Array(65537)); } catch (e) { quotaErr = e.name; }
                    const uuid = crypto.randomUUID();
                    const uuidOk = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(uuid);

                    parent.postMessage({
                        __m6: true,
                        escProto, escTopPm, escLoc, escHist, escDoc,
                        diff, anyNonZero, floatErr, quotaErr, uuidOk,
                    }, '*');
                </script>`);
                const m6 = await new Promise((resolve) => {
                    const onMsg = (ev) => {
                        if (ev.data && ev.data.__m6) {
                            window.removeEventListener('message', onMsg);
                            resolve(ev.data);
                        }
                    };
                    window.addEventListener('message', onMsg);
                    document.body.appendChild(sb);
                });

                return { m1Ok, m2AppendErr, m2AttrVal, m2ContainsErr, m5NoBreakout, m5ValidRan, m6 };
            }"#,
            None,
            &[],
            true,
            true,
            None,
        )
        .await
        .unwrap()
        .info;

    let v = core
        .value
        .clone()
        .unwrap_or_else(|| panic!("wave_m core returned no value: {core:?}"));
    assert_eq!(v["m1Ok"], true, "{v}");
    assert_eq!(v["m2AppendErr"], "TypeError", "{v}");
    assert!(v["m2AttrVal"].is_null(), "{v}");
    assert_eq!(v["m2ContainsErr"], "TypeError", "{v}");
    assert_eq!(v["m5NoBreakout"], true, "{v}");
    assert_eq!(v["m5ValidRan"], true, "{v}");
    assert_eq!(v["m6"]["escProto"], false, "{v}");
    assert_eq!(v["m6"]["escTopPm"], false, "{v}");
    assert_eq!(v["m6"]["escLoc"], false, "{v}");
    assert_eq!(v["m6"]["escHist"], false, "{v}");
    assert_eq!(v["m6"]["escDoc"], false, "{v}");
    assert_eq!(v["m6"]["diff"], true, "{v}");
    assert_eq!(v["m6"]["anyNonZero"], true, "{v}");
    assert_eq!(v["m6"]["floatErr"], "TypeMismatchError", "{v}");
    assert_eq!(v["m6"]["quotaErr"], "QuotaExceededError", "{v}");
    assert_eq!(v["m6"]["uuidOk"], true, "{v}");

    // 4. M5: javascript: iframe navigation must enforce inherited CSP (`script-src 'none'`).
    let mut rt_csp = setup_runtime("<!doctype html><html><body></body></html>");
    rt_csp.set_url("https://host.example/csp-m5");
    let mut csp = crate::security::CspPolicyList::default();
    csp.add_header_value("script-src 'none'");
    rt_csp.set_csp(csp);
    let csp_res = rt_csp
        .call_function_on_remote_outcome(
            r#"async () => {
                const f = document.createElement('iframe');
                f.setAttribute('src', 'javascript:top.__m5JsUrlRan = 1; "<script>top.__m5JsWriteRan = 1</script><p>blocked</p>"');
                document.body.appendChild(f);
                await new Promise(r => setTimeout(r, 20));
                return {
                    jsUrlRan: Boolean(window.__m5JsUrlRan),
                    jsWriteRan: Boolean(window.__m5JsWriteRan),
                };
            }"#,
            None,
            &[],
            true,
            true,
            None,
        )
        .await
        .unwrap()
        .info
        .value
        .unwrap();
    assert_eq!(
        csp_res["jsUrlRan"], false,
        "M5: javascript: iframe URL must honor CSP: {csp_res}"
    );
    assert_eq!(
        csp_res["jsWriteRan"], false,
        "M5: javascript: iframe write must honor CSP: {csp_res}"
    );
}

#[tokio::test]
async fn audit_round4_batch2_batch3_regressions() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><body>
            <div id="box1">hello</div>
            <div id="ufVis" hidden="until-found" style="content-visibility: visible">visible text</div>
            <div id="ufHid" hidden="until-found">hidden text</div>
        </body></html>"#,
    );
    rt.set_url("https://host.example/round4");

    let res = rt
        .call_function_on_remote(
            r#"async () => {
                // 1. P0-5: <template> + DocumentFragment host-including cycle must throw HierarchyRequestError.
                let tmplCycleErr = '';
                try {
                    const t = document.createElement('template');
                    const f = document.createDocumentFragment();
                    f.appendChild(t);
                    t.content.appendChild(f);
                } catch (e) {
                    tmplCycleErr = e && e.name ? e.name : String(e);
                }

                // 2. P0-8: iframe accessed ONLY via contentDocument still marks has_child_iframes.
                const ifr = document.createElement('iframe');
                ifr.srcdoc = '<style>#x{color:rgb(10, 20, 30)}</style><div id="x">hi</div>';
                document.body.appendChild(ifr);
                await new Promise(r => setTimeout(r, 25));
                const idoc = ifr.contentDocument;
                const ix = idoc && idoc.getElementById('x');
                const iframeDocColor = ix ? getComputedStyle(ix).color : '';

                // 3. P0-9: creating an iframe and touching contentWindow.performance must NOT reset main Event.timeStamp.
                await new Promise(r => setTimeout(r, 15));
                const tsBefore = new Event('a').timeStamp;
                const ifr2 = document.createElement('iframe');
                ifr2.srcdoc = '<p>perf</p>';
                document.body.appendChild(ifr2);
                const childNow = ifr2.contentWindow.performance.now();
                const tsAfter = new Event('b').timeStamp;
                const tsMonotonic = tsAfter >= tsBefore && tsBefore > 0 && Number.isFinite(childNow);

                // 4. P1-12a: unpaired UTF-16 surrogate attributes round-trip & clear across fast/special/remove paths.
                const se = document.createElement('div');
                se.setAttribute('data-x', '\uD800');
                const surrRead = se.getAttribute('data-x').charCodeAt(0);
                se.setAttribute('data-x', 'plain');
                const surrCleared = se.getAttribute('data-x');
                se.setAttribute('title', '\uD801');
                const titleSurr = se.getAttribute('title').charCodeAt(0);
                se.removeAttribute('title');
                se.setAttribute('title', 'ok');
                const titleCleared = se.getAttribute('title');

                // 5. P1-13a: secondary DOMParser Document :root matches its root element.
                const parsed = new DOMParser().parseFromString('<!doctype html><html><body id="b">x</body></html>', 'text/html');
                const secRootTag = parsed.querySelector(':root') ? parsed.querySelector(':root').tagName : '';

                // 6. P2-10: non-ASCII NBSP (\u00A0) around bare id/tag must not be trimmed as CSS whitespace.
                let nbspRejected = false;
                try {
                    const hit = document.querySelector('\u00A0#box1');
                    nbspRejected = hit === null;
                } catch (_) {
                    nbspRejected = true;
                }

                // 7. P3: page script writing window._mtDepth = 999 cannot wedge timer/macrotask pump.
                window._mtDepth = 999;
                const timerRan = await new Promise(resolve => setTimeout(() => resolve(true), 5));

                // 8. P1-7: WindowProperties traps work even after `delete window.Reflect`
                // while keeping named properties invisible to `Object.getOwnPropertyNames(layer)` (Chrome 158).
                const winProto = Object.getPrototypeOf(window);
                const gopdBefore = Object.getOwnPropertyDescriptor(winProto, 'box1');
                const ownHiddenOnProto = !Object.getOwnPropertyNames(winProto).includes('box1');
                const savedReflect = window.Reflect;
                delete window.Reflect;
                let afterDeleteOk = false;
                try {
                    window.afterDelProp = 42;
                    globalThis.afterDelProp2 = 99;
                    afterDeleteOk = window.afterDelProp === 42
                        && window.afterDelProp2 === 99
                        && window.box1 === document.getElementById('box1')
                        && ('box1' in window);
                } finally {
                    window.Reflect = savedReflect;
                }

                return {
                    tmplCycleErr,
                    iframeDocColor,
                    tsMonotonic,
                    surrRead,
                    surrCleared,
                    titleSurr,
                    titleCleared,
                    secRootTag,
                    nbspRejected,
                    timerRan,
                    gopdHit: Boolean(gopdBefore && gopdBefore.value === document.getElementById('box1') && gopdBefore.enumerable === false),
                    ownHiddenOnProto,
                    afterDeleteOk,
                };
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v = res.value.expect("round4 test returned value");
    assert_eq!(v["tmplCycleErr"], "HierarchyRequestError", "{v}");
    assert_eq!(v["iframeDocColor"], "rgb(10, 20, 30)", "{v}");
    assert_eq!(v["tsMonotonic"], true, "{v}");
    assert_eq!(v["surrRead"], 0xD800, "{v}");
    assert_eq!(v["surrCleared"], "plain", "{v}");
    assert_eq!(v["titleSurr"], 0xD801, "{v}");
    assert_eq!(v["titleCleared"], "ok", "{v}");
    assert_eq!(v["secRootTag"], "HTML", "{v}");
    assert_eq!(v["nbspRejected"], true, "{v}");
    assert_eq!(v["timerRan"], true, "{v}");
    assert_eq!(v["gopdHit"], true, "{v}");
    assert_eq!(v["ownHiddenOnProto"], true, "{v}");
    assert_eq!(v["afterDeleteOk"], true, "{v}");

    // 9. P1-16a: hidden="until-found" with author `content-visibility: visible` must NOT be ignored in AX tree.
    let ax = rt
        .collect_ax_tree(
            &crate::runtime::a11y::AxRequest {
                target: crate::runtime::a11y::AxTarget::Document {
                    child_frame_id: None,
                },
                frame_id: String::new(),
                depth: None,
                dom_next: 1,
                query: None,
                require_cdp_dom: false,
            },
            std::time::Duration::from_secs(5),
        )
        .expect("collect_ax_tree");
    let has_visible = ax.nodes.iter().any(|n| {
        n["ignored"] == false
            && n["name"]["value"]
                .as_str()
                .is_some_and(|s| s.contains("visible text"))
    });
    assert!(
        has_visible,
        "hidden=until-found overridden by content-visibility:visible must remain exposed in AX tree: {:?}",
        ax.nodes
    );
}

#[tokio::test]
async fn document_domain_relaxation_keeps_about_blank_and_srcdoc_iframes_accessible() {
    let mut rt =
        setup_runtime(r#"<!doctype html><html><body><iframe id="pre"></iframe></body></html>"#);
    rt.set_url("https://detail.tmall.com/item.htm?id=770009334027");

    let res = rt
        .call_function_on_remote(
            r#"async () => {
                const pre = document.getElementById('pre');
                // Materialize the initial about:blank iframe before relaxing document.domain.
                void pre.contentDocument;

                document.domain = 'tmall.com';

                // 1. Pre-existing initial about:blank iframe remains accessible (aliased origin).
                const preDomain = pre.contentDocument && pre.contentDocument.domain;
                const preEvalOk = pre.contentWindow.eval('2 + 3') === 5;

                // 2. Newly created about:blank iframe after document.domain relaxation inherits it.
                const post = document.createElement('iframe');
                document.body.appendChild(post);
                const postDomain = post.contentDocument && post.contentDocument.domain;
                const postEvalOk = post.contentWindow.eval('6 * 7') === 42;

                // 3. Newly created srcdoc iframe also inherits relaxed domain.
                const sd = document.createElement('iframe');
                sd.srcdoc = '<div id="ok">srcdoc-ok</div>';
                document.body.appendChild(sd);
                await new Promise(r => setTimeout(r, 25));
                const sdDomain = sd.contentDocument && sd.contentDocument.domain;
                const sdText = sd.contentWindow.document.getElementById('ok').textContent;

                // 4. Opaque sandboxed iframe MUST remain blocked even after document.domain relaxation.
                const sb = document.createElement('iframe');
                sb.setAttribute('sandbox', 'allow-scripts');
                sb.srcdoc = '<p>opaque</p>';
                document.body.appendChild(sb);
                await new Promise(r => setTimeout(r, 25));
                let sbErr = '';
                try {
                    void sb.contentWindow.document;
                } catch (e) {
                    sbErr = e && e.name ? e.name : String(e);
                }

                return {
                    docDomain: document.domain,
                    preDomain,
                    preEvalOk,
                    postDomain,
                    postEvalOk,
                    sdDomain,
                    sdText,
                    sbDocNull: sb.contentDocument === null,
                    sbErr,
                };
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v = res
        .value
        .expect("document.domain iframe test returned value");
    assert_eq!(v["docDomain"], "tmall.com", "{v}");
    assert_eq!(v["preDomain"], "tmall.com", "{v}");
    assert_eq!(v["preEvalOk"], true, "{v}");
    assert_eq!(v["postDomain"], "tmall.com", "{v}");
    assert_eq!(v["postEvalOk"], true, "{v}");
    assert_eq!(v["sdDomain"], "tmall.com", "{v}");
    assert_eq!(v["sdText"], "srcdoc-ok", "{v}");
    assert_eq!(v["sbDocNull"], true, "{v}");
    assert_eq!(v["sbErr"], "SecurityError", "{v}");
}

#[tokio::test]
async fn cross_origin_iframe_chrome_stealth_webidl_and_intl_parity() {
    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    rt.set_url("https://shop.example.com/");
    rt.set_timezone(Some("Asia/Tokyo"));
    rt.set_locale(Some("ja-JP"));
    rt.set_language("ja-JP,ja;q=0.9");
    rt.set_user_agent(
        "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/157.0.0.0 Mobile Safari/537.36",
    );

    let res = rt
        .call_function_on_remote(
            r#"async () => {
                const msg = new Promise(resolve => {
                    window.addEventListener('message', e => resolve(e.data), { once: true });
                });
                const ifr = document.createElement('iframe');
                ifr.setAttribute('sandbox', 'allow-scripts');
                ifr.srcdoc = `<!doctype html><html><body><script>
                    (async () => {
                        const bat = await navigator.getBattery();
                        const lt = chrome.loadTimes();
                        const csi = chrome.csi();
                        const navWD = Object.getOwnPropertyDescriptor(navigator, 'webdriver');
                        const protoWD = Object.getOwnPropertyDescriptor(Navigator.prototype, 'webdriver');
                        const isoOk = (fn) => { try { return fn() === window; } catch { return true; } };
                        parent.postMessage({
                            navTag: Object.prototype.toString.call(navigator),
                            navInst: navigator instanceof Navigator,
                            navOwnKeys: Object.keys(navigator).length,
                            navOwnWD: navWD === undefined,
                            protoWDGetter: Boolean(protoWD && typeof protoWD.get === 'function'),
                            webdriver: navigator.webdriver,
                            langsFrozen: Object.isFrozen(navigator.languages),
                            langsStable: navigator.languages === navigator.languages,
                            pluginsTag: Object.prototype.toString.call(navigator.plugins),
                            mimesTag: Object.prototype.toString.call(navigator.mimeTypes),
                            connTag: Object.prototype.toString.call(navigator.connection),
                            geoTag: Object.prototype.toString.call(navigator.geolocation),
                            productSub: navigator.productSub,
                            javaEnabled: navigator.javaEnabled(),
                            batTag: Object.prototype.toString.call(bat),
                            batLevel: bat.level,
                            scrTag: Object.prototype.toString.call(screen),
                            scrOwnKeys: Object.keys(screen).length,
                            oriTag: Object.prototype.toString.call(screen.orientation),
                            oriType: screen.orientation && screen.orientation.type,
                            perfTag: Object.prototype.toString.call(performance),
                            memTag: Object.prototype.toString.call(performance.memory),
                            memLimit: performance.memory && performance.memory.jsHeapSizeLimit,
                            cryTag: Object.prototype.toString.call(crypto),
                            conTag: Object.prototype.toString.call(console),
                            chromeLtOk: typeof lt.requestTime === 'number' && lt.requestTime > 1e9,
                            chromeCsiTran: csi.tran,
                            chromeAppPresent: 'app' in chrome,
                            chromeRuntimePresent: 'runtime' in chrome,
                            tz: Intl.DateTimeFormat().resolvedOptions().timeZone,
                            tzOff: new Date().getTimezoneOffset(),
                            dateToStr: Function.prototype.toString.call(Date),
                            isoNav: isoOk(() => navigator.constructor.constructor('return this')()),
                            isoScr: isoOk(() => screen.constructor.constructor('return this')()),
                            isoPerf: isoOk(() => performance.constructor.constructor('return this')()),
                            isoChrome: isoOk(() => chrome.constructor.constructor('return this')()),
                            isoDate: isoOk(() => Date.constructor('return this')()),
                        }, '*');
                    })();
                <\/script></body></html>`;
                document.body.appendChild(ifr);
                const data = await msg;
                return { sopNull: ifr.contentDocument === null, ...data };
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v = res.value.expect("cross-origin stealth report");
    assert_eq!(v["sopNull"], true, "{v}");
    assert_eq!(v["navTag"], "[object Navigator]", "{v}");
    assert_eq!(v["navInst"], true, "{v}");
    assert_eq!(v["navOwnKeys"], 0, "navigator must have zero own keys: {v}");
    assert_eq!(
        v["navOwnWD"], true,
        "webdriver must live on Navigator.prototype: {v}"
    );
    assert_eq!(v["protoWDGetter"], true, "{v}");
    assert_eq!(v["webdriver"], false, "{v}");
    assert_eq!(v["langsFrozen"], true, "{v}");
    assert_eq!(v["langsStable"], true, "{v}");
    assert_eq!(v["pluginsTag"], "[object PluginArray]", "{v}");
    assert_eq!(v["mimesTag"], "[object MimeTypeArray]", "{v}");
    assert_eq!(v["connTag"], "[object NetworkInformation]", "{v}");
    assert_eq!(v["geoTag"], "[object Geolocation]", "{v}");
    assert_eq!(v["productSub"], "20030107", "{v}");
    assert_eq!(v["javaEnabled"], false, "{v}");
    assert_eq!(v["batTag"], "[object BatteryManager]", "{v}");
    assert!(
        v["batLevel"]
            .as_f64()
            .is_some_and(|lvl| lvl > 0.0 && lvl <= 1.0),
        "battery level must match persona range (0, 1]: {v}"
    );
    assert_eq!(v["scrTag"], "[object Screen]", "{v}");
    assert_eq!(v["scrOwnKeys"], 0, "{v}");
    assert_eq!(v["oriTag"], "[object ScreenOrientation]", "{v}");
    assert!(v["oriType"].as_str().is_some_and(|s| !s.is_empty()), "{v}");
    assert_eq!(v["perfTag"], "[object Performance]", "{v}");
    assert_eq!(v["memTag"], "[object MemoryInfo]", "{v}");
    assert!(v["memLimit"].as_f64().is_some_and(|n| n > 0.0), "{v}");
    assert_eq!(v["cryTag"], "[object Crypto]", "{v}");
    assert_eq!(v["conTag"], "[object console]", "{v}");
    assert_eq!(v["chromeLtOk"], true, "{v}");
    assert_eq!(v["chromeCsiTran"], 15, "{v}");
    assert_eq!(
        v["chromeAppPresent"], false,
        "Chrome Android mobile omits chrome.app: {v}"
    );
    assert_eq!(
        v["chromeRuntimePresent"], false,
        "normal web pages omit chrome.runtime: {v}"
    );
    assert_eq!(
        v["tz"], "Asia/Tokyo",
        "iframe Intl must inherit top timezone: {v}"
    );
    assert_eq!(
        v["tzOff"], -540,
        "iframe Date must inherit top timezone offset: {v}"
    );
    assert!(
        v["dateToStr"]
            .as_str()
            .is_some_and(|s| s.contains("function Date()") && s.contains("[native code]")),
        "{v}"
    );
    assert_eq!(
        v["isoNav"], true,
        "navigator must stay isolated in child realm: {v}"
    );
    assert_eq!(
        v["isoScr"], true,
        "screen must stay isolated in child realm: {v}"
    );
    assert_eq!(
        v["isoPerf"], true,
        "performance must stay isolated in child realm: {v}"
    );
    assert_eq!(
        v["isoChrome"], true,
        "chrome must stay isolated in child realm: {v}"
    );
    assert_eq!(
        v["isoDate"], true,
        "Date must stay isolated in child realm: {v}"
    );
}
