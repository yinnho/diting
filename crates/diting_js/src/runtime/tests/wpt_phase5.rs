//! Regression tests for WPT Tier-A Phase 5 (Batches 5A-5D):
//! `console`, `user-timing`, `performance-timeline`, `IndexedDB`, `WebCryptoAPI`,
//! `domparsing`, and `workers`.

use super::common::setup_runtime;

#[tokio::test(flavor = "current_thread")]
async fn phase5a_console_user_timing_and_perf_timeline() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let res = rt
        .call_function_on_remote(
            r#"async () => {
                const out = {};
                out.consoleProto = Object.prototype.toString.call(console) === '[object console]'
                    && Object.getPrototypeOf(Object.getPrototypeOf(console)) === Object.prototype
                    && console.assert.length === 0;
                out.supported = Array.isArray(PerformanceObserver.supportedEntryTypes)
                    && PerformanceObserver.supportedEntryTypes.includes('mark')
                    && PerformanceObserver.supportedEntryTypes.includes('measure');
                const m1 = performance.mark('p5a-start', { detail: { ok: 1 } });
                const m2 = performance.mark('p5a-end');
                const meas = performance.measure('p5a-span', 'p5a-start', 'p5a-end');
                out.markDetail = m1.detail && m1.detail.ok;
                out.measType = meas.entryType;
                out.measNonNeg = meas.duration >= 0;
                let markResErr = null;
                try {
                    performance.mark('secureConnectionStart');
                } catch (e) {
                    markResErr = e.name;
                }
                out.markReservedErr = markResErr;
                const secMeas = performance.measure('sec-span', 'secureConnectionStart', 'p5a-end');
                out.secMeasType = secMeas.entryType;
                let badOptType = false;
                try {
                    new PerformanceObserver(() => {}).observe({ type: 'mark', entryTypes: ['mark'] });
                } catch (e) {
                    badOptType = e instanceof TypeError;
                }
                out.observeMutualExclusion = badOptType;
                return JSON.stringify(out);
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(res.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["consoleProto"], true);
    assert_eq!(v["supported"], true);
    assert_eq!(v["markDetail"], 1);
    assert_eq!(v["measType"], "measure");
    assert_eq!(v["measNonNeg"], true);
    assert_eq!(v["markReservedErr"], "SyntaxError");
    assert_eq!(v["secMeasType"], "measure");
    assert_eq!(v["observeMutualExclusion"], true);
}

#[tokio::test(flavor = "current_thread")]
async fn phase5b_indexeddb_spec_edge_cases() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let res = rt
        .call_function_on_remote(
            r#"async () => {
                const out = {};
                out.vceProtoNonWritable =
                    Object.getOwnPropertyDescriptor(IDBVersionChangeEvent, 'prototype').writable === false;

                // Detached ArrayBuffer must be rejected by indexedDB.cmp.
                const ab = new ArrayBuffer(4);
                structuredClone(ab, { transfer: [ab] });
                let detachedErr = null;
                try { indexedDB.cmp(ab, 1); } catch (e) { detachedErr = e.name; }
                out.detachedErr = detachedErr;

                // Throwing getter inside array key propagates verbatim.
                const badArr = [];
                Object.defineProperty(badArr, 0, { get() { throw new RangeError('boom'); } });
                let getterErr = null;
                try { indexedDB.cmp(badArr, 1); } catch (e) { getterErr = e.name + ':' + e.message; }
                out.getterErr = getterErr;

                // Unique-index ConstraintError must roll back autoIncrement sequence,
                // and Object.prototype setters must not intercept key injection.
                let protoHit = false;
                Object.defineProperty(Object.prototype, 'id', {
                    configurable: true,
                    set() { protoHit = true; },
                });
                try {
                    const db = await new Promise((resolve, reject) => {
                        const req = indexedDB.open('p5b-db-' + Math.random(), 1);
                        req.onupgradeneeded = () => {
                            const s = req.result.createObjectStore('s', { keyPath: 'id', autoIncrement: true });
                            s.createIndex('u', 'u', { unique: true });
                        };
                        req.onsuccess = () => resolve(req.result);
                        req.onerror = () => reject(req.error);
                    });
                    const tx = db.transaction('s', 'readwrite');
                    const store = tx.objectStore('s');
                    const k1 = await new Promise((res, rej) => {
                        const r = store.add({ u: 'dup' });
                        r.onsuccess = () => res(r.result);
                        r.onerror = () => rej(r.error);
                    });
                    const dupErr = await new Promise((res) => {
                        const r = store.add({ u: 'dup' });
                        r.onsuccess = () => res('ok');
                        r.onerror = (ev) => { ev.preventDefault(); res(r.error.name); };
                    });
                    const k2 = await new Promise((res, rej) => {
                        const r = store.add({ u: 'ok2' });
                        r.onsuccess = () => res(r.result);
                        r.onerror = () => rej(r.error);
                    });
                    out.k1 = k1;
                    out.dupErr = dupErr;
                    out.k2 = k2;
                    out.protoHit = protoHit;
                    db.close();
                } finally {
                    delete Object.prototype.id;
                }
                return JSON.stringify(out);
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(res.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["vceProtoNonWritable"], true);
    assert_eq!(v["detachedErr"], "DataError");
    assert_eq!(v["getterErr"], "RangeError:boom");
    assert_eq!(v["k1"], 1);
    assert_eq!(v["dupErr"], "ConstraintError");
    assert_eq!(v["k2"], 2);
    assert_eq!(v["protoHit"], false);
}

