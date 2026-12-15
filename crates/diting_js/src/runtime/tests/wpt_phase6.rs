//! Regression tests for WPT Tier-A Phase 6 (Batches 6A-6D):
//! `hr-time`, `dom/abort`, `dom/collections`, `dom/lists`, `dom/traversal`,
//! `selection`, `dom/ranges`, `dom/events`, and `dom/nodes`.

use super::common::setup_runtime;

#[tokio::test(flavor = "current_thread")]
async fn phase6a_abort_collections_lists_traversal_and_hr_time() {
    let mut rt = setup_runtime(
        "<html><body><div id='a' class='x'><span>1</span><em>2</em></div></body></html>",
    );
    let res = rt
        .call_function_on_remote(
            r#"async () => {
                const out = {};

                // dom/abort: sealed interfaces, AbortController brand check, AbortSignal.any order
                const acDesc = Object.getOwnPropertyDescriptor(AbortController, 'prototype');
                out.acProtoSealed = !!acDesc && acDesc.writable === false;
                let badAbort = false;
                try { AbortController.prototype.abort.call({}); } catch (e) { badAbort = e instanceof TypeError; }
                out.acBrandCheck = badAbort;

                const c1 = new AbortController();
                const c2 = new AbortController();
                const dep = AbortSignal.any([c1.signal, c2.signal]);
                const order = [];
                c1.signal.addEventListener('abort', (e) => order.push('c1:' + e.isTrusted));
                dep.addEventListener('abort', (e) => order.push('dep:' + e.isTrusted));
                c1.abort('boom');
                out.abortOrder = order;
                out.depReason = dep.reason;

                // dom/collections: HTMLCollection Proxy delete/set/define semantics
                const col = document.getElementsByTagName('div');
                out.colDeleteNonOwn = (delete col.nonExistent) === true;
                out.colDeleteIdx = (() => {
                    'use strict';
                    try { delete col[0]; return false; } catch (e) { return e instanceof TypeError; }
                })();

                // dom/lists: DOMTokenList prototype + MathML <a rel>
                const ma = document.createElementNS('http://www.w3.org/1998/Math/MathML', 'a');
                ma.setAttribute('rel', 'noopener');
                out.mathmlRel = ma.relList instanceof DOMTokenList && ma.relList.contains('noopener');
                const div = document.getElementById('a');
                out.dtlHasKeys = typeof div.classList.keys === 'function'
                    && typeof div.classList.values === 'function'
                    && typeof div.classList.entries === 'function';

                // dom/traversal: TreeWalker active flag + NodeIterator pre-remove update
                let reenterErr = null;
                const tw = document.createTreeWalker(div, NodeFilter.SHOW_ELEMENT, () => {
                    try { tw.nextNode(); } catch (e) { reenterErr = e.name; }
                    return NodeFilter.FILTER_ACCEPT;
                });
                tw.nextNode();
                out.twActiveErr = reenterErr;

                const ni = document.createNodeIterator(div, NodeFilter.SHOW_ELEMENT);
                const first = ni.nextNode();
                const second = ni.nextNode();
                second.remove();
                out.niRefAfterRemove = ni.referenceNode === first;

                // hr-time: performance.now() finite non-negative & rAF matches document.timeline.currentTime
                const t0 = performance.now();
                out.hrNow = typeof t0 === 'number' && Number.isFinite(t0) && t0 >= 0;
                const rafMatch = await new Promise((resolve) => {
                    requestAnimationFrame((ts) => {
                        resolve(typeof ts === 'number' && document.timeline.currentTime === ts);
                    });
                });
                out.rafMatchesTimeline = rafMatch;

                return JSON.stringify(out);
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .expect("phase6a eval failed");
    let v: serde_json::Value = serde_json::from_str(res.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["acProtoSealed"], true, "{v}");
    assert_eq!(v["acBrandCheck"], true, "{v}");
    assert_eq!(
        v["abortOrder"],
        serde_json::json!(["c1:true", "dep:true"]),
        "{v}"
    );
    assert_eq!(v["depReason"], "boom", "{v}");
    assert_eq!(v["colDeleteNonOwn"], true, "{v}");
    assert_eq!(v["colDeleteIdx"], true, "{v}");
    assert_eq!(v["mathmlRel"], true, "{v}");
    assert_eq!(v["dtlHasKeys"], true, "{v}");
    assert_eq!(v["twActiveErr"], "InvalidStateError", "{v}");
    assert_eq!(v["niRefAfterRemove"], true, "{v}");
    assert_eq!(v["hrNow"], true, "{v}");
    assert_eq!(v["rafMatchesTimeline"], true, "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn phase6b_selection_ranges_and_live_mutations() {
    let mut rt = setup_runtime(
        "<html><body><p id='p'>hello world</p><div id='rtl' dir='rtl'>אבג</div></body></html>",
    );
    let res = rt
        .call_function_on_remote(
            r#"() => {
                const out = {};
                const p = document.getElementById('p');
                const t = p.firstChild;

                // Live Range updates on CharacterData replaceData / deleteData / appendData
                const r = document.createRange();
                r.setStart(t, 2);
                r.setEnd(t, 8);
                t.deleteData(1, 3); // "hlo world"
                out.afterDelete = [r.startOffset, r.endOffset];
                t.insertData(1, 'XYZ'); // "hXYZlo world"
                out.afterInsert = [r.startOffset, r.endOffset];

                // StaticRange required offset checks + Attr rejection
                let srMissingOff = false;
                try {
                    new StaticRange({ startContainer: p, endContainer: p, endOffset: 0 });
                } catch (e) { srMissingOff = e instanceof TypeError; }
                out.srMissingOff = srMissingOff;

                const attr = document.createAttribute('data-k');
                let srAttrErr = null;
                try {
                    new StaticRange({ startContainer: attr, startOffset: 0, endContainer: p, endOffset: 0 });
                } catch (e) { srAttrErr = e.name; }
                out.srAttrErr = srAttrErr;

                // Selection.selectAllChildren + modify + bidi visual step
                const sel = window.getSelection();
                sel.collapse(t, 0);
                sel.modify('extend', 'forward', 'character');
                out.selModForward = [sel.anchorOffset, sel.focusOffset];

                const rtl = document.getElementById('rtl').firstChild;
                sel.collapse(rtl, 0);
                sel.modify('move', 'left', 'character');
                out.selBidiLeft = sel.focusOffset;

                // Node.normalize preserves per-sibling characterData mutation records & live ranges
                const host = document.createElement('div');
                const a = document.createTextNode('ab');
                const b = document.createTextNode('cd');
                const c = document.createTextNode('ef');
                host.append(a, b, c);
                document.body.appendChild(host);
                const nr = document.createRange();
                nr.setStart(b, 1);
                nr.setEnd(c, 2);
                let moCount = 0;
                const mo = new MutationObserver((recs) => { moCount += recs.length; });
                mo.observe(host, { childList: true, characterData: true, subtree: true });
                host.normalize();
                moCount += mo.takeRecords().length;
                out.normRange = [nr.startContainer === a, nr.startOffset, nr.endContainer === a, nr.endOffset];
                out.normMoCount = moCount;
                out.normText = a.data;

                return JSON.stringify(out);
            }"#,
            None,
            &[],
            true,
            false,
        )
        .await
        .expect("phase6b eval failed");
    let v: serde_json::Value = serde_json::from_str(res.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["afterDelete"], serde_json::json!([1, 5]), "{v}");
    assert_eq!(v["afterInsert"], serde_json::json!([1, 8]), "{v}");
    assert_eq!(v["srMissingOff"], true, "{v}");
    assert_eq!(v["srAttrErr"], "InvalidNodeTypeError", "{v}");
    assert_eq!(v["selModForward"], serde_json::json!([0, 1]), "{v}");
    assert_eq!(v["selBidiLeft"], 1, "{v}");
    assert_eq!(v["normRange"], serde_json::json!([true, 3, true, 6]), "{v}");
    assert_eq!(v["normMoCount"], 4, "{v}");
    assert_eq!(v["normText"], "abcdef", "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn phase6c_dom_events_passive_window_event_uninitialized_and_handlers() {
    let mut rt = setup_runtime("<html><body><input id='cb' type='checkbox'></body></html>");
    let res = rt
        .call_function_on_remote(
            r#"() => {
                const out = {};

                // High-resolution monotonic timeStamp (performance.now()-based, not epoch ms)
                const ev = new Event('ping');
                out.hrTimeStamp = ev.timeStamp >= 0 && ev.timeStamp < 1e9;

                // createEvent uninitialized state throws InvalidStateError until initEvent()
                const uninit = document.createEvent('Event');
                let uninitErr = null;
                try { window.dispatchEvent(uninit); } catch (e) { uninitErr = e.name; }
                out.uninitErr = uninitErr;
                uninit.initEvent('custom-ok', false, false);
                out.afterInit = window.dispatchEvent(uninit);

                // passive-by-default on window/document/body for wheel/touchstart/touchmove
                let prevented = null;
                window.addEventListener('wheel', (e) => {
                    e.preventDefault();
                    prevented = e.defaultPrevented;
                });
                window.dispatchEvent(new Event('wheel', { cancelable: true }));
                out.wheelDefaultPassive = (prevented === false);

                // Detached checkbox click does NOT fire input/change
                const det = document.createElement('input');
                det.type = 'checkbox';
                let detFired = 0;
                det.addEventListener('input', () => detFired++);
                det.addEventListener('change', () => detFired++);
                det.click();
                out.detachedInputChange = detFired;

                // window.event inside shadow tree is undefined, outside is the dispatched Event, and [Replaceable]
                const host = document.createElement('div');
                const sr = host.attachShadow({ mode: 'open' });
                const inner = document.createElement('span');
                sr.appendChild(inner);
                document.body.appendChild(host);
                let inShadowEv = 'unset';
                let onHostEv = 'unset';
                inner.addEventListener('z', () => { inShadowEv = typeof window.event; });
                host.addEventListener('z', () => { onHostEv = window.event && window.event.type; });
                inner.dispatchEvent(new Event('z', { bubbles: true, composed: true }));
                out.shadowWinEvent = [inShadowEv, onHostEv];

                // HTMLBodyElement / HTMLFrameSetElement inline onblur attribute forwards to window
                window.__blurHit = 0;
                document.body.setAttribute('onblur', 'window.__blurHit++');
                window.dispatchEvent(new Event('blur'));
                out.bodyInlineBlur = window.__blurHit;
                out.hasFrameset = typeof HTMLFrameSetElement === 'function'
                    && 'onblur' in HTMLFrameSetElement.prototype;

                // Event subclasses: GamepadEvent, DeviceMotionEvent, DeviceOrientationEvent
                out.eventSubclasses = (new GamepadEvent('gamepadconnected') instanceof Event)
                    && (new DeviceMotionEvent('devicemotion') instanceof Event)
                    && (new DeviceOrientationEvent('deviceorientation') instanceof Event);

                return JSON.stringify(out);
            }"#,
            None,
            &[],
            true,
            false,
        )
        .await
        .expect("phase6c eval failed");
    let v: serde_json::Value = serde_json::from_str(res.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["hrTimeStamp"], true, "{v}");
    assert_eq!(v["uninitErr"], "InvalidStateError", "{v}");
    assert_eq!(v["afterInit"], true, "{v}");
    assert_eq!(v["wheelDefaultPassive"], true, "{v}");
    assert_eq!(v["detachedInputChange"], 0, "{v}");
    assert_eq!(
        v["shadowWinEvent"],
        serde_json::json!(["undefined", "z"]),
        "{v}"
    );
    assert_eq!(v["bodyInlineBlur"], 1, "{v}");
    assert_eq!(v["hasFrameset"], true, "{v}");
    assert_eq!(v["eventSubclasses"], true, "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn phase6d_dom_nodes_movebefore_preinsert_fragment_and_create_element() {
    let mut rt = setup_runtime(
        "<html><body><div id='a'><dialog id='dlg'></dialog></div><div id='b'></div><form id='f'><input id='req' required></form></body></html>",
    );
    let res = rt
        .call_function_on_remote(
            r#"() => {
                const out = {};

                // moveBefore cross-parent preserves modal dialog & fires connectedMoveCallback
                const a = document.getElementById('a');
                const b = document.getElementById('b');
                const dlg = document.getElementById('dlg');
                dlg.showModal();
                const mvRet = b.moveBefore(dlg, null);
                out.moveBeforeRetUndef = mvRet === undefined;
                out.moveBeforeMoved = dlg.parentNode === b && dlg.matches(':modal');

                const ceLog = [];
                customElements.define('p6-move-ce', class extends HTMLElement {
                    connectedCallback() { ceLog.push('conn:' + this.isConnected); }
                    disconnectedCallback() { ceLog.push('disc:' + this.isConnected); }
                    connectedMoveCallback() { ceLog.push('move:' + this.isConnected); }
                });
                const ce = document.createElement('p6-move-ce');
                a.appendChild(ce);
                ceLog.length = 0;
                b.moveBefore(ce, null);
                out.ceMoveLog = ceLog;

                // Pre-insert validation rejects Document/Attr/ancestor BEFORE mutation
                let docInsErr = null;
                try { a.appendChild(document); } catch (e) { docInsErr = e.name; }
                let ancErr = null;
                try { dlg.appendChild(b); } catch (e) { ancErr = e.name; }
                out.preInsertErrs = [docInsErr, ancErr];

                // Node ctor prototype chain: Node -> EventTarget
                out.nodeCtorProto = Object.getPrototypeOf(Node) === EventTarget;

                // createElement('f:oo') has null prefix & localName 'f:oo'; createElementNS('...xhtml', 'foo:span') is HTMLSpanElement
                const colonEl = document.createElement('f:oo');
                out.colonCreateEl = [colonEl.prefix, colonEl.localName, colonEl.tagName];
                const pfxSpan = document.createElementNS('http://www.w3.org/1999/xhtml', 'foo:span');
                out.pfxHtmlSpan = [pfxSpan instanceof HTMLSpanElement, pfxSpan.prefix, pfxSpan.localName];

                // XML Document nodeName preserves case (matches tagName)
                const xmlDoc = document.implementation.createDocument(null, 'root', null);
                const xmlChild = xmlDoc.createElement('i');
                out.xmlNodeName = [xmlChild.tagName, xmlChild.nodeName];

                // Selector arg count + :invalid on <form> + closest(':invalid')
                let qsNoArg = false;
                try { document.querySelector(); } catch (e) { qsNoArg = e instanceof TypeError; }
                out.qsNoArg = qsNoArg;
                const req = document.getElementById('req');
                const form = document.getElementById('f');
                out.formInvalidClosest = form.matches(':invalid') && req.closest(':invalid') === req
                    && form.closest(':invalid') === form;

                // DocumentFragment atomic insertion (all children inserted before script reactions)
                const frag = document.createDocumentFragment();
                const s1 = document.createElement('span');
                s1.id = 'f1';
                const s2 = document.createElement('span');
                s2.id = 'f2';
                frag.append(s1, s2);
                const target = document.createElement('div');
                document.body.appendChild(target);
                target.appendChild(frag);
                out.fragChildren = Array.from(target.children).map((x) => x.id);

                return JSON.stringify(out);
            }"#,
            None,
            &[],
            true,
            false,
        )
        .await
        .expect("phase6d eval failed");
    let v: serde_json::Value = serde_json::from_str(res.value.unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["moveBeforeRetUndef"], true, "{v}");
    assert_eq!(v["moveBeforeMoved"], true, "{v}");
    assert_eq!(v["ceMoveLog"], serde_json::json!(["move:true"]), "{v}");
    assert_eq!(
        v["preInsertErrs"],
        serde_json::json!(["HierarchyRequestError", "HierarchyRequestError"]),
        "{v}"
    );
    assert_eq!(v["nodeCtorProto"], true, "{v}");
    assert_eq!(
        v["colonCreateEl"],
        serde_json::json!([null, "f:oo", "F:OO"]),
        "{v}"
    );
    assert_eq!(
        v["pfxHtmlSpan"],
        serde_json::json!([true, "foo", "span"]),
        "{v}"
    );
    assert_eq!(v["xmlNodeName"], serde_json::json!(["i", "i"]), "{v}");
    assert_eq!(v["qsNoArg"], true, "{v}");
    assert_eq!(v["formInvalidClosest"], true, "{v}");
    assert_eq!(v["fragChildren"], serde_json::json!(["f1", "f2"]), "{v}");
}
