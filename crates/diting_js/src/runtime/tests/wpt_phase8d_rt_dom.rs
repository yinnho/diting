//! Phase 8D regression tests: Resource Timing (Part A) and DOM & Forms + Regression #2 (Part B).

use super::common::setup_runtime;
use crate::ops::ResourceTimingRecord;
use crate::runtime::JsRuntime;

fn eval_json(rt: &mut JsRuntime, body: &str) -> serde_json::Value {
    let wrapped =
        format!("(() => {{ const out = {{}};\n{body}\nreturn JSON.stringify(out);\n}})()");
    let v = rt.evaluate(&wrapped).expect("eval_json failed");
    let s = v
        .as_str()
        .unwrap_or_else(|| panic!("eval_json expected string, got {v:?}"));
    serde_json::from_str(s).expect("eval_json valid JSON")
}

#[tokio::test(flavor = "current_thread")]
async fn wpt_phase8d_rt_proto_brand_bufferfull_server_timing_and_tao() {
    let mut rt = setup_runtime("<!DOCTYPE html><html><body></body></html>");
    rt.set_url("https://example.test/page.html");
    rt.push_resource_timings(vec![ResourceTimingRecord {
        name: "https://example.test/app.css".to_string(),
        initiator: "css",
        start_epoch_ms: 12.0,
        duration_ms: 15.0,
        status: 200,
        body_size: 1234,
        render_blocking: true,
        content_type: "text/css".to_string(),
        content_encoding: "gzip".to_string(),
        next_hop_protocol: "h2".to_string(),
        from_cache: false,
        tao_passed: true,
        encoded_body_size: Some(600),
        redirect_start_ms: 0.0,
        redirect_end_ms: 0.0,
        server_timing: r#"db;dur=53.2;desc="sql; \"fast\"", cache"#.to_string(),
        is_opaque_no_cors: false,
    }]);

    let res = eval_json(
        &mut rt,
        r##"
        // 1. PerformanceResourceTiming prototype brand checks throw TypeError (Illegal invocation)
        const prtProps = [
            "initiatorType", "deliveryType", "nextHopProtocol", "workerStart",
            "redirectStart", "redirectEnd", "fetchStart", "domainLookupStart",
            "domainLookupEnd", "connectStart", "connectEnd", "secureConnectionStart",
            "requestStart", "responseStart", "responseEnd", "transferSize",
            "encodedBodySize", "decodedBodySize", "serverTiming",
            "renderBlockingStatus", "responseStatus", "contentType", "contentEncoding",
        ];
        out.prtProtoThrows = prtProps.every((p) => {
            try {
                Object.getOwnPropertyDescriptor(PerformanceResourceTiming.prototype, p).get.call(PerformanceResourceTiming.prototype);
                return false;
            } catch (e) {
                return e instanceof TypeError;
            }
        });
        out.prtToJsonThrows = (() => {
            try {
                PerformanceResourceTiming.prototype.toJSON.call({});
                return false;
            } catch (e) {
                return e instanceof TypeError;
            }
        })();
        // Phase 9D: `initiatorUrl` is intentionally exposed on PerformanceResourceTiming.prototype.
        out.hasInitiatorUrl = "initiatorUrl" in PerformanceResourceTiming.prototype;

        // 2. PerformanceServerTiming prototype brand checks
        out.pstProtoThrows = ["name", "duration", "description"].every((p) => {
            try {
                Object.getOwnPropertyDescriptor(PerformanceServerTiming.prototype, p).get.call(PerformanceServerTiming.prototype);
                return false;
            } catch (e) {
                return e instanceof TypeError;
            }
        });

        // 3. Rust-recorded resource timing exposed via op_resource_timings_json
        const rustEntries = performance.getEntriesByName("https://example.test/app.css");
        const cssE = rustEntries[0];
        out.cssEntry = {
            init: cssE.initiatorType,
            proto: cssE.nextHopProtocol,
            ct: cssE.contentType,
            ce: cssE.contentEncoding,
            enc: cssE.encodedBodySize,
            dec: cssE.decodedBodySize,
            xfer: cssE.transferSize,
            rbs: cssE.renderBlockingStatus,
            stLen: cssE.serverTiming.length,
            st0: [cssE.serverTiming[0].name, cssE.serverTiming[0].duration, cssE.serverTiming[0].description],
            st1: [cssE.serverTiming[1].name, cssE.serverTiming[1].duration, cssE.serverTiming[1].description],
            stIsInstance: cssE.serverTiming[0] instanceof PerformanceServerTiming,
        };

        // 4. __diting_recordFetchTimingEx: TAO fail, opaque no-cors, UTF-8 byte length, 304/cache transferSize
        performance.clearResourceTimings();
        __recordFetchTiming(10, "https://example.test/utf8.txt", "fetch", {
            status: 200,
            body: "😀a", // 4 + 1 = 5 UTF-8 bytes (NOT 3 UTF-16 units)
            headers: { "Content-Type": "TEXT/PLAIN; charset=utf-8", "Content-Encoding": "br" },
            nextHopProtocol: "h2",
            encodedBodySize: 5,
        });
        __recordFetchTiming(20, "https://cross.test/no-tao.js", "fetch", {
            status: 200,
            body: "hello",
            headers: { "Content-Type": "application/javascript", "Server-Timing": "miss;dur=9" },
        });
        __recordFetchTiming(30, "https://cross.test/opaque.png", "img", {
            status: 200,
            body: "PNGDATA",
            headers: { "Timing-Allow-Origin": "*", "Content-Type": "image/png" },
            isOpaqueNoCors: true,
        });
        __recordFetchTiming(40, "https://example.test/cached.js", "script", {
            status: 200,
            body: "cached",
            fromCache: true,
            headers: { "Content-Type": "text/javascript" },
        });
        __recordFetchTiming(50, "https://example.test/304.js", "fetch", {
            status: 304,
            body: "",
            headers: { "Content-Type": "text/javascript" },
        });
        const eUtf8 = performance.getEntriesByName("https://example.test/utf8.txt")[0];
        const eNoTao = performance.getEntriesByName("https://cross.test/no-tao.js")[0];
        const eOpaque = performance.getEntriesByName("https://cross.test/opaque.png")[0];
        const eCached = performance.getEntriesByName("https://example.test/cached.js")[0];
        const e304 = performance.getEntriesByName("https://example.test/304.js")[0];
        out.utf8 = [eUtf8.decodedBodySize, eUtf8.encodedBodySize, eUtf8.transferSize, eUtf8.contentType, eUtf8.contentEncoding, eUtf8.secureConnectionStart > 0];
        out.noTao = [eNoTao.transferSize, eNoTao.encodedBodySize, eNoTao.decodedBodySize, eNoTao.nextHopProtocol, eNoTao.contentType, eNoTao.requestStart, eNoTao.responseStart, eNoTao.serverTiming.length];
        out.opaque = [eOpaque.responseStatus, eOpaque.contentType, eOpaque.transferSize > 0];
        out.cached = [eCached.transferSize, eCached.deliveryType, eCached.decodedBodySize];
        out.r304 = [e304.responseStatus, e304.transferSize];

        // 5. resourcetimingbufferfull bubbles === false (delivered via queued task)
        performance.clearResourceTimings();
        performance.setResourceTimingBufferSize(1);
        globalThis.__fullBubbles = null;
        performance.addEventListener("resourcetimingbufferfull", (ev) => {
            globalThis.__fullBubbles = ev.bubbles;
        });
        __recordFetchTiming(60, "https://example.test/b1", "fetch", { status: 200, body: "a" });
        __recordFetchTiming(61, "https://example.test/b2", "fetch", { status: 200, body: "b" });
        "##,
    );
    let full_bubbles = rt
        .evaluate_remote(
            "(async () => { await new Promise((r) => setTimeout(r, 10)); return globalThis.__fullBubbles; })()",
            true,
            true,
        )
        .await
        .expect("evaluate_remote bufferfull")
        .value;

    assert_eq!(res["prtProtoThrows"], true);
    assert_eq!(res["prtToJsonThrows"], true);
    assert_eq!(res["hasInitiatorUrl"], true);
    assert_eq!(res["pstProtoThrows"], true);
    assert_eq!(
        res["cssEntry"],
        serde_json::json!({
            "init": "css",
            "proto": "h2",
            "ct": "text/css",
            "ce": "gzip",
            "enc": 600,
            "dec": 1234,
            "xfer": 900,
            "rbs": "blocking",
            "stLen": 2,
            "st0": ["db", 53.2, "sql; \"fast\""],
            "st1": ["cache", 0, ""],
            "stIsInstance": true,
        })
    );
    assert_eq!(
        res["utf8"],
        serde_json::json!([5, 5, 305, "text/plain", "br", true])
    );
    assert_eq!(res["noTao"], serde_json::json!([0, 0, 0, "", "", 0, 0, 0]));
    assert_eq!(res["opaque"], serde_json::json!([0, "", true]));
    assert_eq!(res["cached"], serde_json::json!([0, "cache", 6]));
    assert_eq!(res["r304"], serde_json::json!([304, 300]));
    assert_eq!(full_bubbles, Some(serde_json::json!(false)));
}