#[tokio::test(flavor = "current_thread")]
async fn phase5c_webcrypto_sab_detached_aliases_and_supports() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let res = rt
        .call_function_on_remote(
            r#"async () => {
                const out = {};
                out.cryptoProtoNonWritable =
                    Object.getOwnPropertyDescriptor(Crypto, 'prototype').writable === false;

                // Brand & arity checks on Crypto.prototype.getRandomValues.
                let grvArity = false;
                try { crypto.getRandomValues(); } catch (e) { grvArity = e instanceof TypeError; }
                let grvBrand = false;
                try { Crypto.prototype.getRandomValues.call({}, new Uint8Array(4)); } catch (e) { grvBrand = e instanceof TypeError; }
                out.grvArity = grvArity;
                out.grvBrand = grvBrand;

                // Detached ArrayBuffer behaves as 0-byte input in digest().
                const ab = new ArrayBuffer(8);
                structuredClone(ab, { transfer: [ab] });
                const hDetached = new Uint8Array(await crypto.subtle.digest('SHA-256', ab));
                const hEmpty = new Uint8Array(await crypto.subtle.digest('SHA-256', new Uint8Array(0)));
                out.detachedMatchesEmpty = hDetached.length === 32
                    && hDetached.every((b, i) => b === hEmpty[i]);

                // SharedArrayBuffer must reject with TypeError.
                let sabRejected = false;
                if (typeof SharedArrayBuffer === 'function') {
                    const sab = new SharedArrayBuffer(8);
                    try {
                        await crypto.subtle.digest('SHA-256', sab);
                    } catch (e) {
                        sabRejected = e instanceof TypeError;
                    }
                } else {
                    sabRejected = true;
                }
                out.sabRejected = sabRejected;

                // raw-secret & raw-public format aliases.
                const rawKey = new Uint8Array(16).fill(7);
                const aesKey = await crypto.subtle.importKey('raw-secret', rawKey, 'AES-GCM', true, ['encrypt']);
                const expSecret = new Uint8Array(await crypto.subtle.exportKey('raw-secret', aesKey));
                out.rawSecretRoundTrip = expSecret.length === 16 && expSecret[0] === 7;

                const ecPair = await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, true, ['sign', 'verify']);
                const expPub = new Uint8Array(await crypto.subtle.exportKey('raw-public', ecPair.publicKey));
                const impPub = await crypto.subtle.importKey('raw-public', expPub, { name: 'ECDSA', namedCurve: 'P-256' }, true, ['verify']);
                out.rawPublicRoundTrip = impPub.type === 'public';

                // SubtleCrypto.supports checks.
                out.supportsGood = SubtleCrypto.supports('digest', 'SHA-256');
                out.supportsBadHmacLen = SubtleCrypto.supports('importKey', { name: 'HMAC', hash: 'SHA-256', length: 0 });
                out.supportsBadRsaExp = SubtleCrypto.supports('generateKey', {
                    name: 'RSASSA-PKCS1-v1_5',
                    modulusLength: 2048,
                    publicExponent: new Uint8Array([2]),
                    hash: 'SHA-256',
                });
                return JSON.stringify(out);
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(res.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["cryptoProtoNonWritable"], true);
    assert_eq!(v["grvArity"], true);
    assert_eq!(v["grvBrand"], true);
    assert_eq!(v["detachedMatchesEmpty"], true);
    assert_eq!(v["sabRejected"], true);
    assert_eq!(v["rawSecretRoundTrip"], true);
    assert_eq!(v["rawPublicRoundTrip"], true);
    assert_eq!(v["supportsGood"], true);
    assert_eq!(v["supportsBadHmacLen"], false);
    assert_eq!(v["supportsBadRsaExp"], false);
}

