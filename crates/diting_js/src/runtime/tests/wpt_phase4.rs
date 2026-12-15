//! Phase 4 official upstream WPT regression coverage:
//! `encoding`, `urlpattern`, `url`, `domxpath`, `webmessaging`, and `streams`.

use super::common::setup_runtime;

#[tokio::test(flavor = "current_thread")]
async fn phase4_urlpattern_url_and_xpath_regressions() {
    let mut rt = setup_runtime(
        "<!doctype html><html><body><div id='host'></div><p id='dup'>a</p><p id='dup'>b</p></body></html>",
    );
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                // 1. URLPattern: tab/newline stripping, invalid colon host, invalid (?R), optional wildcard
                const pTab = new URLPattern({ hostname: 'ex\tample\n.com', port: '8\r080' });
                let badHostThrew = false;
                try { new URLPattern({ hostname: 'example.com:80' }); } catch (e) { badHostThrew = e instanceof TypeError; }
                let badRegexThrew = false;
                try { new URLPattern({ pathname: '/((?R))' }); } catch (e) { badRegexThrew = e instanceof TypeError; }
                const pOpt = new URLPattern({ pathname: '/{*}?' });
                const mOpt = pOpt.exec('https://example.com/');

                // 2. URL: blob non-http origin, 0-arg parse/canParse, brand check, non-writable prototype
                const blobFtp = new URL('blob:ftp://example.com/x');
                let parse0Threw = false;
                try { URL.parse(); } catch (e) { parse0Threw = e instanceof TypeError; }
                let canParse0Threw = false;
                try { URL.canParse(); } catch (e) { canParse0Threw = e instanceof TypeError; }
                let brandThrew = false;
                try { Object.getOwnPropertyDescriptor(URL.prototype, 'href').get.call({}); } catch (e) { brandThrew = e instanceof TypeError; }
                const urlProtoWritable = Object.getOwnPropertyDescriptor(URL, 'prototype').writable;
                const fileUrl = new URL('file:///a');
                fileUrl.hostname = 'localhost';

                // 3. XPath: shadow root //span, id() first-only, empty-string namespace resolver
                const host = document.getElementById('host');
                const sr = host.attachShadow({ mode: 'open' });
                const sp = document.createElement('span');
                sp.textContent = 'shadow';
                sr.appendChild(sp);
                const xrShadow = document.evaluate('//span', sp, null, XPathResult.FIRST_ORDERED_NODE_TYPE, null);
                const xrId = document.evaluate('id("dup")', document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
                let emptyNsOk = false;
                try {
                    document.evaluate('a:b', document, () => '', XPathResult.ANY_TYPE, null);
                    emptyNsOk = true;
                } catch {}

                // 4. TextDecoder/TextEncoder prototype locked & brand-checked
                const tdProtoWritable = Object.getOwnPropertyDescriptor(TextDecoder, 'prototype').writable;
                let tdBrandThrew = false;
                try { Object.getOwnPropertyDescriptor(TextDecoder.prototype, 'encoding').get.call({}); } catch (e) { tdBrandThrew = e instanceof TypeError; }

                return JSON.stringify({
                    tabHost: pTab.hostname,
                    tabPort: pTab.port,
                    badHostThrew,
                    badRegexThrew,
                    optMatch: mOpt && mOpt.pathname.groups['0'] === undefined,
                    blobFtpOrigin: blobFtp.origin,
                    parse0Threw,
                    canParse0Threw,
                    brandThrew,
                    urlProtoWritable,
                    fileHost: fileUrl.hostname,
                    shadowText: xrShadow.singleNodeValue && xrShadow.singleNodeValue.textContent,
                    idLen: xrId.snapshotLength,
                    idText: xrId.snapshotItem(0) && xrId.snapshotItem(0).textContent,
                    emptyNsOk,
                    tdProtoWritable,
                    tdBrandThrew,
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
    assert_eq!(v["tabHost"], "example.com");
    assert_eq!(v["tabPort"], "8080");
    assert_eq!(v["badHostThrew"], true);
    assert_eq!(v["badRegexThrew"], true);
    assert_eq!(v["optMatch"], true);
    assert_eq!(v["blobFtpOrigin"], "null");
    assert_eq!(v["parse0Threw"], true);
    assert_eq!(v["canParse0Threw"], true);
    assert_eq!(v["brandThrew"], true);
    assert_eq!(v["urlProtoWritable"], false);
    assert_eq!(v["fileHost"], "");
    assert_eq!(v["shadowText"], "shadow");
    assert_eq!(v["idLen"], 1);
    assert_eq!(v["idText"], "a");
    assert_eq!(v["emptyNsOk"], true);
    assert_eq!(v["tdProtoWritable"], false);
    assert_eq!(v["tdBrandThrew"], true);
}

#[tokio::test(flavor = "current_thread")]
async fn phase4_webmessaging_and_streams_regressions() {
    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                // 1. WebMessaging: historical onclose removed, target-port transfer allowed, strict transfer, undefined data & isTrusted
                const noOnclose = !('onclose' in MessagePort.prototype);
                const mc = new MessageChannel();
                let transferTargetOk = false;
                try {
                    mc.port1.postMessage('hi', [mc.port2]);
                    transferTargetOk = true;
                } catch {}
                let nullTransferThrew = false;
                try {
                    window.postMessage('hi', { targetOrigin: '*', transfer: null });
                } catch (e) {
                    nullTransferThrew = e instanceof TypeError;
                }
                const evInfo = await new Promise(resolve => {
                    window.addEventListener('message', e => {
                        resolve({ undef: e.data === undefined, trusted: e.isTrusted });
                    }, { once: true });
                    window.postMessage(undefined, '*');
                });

                // 2. QueuingStrategies: required highWaterMark, non-constructor size without prototype, same fn per global
                let cqsEmptyThrew = false;
                try { new CountQueuingStrategy({}); } catch (e) { cqsEmptyThrew = e instanceof TypeError; }
                const cqs1 = new CountQueuingStrategy({ highWaterMark: 4 });
                const cqs2 = new CountQueuingStrategy({ highWaterMark: 9 });
                const cqsSameSize = cqs1.size === cqs2.size && !('prototype' in cqs1.size) && cqs1.size.length === 0;
                const blqs = new ByteLengthQueuingStrategy({ highWaterMark: 16 });
                const blqsOk = blqs.highWaterMark === 16 && blqs.size({ byteLength: 42 }) === 42 && blqs.size.length === 1;

                // 3. WritableStream: controller.error, released writer order (ready before closed) & desiredSize throws, floating-point exactness
                const err1 = new Error('boom');
                const wsErr = new WritableStream({ start(c) { c.error(err1); } });
                let wsClosedCaught = null;
                try { await wsErr.getWriter().closed; } catch (e) { wsClosedCaught = e === err1; }

                const wsRel = new WritableStream({}, { highWaterMark: 0 });
                const wr = wsRel.getWriter();
                const relOrder = [];
                const pReady = wr.ready.catch(e => { relOrder.push('ready'); return e; });
                const pClosed = wr.closed.catch(e => { relOrder.push('closed'); return e; });
                wr.releaseLock();
                const [re1, re2] = await Promise.all([pReady, pClosed]);
                let relDesiredThrew = false;
                try { void wr.desiredSize; } catch (e) { relDesiredThrew = e instanceof TypeError; }
                let badWriterCtorThrew = false;
                try { new wr.constructor({}); } catch (e) { badWriterCtorThrew = e instanceof TypeError; }

                // 4. TransformStream: flush controller.error rejects writer.close, terminate errors writable
                const err2 = new Error('flush-err');
                const tsFlush = new TransformStream({ flush(c) { c.error(err2); } });
                let flushRejected = false;
                try { await tsFlush.writable.getWriter().close(); } catch (e) { flushRejected = e === err2; }

                const tsTerm = new TransformStream({ start(c) { c.terminate(); } });
                let termAbortTypeErr = false;
                try { await tsTerm.writable.abort(); } catch (e) { termAbortTypeErr = e instanceof TypeError; }

                // 5. ReadableStream: strategy converted before source, pipeThrough skips overridden pipeTo
                const eSrc = new Error('src');
                const eStrat = new Error('strat');
                let orderOk = false;
                try {
                    new ReadableStream({ get start() { throw eSrc; } }, { get size() { throw eStrat; } });
                } catch (e) { orderOk = e === eStrat; }
                const rsPipe = new ReadableStream({ start(c) { c.enqueue('x'); c.close(); } });
                let overriddenCalled = false;
                rsPipe.pipeTo = () => { overriddenCalled = true; };
                const out = rsPipe.pipeThrough(new TransformStream());
                const rdr = out.getReader();
                const first = await rdr.read();

                return JSON.stringify({
                    noOnclose,
                    transferTargetOk,
                    nullTransferThrew,
                    evUndef: evInfo.undef,
                    evTrusted: evInfo.trusted,
                    cqsEmptyThrew,
                    cqsSameSize,
                    blqsOk,
                    wsClosedCaught,
                    relOrder: relOrder.join(','),
                    relSameErr: re1 === re2 && re1 instanceof TypeError,
                    relDesiredThrew,
                    badWriterCtorThrew,
                    flushRejected,
                    termAbortTypeErr,
                    orderOk,
                    pipeThroughOk: !overriddenCalled && first.value === 'x',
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
    assert_eq!(v["noOnclose"], true);
    assert_eq!(v["transferTargetOk"], true);
    assert_eq!(v["nullTransferThrew"], true);
    assert_eq!(v["evUndef"], true);
    assert_eq!(v["evTrusted"], true);
    assert_eq!(v["cqsEmptyThrew"], true);
    assert_eq!(v["cqsSameSize"], true);
    assert_eq!(v["blqsOk"], true);
    assert_eq!(v["wsClosedCaught"], true);
    assert_eq!(v["relOrder"], "ready,closed");
    assert_eq!(v["relSameErr"], true);
    assert_eq!(v["relDesiredThrew"], true);
    assert_eq!(v["badWriterCtorThrew"], true);
    assert_eq!(v["flushRejected"], true);
    assert_eq!(v["termAbortTypeErr"], true);
    assert_eq!(v["orderOk"], true);
    assert_eq!(v["pipeThroughOk"], true);
}