#[test]
fn wpt_phase8d_passive_events_and_event_target() {
    let mut rt = setup_runtime(
        "<!DOCTYPE html><html><body><div id='outer'><span id='inner'></span></div></body></html>",
    );
    super::common::expose_priv_hooks(
        &mut rt,
        &[
            (
                "__diting_hasNonPassiveListener",
                b"diting#g:hasNonPassiveListener",
            ),
            (
                "__diting_resolveInlineHandler",
                b"diting#g:resolveInlineHandler",
            ),
        ],
    );
    super::common::expose_priv_hooks_rw(
        &mut rt,
        &[("__diting_checkElementCsp", b"diting#g:checkElementCsp")],
    );
    let res = eval_json(
        &mut rt,
        r##"
        const outer = document.getElementById("outer");
        const inner = document.getElementById("inner");

        // 1. __diting_hasNonPassiveListener
        const fnP = () => {};
        const fnNP = () => {};
        outer.addEventListener("wheel", fnP, { passive: true });
        out.onlyPassive = globalThis.__diting_hasNonPassiveListener(inner, "wheel");
        outer.addEventListener("wheel", fnNP, { passive: false });
        out.withNonPassive = globalThis.__diting_hasNonPassiveListener(inner, "wheel");
        outer.removeEventListener("wheel", fnNP, { passive: false });
        out.afterRemove = globalThis.__diting_hasNonPassiveListener(inner, "wheel");

        // 2. composedPath() returns fresh array per call
        let pathMutSafe = false;
        inner.addEventListener("x-path", (e) => {
            const p1 = e.composedPath();
            const origLen = p1.length;
            p1.push("tamper");
            const p2 = e.composedPath();
            pathMutSafe = p1 !== p2 && p2.length === origLen;
        });
        inner.dispatchEvent(new Event("x-path", { bubbles: true }));
        out.pathMutSafe = pathMutSafe;

        // 3. camelCase webkitAnimationEnd / webkitTransitionEnd fire onwebkit* while lowercase stays dead (knife93)
        let camelAnim = 0, lowerAnim = 0, camelTrans = 0, lowerTrans = 0;
        inner.onwebkitanimationend = () => { camelAnim++; };
        inner.onwebkittransitionend = () => { camelTrans++; };
        inner.dispatchEvent(new Event("webkitAnimationEnd"));
        inner.dispatchEvent(new Event("webkitTransitionEnd"));
        const afterCamel = [camelAnim, camelTrans];
        inner.dispatchEvent(new Event("webkitanimationend"));
        inner.dispatchEvent(new Event("webkittransitionend"));
        lowerAnim = camelAnim - afterCamel[0];
        lowerTrans = camelTrans - afterCamel[1];
        out.webkitHandlers = [...afterCamel, lowerAnim, lowerTrans];

        // 4. Inline handler CSP hook (__diting_checkElementCsp("script-attr", "", code))
        const btn = document.createElement("button");
        btn.setAttribute("onclick", "window.__cspRan = 1");
        let cspCalls = [];
        const origCsp = globalThis.__diting_checkElementCsp;
        globalThis.__diting_checkElementCsp = (kind, url, code) => {
            cspCalls.push([kind, url, code]);
            return false;
        };
        out.blockedHandler = globalThis.__diting_resolveInlineHandler(btn, "onclick");
        out.cspCalls = cspCalls;
        globalThis.__diting_checkElementCsp = origCsp;
        "##,
    );

    assert_eq!(res["onlyPassive"], false);
    assert_eq!(res["withNonPassive"], true);
    assert_eq!(res["afterRemove"], false);
    assert_eq!(res["pathMutSafe"], true);
    assert_eq!(res["webkitHandlers"], serde_json::json!([1, 1, 0, 0]));
    assert_eq!(res["blockedHandler"], serde_json::Value::Null);
    assert_eq!(
        res["cspCalls"],
        serde_json::json!([["script-attr", "", "window.__cspRan = 1"]])
    );
}