#[tokio::test(flavor = "current_thread")]
async fn phase5d_domparsing_url_xml_quirks_stylesheets_and_html_mutation() {
    let mut rt = setup_runtime("<!DOCTYPE html><html><body><div id='host'></div></body></html>");
    let res = rt
        .call_function_on_remote(
            r#"async () => {
                const out = {};
                const dp = new DOMParser();

                // URL & compatMode & styleSheets.
                const hQuirks = dp.parseFromString('<style>.a{color:red}</style><p>hi</p>', 'text/html');
                const hStrict = dp.parseFromString('<!DOCTYPE html><p>hi</p>', 'text/html');
                out.urlMatches = hQuirks.URL === document.URL && hQuirks.documentURI === document.URL && hQuirks.baseURI === document.URL;
                out.compatQuirks = hQuirks.compatMode;
                out.compatStrict = hStrict.compatMode;
                out.sheetCount = hQuirks.styleSheets.length;
                out.sheetIsCss = hQuirks.styleSheets[0] instanceof CSSStyleSheet;
                out.sheetRuleCount = hQuirks.styleSheets[0].cssRules.length;

                // XMLDocument false, strict parsererror root, entities, doctype internal subset, rootElement.
                const xOk = dp.parseFromString('<foo/>', 'text/xml');
                out.xmlNotXmlDoc = (xOk instanceof Document) && !(xOk instanceof XMLDocument);

                const xBadEnt = dp.parseFromString('<foo>&times;</foo>', 'text/xml');
                out.badEntRoot = xBadEnt.documentElement.localName;
                out.badEntNs = xBadEnt.documentElement.namespaceURI;

                const xBadNs = dp.parseFromString('<span x:test="1">a</span>', 'application/xhtml+xml');
                out.badNsRoot = xBadNs.documentElement.localName;

                const xBadDt = dp.parseFromString('<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN"><html/>', 'application/xhtml+xml');
                out.badDtRoot = xBadDt.documentElement.localName;

                const xSub = dp.parseFromString('<!DOCTYPE foo [ <!ENTITY x "y"> ]><foo>&x;</foo>', 'text/xml');
                out.subDtName = xSub.doctype && xSub.doctype.name;
                out.subText = xSub.documentElement.textContent;

                const svgDoc = dp.parseFromString('<svg xmlns="http://www.w3.org/2000/svg"><script>window.__p5dRan=1;</script></svg>', 'text/xml');
                out.svgRootEl = svgDoc.rootElement === svgDoc.documentElement;
                window.__p5dRan = 0;
                document.body.appendChild(document.importNode(svgDoc.rootElement, true));
                out.xmlScriptInert = window.__p5dRan === 0;

                // innerHTML / outerHTML / insertAdjacentHTML / style attribute.
                const el = document.createElement('div');
                el.innerHTML = undefined;
                out.innerUndef = el.innerHTML;

                const h = document.createElement('html');
                h.innerHTML = '<head></head><body></body>';
                h.innerHTML = '';
                out.emptyHtmlHasBody = h.getElementsByTagName('body').length === 1;

                let iaNullErr = null;
                try { document.createElement('span').insertAdjacentHTML('beforebegin', 'x'); } catch (e) { iaNullErr = e.name; }
                let ohDocErr = null;
                try { document.documentElement.outerHTML = '<html></html>'; } catch (e) { ohDocErr = e.name; }
                out.iaNullErr = iaNullErr;
                out.ohDocErr = ohDocErr;

                const box = document.createElement('div');
                const child = document.createElement('span');
                box.appendChild(child);
                child.outerHTML = null;
                out.outerNull = box.innerHTML;

                const stEl = document.createElement('div');
                stEl.setAttribute('style', 'color:: invalid');
                out.badStyleCssText = stEl.style.cssText;

                // createDocument / createHTMLDocument domain inheritance.
                out.cdDomainMatch = document.implementation.createDocument(null, '').domain === document.domain;
                out.chdDomainMatch = document.implementation.createHTMLDocument('').domain === document.domain;
                return JSON.stringify(out);
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(res.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["urlMatches"], true);
    assert_eq!(v["compatQuirks"], "BackCompat");
    assert_eq!(v["compatStrict"], "CSS1Compat");
    assert_eq!(v["sheetCount"], 1);
    assert_eq!(v["sheetIsCss"], true);
    assert_eq!(v["sheetRuleCount"], 1);
    assert_eq!(v["xmlNotXmlDoc"], true);
    assert_eq!(v["badEntRoot"], "parsererror");
    assert_eq!(
        v["badEntNs"],
        "http://www.mozilla.org/newlayout/xml/parsererror.xml"
    );
    assert_eq!(v["badNsRoot"], "parsererror");
    assert_eq!(v["badDtRoot"], "parsererror");
    assert_eq!(v["subDtName"], "foo");
    assert_eq!(v["subText"], "y");
    assert_eq!(v["svgRootEl"], true);
    assert_eq!(v["xmlScriptInert"], true);
    assert_eq!(v["innerUndef"], "undefined");
    assert_eq!(v["emptyHtmlHasBody"], true);
    assert_eq!(v["iaNullErr"], "NoModificationAllowedError");
    assert_eq!(v["ohDocErr"], "NoModificationAllowedError");
    assert_eq!(v["outerNull"], "");
    assert_eq!(v["badStyleCssText"], "");
    assert_eq!(v["cdDomainMatch"], true);
    assert_eq!(v["chdDomainMatch"], true);
}

#[tokio::test(flavor = "current_thread")]
async fn phase5d_worker_surface_crypto_event_perf_and_uadata() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://example.com/test");
    let res = rt
        .call_function_on_remote(
            r#"async () => {
                const code = `
                    (async () => {
                        const d = Object.getOwnPropertyDescriptor(WorkerGlobalScope.prototype, 'crypto');
                        let badGet = false;
                        try { d.get.call({}); } catch (e) { badGet = e instanceof TypeError; }
                        const he = navigator.userAgentData
                            ? await navigator.userAgentData.getHighEntropyValues(['formFactors'])
                            : null;
                        postMessage({
                            cryptoOnProto: !!(d && typeof d.get === 'function'),
                            cryptoNotOwn: !Object.prototype.hasOwnProperty.call(self, 'crypto'),
                            cryptoIsCrypto: self.crypto instanceof Crypto,
                            cryptoBrandErr: badGet,
                            noEventProp: !('event' in self),
                            noPerfTiming: performance.timing === undefined,
                            noPerfNav: performance.navigation === undefined,
                            navEntriesLen: performance.getEntriesByType('navigation').length,
                            formFactors: he && he.formFactors ? he.formFactors.join(',') : '',
                        });
                    })();
                `;
                const url = URL.createObjectURL(new Blob([code], { type: 'text/javascript' }));
                const w = new Worker(url);
                const data = await new Promise((resolve, reject) => {
                    w.onmessage = (e) => resolve(e.data);
                    w.onerror = (e) => reject(e.message || 'worker error');
                });
                w.terminate();
                URL.revokeObjectURL(url);
                return JSON.stringify(data);
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(res.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["cryptoOnProto"], true);
    assert_eq!(v["cryptoNotOwn"], true);
    assert_eq!(v["cryptoIsCrypto"], true);
    assert_eq!(v["cryptoBrandErr"], true);
    assert_eq!(v["noEventProp"], true);
    assert_eq!(v["noPerfTiming"], true);
    assert_eq!(v["noPerfNav"], true);
    assert_eq!(v["navEntriesLen"], 0);
    assert_eq!(v["formFactors"], "Desktop");
}