#[test]
fn wpt_phase8d_dom_tree_doc_query_chardata_nodelist_and_range() {
    let mut rt = setup_runtime(
        "<!DOCTYPE html><html><body><div id='box'><p id='p1'>hello</p></div></body></html>",
    );
    rt.set_url("https://example.test/dir/page.html");
    let res = eval_json(
        &mut rt,
        r##"
        const box = document.getElementById("box");
        const p1 = document.getElementById("p1");

        // 1. WebIDL Node argument TypeErrors
        const throwsType = (fn) => { try { fn(); return false; } catch (e) { return e instanceof TypeError; } };
        const throwsDom = (name, fn) => { try { fn(); return "NONE"; } catch (e) { return e.name; } };
        out.webidlArgs = [
            throwsType(() => box.appendChild()),
            throwsType(() => box.appendChild(null)),
            throwsType(() => box.appendChild({ nodeType: 1 })),
            throwsType(() => box.removeChild(null)),
            throwsType(() => box.insertBefore(p1)),
            throwsType(() => box.insertBefore(p1, 0)),
            throwsType(() => box.replaceChild(p1, null)),
            throwsType(() => box.contains({})),
            throwsType(() => box.compareDocumentPosition({})),
        ];

        // 2. Pre-insertion check order: host-including inclusive ancestor BEFORE NotFoundError
        const other = document.createElement("div");
        out.ancOrderInsert = throwsDom("HierarchyRequestError", () => p1.insertBefore(box, other));
        out.ancOrderReplace = throwsDom("HierarchyRequestError", () => p1.replaceChild(box, other));
        // Across ShadowRoot.host
        const host = document.createElement("div");
        const sr = host.attachShadow({ mode: "open" });
        const inner = document.createElement("span");
        sr.appendChild(inner);
        out.shadowAnc = throwsDom("HierarchyRequestError", () => inner.insertBefore(host, other));

        // DocumentFragment with Text into Document throws HierarchyRequestError; replaceChild(frag, docEl) succeeds
        const doc2 = new Document();
        const fragText = doc2.createDocumentFragment();
        fragText.appendChild(doc2.createTextNode("bad"));
        out.docFragText = throwsDom("HierarchyRequestError", () => doc2.appendChild(fragText));
        const r1 = doc2.createElement("root1");
        doc2.appendChild(r1);
        const fragRepl = doc2.createDocumentFragment();
        const r2 = doc2.createElement("root2");
        fragRepl.appendChild(r2);
        doc2.replaceChild(fragRepl, r1);
        out.docFragReplaceOk = doc2.documentElement === r2;

        // 3. adoptNode: TypeError / NotSupportedError / HierarchyRequestError / Attr detach
        out.adoptErrors = [
            throwsType(() => document.adoptNode({})),
            throwsDom("NotSupportedError", () => document.adoptNode(doc2)),
            throwsDom("HierarchyRequestError", () => document.adoptNode(sr)),
        ];
        const attrHost = document.createElement("div");
        attrHost.setAttribute("data-x", "42");
        const attrNode = attrHost.getAttributeNode("data-x");
        const adoptedAttr = doc2.adoptNode(attrNode);
        out.adoptAttr = [
            adoptedAttr === attrNode,
            attrNode.ownerElement === null,
            attrHost.hasAttribute("data-x") === false,
            attrNode.value === "42",
            attrNode.ownerDocument === doc2,
        ];

        // 4. new Document().characterSet === "UTF-8" and Document.cloneNode fallback base URL
        out.newDocCharset = new Document().characterSet;
        const clonedDoc = document.cloneNode(false);
        out.clonedDocUrl = clonedDoc.URL;
        out.clonedDocBaseUri = clonedDoc.baseURI;
        out.clonedDocCharset = clonedDoc.characterSet;

        // 5. Element query / matches / webkitMatchesSelector brand & missing arg
        out.queryErrors = [
            throwsType(() => Element.prototype.matches.call({}, "div")),
            throwsType(() => Element.prototype.webkitMatchesSelector.call({}, "div")),
            throwsType(() => Element.prototype.querySelectorAll.call({}, "div")),
            throwsType(() => box.matches()),
            throwsType(() => box.webkitMatchesSelector()),
            throwsType(() => box.querySelectorAll()),
            box.webkitMatchesSelector("#box"),
        ];

        // 6. CharacterData UTF-16 lone surrogate preservation
        const t = document.createTextNode("a\u{1F600}b"); // UTF-16: ['a', 0xD83D, 0xDE00, 'b']
        const hi = t.substringData(1, 1);
        const lo = t.substringData(2, 1);
        out.surrSub = [hi.length, hi.charCodeAt(0), lo.length, lo.charCodeAt(0)];
        t.deleteData(1, 1); // leaves "a\uDE00b"
        out.surrDel = [t.length, t.data.charCodeAt(1)];
        t.replaceData(1, 1, "\uD83D"); // leaves "a\uD83Db"
        out.surrRepl = [t.length, t.data.charCodeAt(1)];
        const t2 = document.createTextNode("x\u{1F600}y");
        const right = t2.splitText(2);
        out.surrSplit = [t2.data.charCodeAt(1), right.data.charCodeAt(0)];

        // 7. Static NodeList tamper-proof length
        const nl = document.querySelectorAll("p");
        const origLen = nl.length;
        try { nl._len = 999; } catch (_) {}
        const protoLenThrows = throwsType(() =>
            Object.getOwnPropertyDescriptor(NodeList.prototype, "length").get.call({ _len: 5 })
        );
        out.staticNl = [origLen, nl.length, nl.item(0) === p1, protoLenThrows];

        // 8. Range mutations (insertNode, surroundContents, cloneContents, extractContents, deleteContents)
        const rBox = document.createElement("div");
        const rTxt = document.createTextNode("abcdef");
        rBox.appendChild(rTxt);
        const rng = document.createRange();
        rng.setStart(rTxt, 2);
        rng.setEnd(rTxt, 2);
        const sp = document.createElement("span");
        rng.insertNode(sp);
        out.rangeInsert = [
            rBox.childNodes.length,
            rBox.childNodes[0].data,
            rBox.childNodes[1] === sp,
            rBox.childNodes[2].data,
            rng.collapsed === false,
        ];
        // insertNode rejects Comment container
        const cmt = document.createComment("c");
        rBox.appendChild(cmt);
        const rngC = document.createRange();
        rngC.setStart(cmt, 0);
        out.rangeInsertCmt = throwsDom("HierarchyRequestError", () => rngC.insertNode(document.createElement("b")));

        // surroundContents checks
        const sBox = document.createElement("div");
        sBox.innerHTML = "<p>ab<b>cd</b></p>";
        const rngBad = document.createRange();
        rngBad.setStart(sBox.firstChild.firstChild, 1);
        rngBad.setEnd(sBox.firstChild.lastChild.firstChild, 1);
        out.surroundPartialErr = throwsDom("InvalidStateError", () => rngBad.surroundContents(document.createElement("em")));
        const rngGood = document.createRange();
        rngGood.setStart(sBox.firstChild.firstChild, 0);
        rngGood.setEnd(sBox.firstChild.firstChild, 2);
        out.surroundFragErr = throwsDom("InvalidNodeTypeError", () => rngGood.surroundContents(document.createDocumentFragment()));
        const wrapEm = document.createElement("em");
        wrapEm.appendChild(document.createTextNode("old"));
        rngGood.surroundContents(wrapEm);
        // Per WHATWG DOM §5.5, extractContents leaves empty Text("") and insertNode splits at offset 0 -> [Text(""), <em>ab</em>, Text(""), <b>cd</b>].
        out.surroundOk = [
            wrapEm.textContent,
            sBox.firstChild.firstElementChild === wrapEm && sBox.firstChild.childNodes[1] === wrapEm,
        ];

        // DocumentType: cloneContents throws HierarchyRequestError, deleteContents succeeds!
        const dtDoc = document.implementation.createDocument(null, null, null);
        const dt = document.implementation.createDocumentType("html", "", "");
        dtDoc.appendChild(dt);
        const rngDt = dtDoc.createRange();
        rngDt.selectNode(dt);
        out.cloneDoctypeErr = throwsDom("HierarchyRequestError", () => rngDt.cloneContents());
        rngDt.deleteContents();
        out.deleteDoctypeOk = dtDoc.doctype === null && dtDoc.childNodes.length === 0;
        "##,
    );

    assert_eq!(
        res["webidlArgs"],
        serde_json::json!([true, true, true, true, true, true, true, true, true])
    );
    assert_eq!(res["ancOrderInsert"], "HierarchyRequestError");
    assert_eq!(res["ancOrderReplace"], "HierarchyRequestError");
    assert_eq!(res["shadowAnc"], "HierarchyRequestError");
    assert_eq!(res["docFragText"], "HierarchyRequestError");
    assert_eq!(res["docFragReplaceOk"], true);
    assert_eq!(
        res["adoptErrors"],
        serde_json::json!([true, "NotSupportedError", "HierarchyRequestError"])
    );
    assert_eq!(
        res["adoptAttr"],
        serde_json::json!([true, true, true, true, true])
    );
    assert_eq!(res["newDocCharset"], "UTF-8");
    assert_eq!(res["clonedDocUrl"], "https://example.test/dir/page.html");
    assert_eq!(
        res["clonedDocBaseUri"],
        "https://example.test/dir/page.html"
    );
    assert_eq!(res["clonedDocCharset"], "UTF-8");
    assert_eq!(
        res["queryErrors"],
        serde_json::json!([true, true, true, true, true, true, true])
    );
    assert_eq!(res["surrSub"], serde_json::json!([1, 0xD83D, 1, 0xDE00]));
    assert_eq!(res["surrDel"], serde_json::json!([3, 0xDE00]));
    assert_eq!(res["surrRepl"], serde_json::json!([3, 0xD83D]));
    assert_eq!(res["surrSplit"], serde_json::json!([0xD83D, 0xDE00]));
    assert_eq!(res["staticNl"], serde_json::json!([1, 1, true, true]));
    assert_eq!(
        res["rangeInsert"],
        serde_json::json!([3, "ab", true, "cdef", true])
    );
    assert_eq!(res["rangeInsertCmt"], "HierarchyRequestError");
    assert_eq!(res["surroundPartialErr"], "InvalidStateError");
    assert_eq!(res["surroundFragErr"], "InvalidNodeTypeError");
    assert_eq!(res["surroundOk"], serde_json::json!(["ab", true]));
    assert_eq!(res["cloneDoctypeErr"], "HierarchyRequestError");
    assert_eq!(res["deleteDoctypeOk"], true);
}

#[test]
fn wpt_phase8d_forms_non_draft_and_regression2() {
    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><body>
            <form id="f1"></form>
            <form id="freset">
                <input id="t1" type="text" value="init">
                <input id="c1" type="checkbox" checked>
                <textarea id="ta1">ta-init</textarea>
                <select id="s1"><option value="a">A</option><option value="b" selected>B</option></select>
                <button id="rb" type="reset">Reset</button>
            </form>
        </body></html>"#,
    );
    let res = eval_json(
        &mut rt,
        r##"
        const f1 = document.getElementById("f1");

        // 1. Regression #2: disconnected `form` attribute ignored (nearest ancestor <form> wins)
        const detachedForm = document.createElement("form");
        detachedForm.id = "f2";
        const inp = document.createElement("input");
        inp.setAttribute("form", "f1");
        detachedForm.appendChild(inp);
        const beforeConnect = inp.form === detachedForm;
        // Disconnected container with <form id="f1"> and <input form="f1"> -> NOT associated!
        const div = document.createElement("div");
        const fLocal = document.createElement("form");
        fLocal.id = "fLocal";
        const inpLocal = document.createElement("input");
        inpLocal.setAttribute("form", "fLocal");
        div.appendChild(fLocal);
        div.appendChild(inpLocal);
        const disconnectedSameSubtree = inpLocal.form === null;
        // Connect detachedForm -> inp now resolves form="f1" to connected f1!
        document.body.appendChild(detachedForm);
        const afterConnect = inp.form === f1;
        // Disconnect again -> reverts to detachedForm!
        detachedForm.remove();
        const afterDisconnect = inp.form === detachedForm;
        out.reg2 = [beforeConnect, disconnectedSameSubtree, afterConnect, afterDisconnect];

        // 2. datetime-local trailing zeros, color, email IDNA sanitization
        const dt = document.createElement("input");
        dt.type = "datetime-local";
        dt.value = "2020-01-01T12:30:00.000";
        const dt1 = dt.value;
        dt.value = "2020-01-01T12:30:45.500";
        const dt2 = dt.value;
        dt.value = "2020-01-01 12:30:00.10";
        const dt3 = dt.value;
        const col = document.createElement("input");
        col.type = "color";
        col.value = "#AbCdEf";
        const col1 = col.value;
        col.value = "#abc";
        const col2 = col.value;
        const em = document.createElement("input");
        em.type = "email";
        em.value = "  user@bücher.example \n";
        const em1 = em.value;
        em.multiple = true;
        em.value = " a@bücher.example , b@EXAMPLE.COM ";
        const em2 = em.value;
        out.sanitize = [dt1, dt2, dt3, col1, col2, em1, em2];

        // 3. Dedicated label.form & option.form
        const lblEmpty = document.createElement("label");
        f1.appendChild(lblEmpty);
        const lblMeter = document.createElement("label");
        lblMeter.appendChild(document.createElement("meter"));
        f1.appendChild(lblMeter);
        const lblInput = document.createElement("label");
        const li = document.createElement("input");
        lblInput.appendChild(li);
        f1.appendChild(lblInput);
        const looseOpt = document.createElement("option");
        looseOpt.setAttribute("form", "f1");
        f1.appendChild(looseOpt);
        out.labelOptForm = [
            lblEmpty.form === null,
            lblMeter.form === null,
            lblInput.form === f1,
            looseOpt.form === null,
        ];

        // 4. input.files setter (null no-op; valid FileList on non-file input no-op)
        const finp = document.createElement("input");
        finp.type = "file";
        const dtObj = new DataTransfer();
        dtObj.items.add(new File(["hi"], "hi.txt"));
        finp.files = dtObj.files;
        finp.files = null;
        const filesPreservedOnNull = finp.files.length === 1;
        const tinp = document.createElement("input");
        tinp.type = "text";
        let validFlOnTextOk = true;
        try { tinp.files = dtObj.files; } catch (_) { validFlOnTextOk = false; }
        let badOnTextThrows = false;
        try { tinp.files = "bad"; } catch (e) { badOnTextThrows = e instanceof TypeError; }
        out.filesSetter = [filesPreservedOnNull, validFlOnTextOk, badOnTextThrows];

        // 5. stepUp / stepDown (week default base, negative n, time bounds, decimal precision)
        const wk = document.createElement("input");
        wk.type = "week";
        wk.stepUp();
        const wkUp = wk.value;
        const wk2 = document.createElement("input");
        wk2.type = "week";
        wk2.stepDown();
        const wkDown = wk2.value;
        const num = document.createElement("input");
        num.type = "number";
        num.setAttribute("value", "0.1");
        num.step = "0.2";
        num.stepUp();
        const num1 = num.value;
        num.stepUp(-1);
        const num2 = num.value;
        // Without a `value` content attribute, step base defaults to 0 so 0.1 snaps to 0.2 on stepUp().
        const numSnap = document.createElement("input");
        numSnap.type = "number";
        numSnap.value = "0.1";
        numSnap.step = "0.2";
        numSnap.stepUp();
        const numSnapUp = numSnap.value;
        const tm = document.createElement("input");
        tm.type = "time";
        tm.value = "23:59";
        tm.stepUp();
        const tmClamp = tm.value;
        out.step = [wkUp, wkDown, num1, num2, numSnapUp, tmClamp];

        // 6. <select> ask-for-reset, 100k cap, option.text skipping <img>
        const sel = document.createElement("select");
        const o1 = new Option("One", "1");
        const o2 = new Option("Two", "2");
        sel.add(o1);
        sel.add(o2);
        o1.selected = false;
        const askResetOnUnselect = sel.selectedIndex === 0;
        sel.options.length = 100001;
        const capLen = sel.options.length === 2;
        sel.options[100001] = new Option("TooFar", "x");
        const capIdx = sel.options.length === 2;
        const optImg = document.createElement("option");
        const img = document.createElement("img");
        img.appendChild(document.createTextNode("IGNORE"));
        optImg.appendChild(document.createTextNode("  Keep "));
        optImg.appendChild(img);
        optImg.appendChild(document.createTextNode(" This  "));
        out.selectFixes = [askResetOnUnselect, capLen, capIdx, optImg.text];

        // 7. Checkbox input event composed: true & <button type=reset> dirty-flag reset
        const c1 = document.getElementById("c1");
        let inputComposed = null, changeComposed = null;
        c1.addEventListener("input", (e) => { inputComposed = e.composed; });
        c1.addEventListener("change", (e) => { changeComposed = e.composed; });
        c1.click();

        const t1 = document.getElementById("t1");
        const ta1 = document.getElementById("ta1");
        const s1 = document.getElementById("s1");
        const rb = document.getElementById("rb");
        t1.value = "dirty";
        ta1.value = "ta-dirty";
        s1.selectedIndex = 0;
        rb.click();
        const afterReset = [t1.value, c1.checked, ta1.value, s1.value];
        // Dirty flags MUST be cleared: changing defaultValue/defaultChecked now updates live value/checked!
        t1.setAttribute("value", "after-default");
        c1.removeAttribute("checked");
        out.resetFixes = [inputComposed, changeComposed, ...afterReset, t1.value, c1.checked];
        "##,
    );

    assert_eq!(res["reg2"], serde_json::json!([true, true, true, true]));
    assert_eq!(
        res["sanitize"],
        serde_json::json!([
            "2020-01-01T12:30",
            "2020-01-01T12:30:45.5",
            "2020-01-01T12:30:00.1",
            "#abcdef",
            "#000000",
            "user@xn--bcher-kva.example",
            "a@xn--bcher-kva.example,b@EXAMPLE.COM"
        ])
    );
    assert_eq!(
        res["labelOptForm"],
        serde_json::json!([true, true, true, true])
    );
    assert_eq!(res["filesSetter"], serde_json::json!([true, true, true]));
    assert_eq!(
        res["step"],
        serde_json::json!(["1970-W02", "1970-W01", "0.3", "0.1", "0.2", "23:59"])
    );
    assert_eq!(
        res["selectFixes"],
        serde_json::json!([true, true, true, "Keep This"])
    );
    assert_eq!(
        res["resetFixes"],
        serde_json::json!([
            true,
            false,
            "init",
            true,
            "ta-init",
            "b",
            "after-default",
            false
        ])
    );
}

#[tokio::test(flavor = "current_thread")]
async fn track_a3_interim_times_worker_start_and_embed_object_reflection() {
    let mut rt = setup_runtime(
        "<!DOCTYPE html><html><head></head><body>\
         <embed id=\"em\" type=\"text/html\">\
         <object id=\"ob\" type=\"text/html\"></object>\
         </body></html>",
    );
    rt.set_url("https://example.test/page.html");

    let res = eval_json(
        &mut rt,
        r##"
        performance.clearResourceTimings();

        // 1. Interim 100/103 response times (TAO pass vs TAO fail).
        __recordFetchTiming(10, "https://example.test/interim-ok", "fetch", {
            status: 200,
            body: "ok",
            firstInterimResponseStartMs: 2.5,
            finalResponseHeadersStartMs: 8.0,
            headers: { "Content-Type": "text/plain" },
        });
        __recordFetchTiming(20, "https://cross.test/interim-no-tao", "fetch", {
            status: 200,
            body: "ok",
            firstInterimResponseStartMs: 2.0,
            finalResponseHeadersStartMs: 6.0,
            headers: { "Content-Type": "text/plain" },
        });
        // 2. workerStart TAO gating (pass vs fail).
        __recordFetchTiming(30, "https://cross.test/sw-tao", "iframe", {
            status: 200,
            body: "ok",
            workerStart: 30.5,
            headers: { "Timing-Allow-Origin": "*", "Content-Type": "text/html" },
        });
        __recordFetchTiming(40, "https://cross.test/sw-no-tao", "iframe", {
            status: 200,
            body: "ok",
            workerStart: 40.5,
            headers: { "Content-Type": "text/html" },
        });

        const eOk = performance.getEntriesByName("https://example.test/interim-ok")[0];
        const eNoTao = performance.getEntriesByName("https://cross.test/interim-no-tao")[0];
        const eSwOk = performance.getEntriesByName("https://cross.test/sw-tao")[0];
        const eSwFail = performance.getEntriesByName("https://cross.test/sw-no-tao")[0];
        out.interimOk = [
            eOk.firstInterimResponseStart > 0,
            eOk.responseStart === eOk.firstInterimResponseStart,
            eOk.finalResponseHeadersStart >= eOk.firstInterimResponseStart,
        ];
        out.interimFail = [
            eNoTao.firstInterimResponseStart,
            eNoTao.finalResponseHeadersStart,
            eNoTao.responseStart,
        ];
        out.swTao = [eSwOk.workerStart > 0, eSwFail.workerStart];

        // 3. HTMLEmbedElement.src & HTMLObjectElement.data + contentDocument/contentWindow.
        const em = document.getElementById("em");
        const ob = document.getElementById("ob");
        em.setAttribute("src", "/sub/a.html");
        ob.setAttribute("data", "/sub/b.html");
        out.embedObj = [
            em.src,
            ob.data,
            ob.contentDocument === null || typeof ob.contentDocument === "object",
            ob.contentWindow === null || typeof ob.contentWindow === "object",
        ];
        "##,
    );

    assert_eq!(res["interimOk"], serde_json::json!([true, true, true]));
    assert_eq!(res["interimFail"], serde_json::json!([0, 0, 0]));
    assert_eq!(res["swTao"], serde_json::json!([true, 0]));
    assert_eq!(
        res["embedObj"],
        serde_json::json!([
            "https://example.test/sub/a.html",
            "https://example.test/sub/b.html",
            true,
            true
        ])
    );
}
