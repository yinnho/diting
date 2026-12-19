//! Regression tests for Wave 2B (Phase 7B):
//! - Cluster 1: `IntersectionObserver` (dedup without spurious burst duplicates,
//!   implicit root layout viewport, `rootBounds` with `rootMargin`, `scrollMargin`,
//!   detached targets, `root == target`, `display: none`).
//! - Cluster 7: `ResizeObserver` (real box-model `contentRect`, `borderBoxSize`,
//!   `contentBoxSize`, `devicePixelContentBoxSize`, `writing-mode`, `options.box`
//!   enum validation & re-observe override, prototype getters + cached frozen arrays,
//!   SVG / non-replaced inline, single initial delivery).
//! - Cluster 9: `css/cssom-view` `scrollIntoView` (layout viewport, Shadow DOM
//!   flat-tree walk, `container: "nearest"`, `position: fixed` barrier,
//!   `scroll-margin-*`, `writing-mode`/RTL axes, no-layout-box scroll no-op).
//! - Cluster 11: `css/cssom-view` `GeometryUtils` (`getBoxQuads`,
//!   `convertQuadFromNode`, `convertRectFromNode`, `convertPointFromNode` on
//!   `Element`, `Text`, and `Document`).
//! - Cluster 12: `css/cssom-view` `MediaQueryList` & `matchMedia` (CSSOM
//!   serialization, prototype `onchange`, nullable/handleEvent `addListener`/
//!   `removeListener` + `EventTarget` interop, two-pass flush, iframe resize).

use super::common::setup_runtime;

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn phase7b_cluster1_intersection_observer_spec_semantics() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><head><style>
            html, body { margin: 0; padding: 0; }
            #scroller { width: 200px; height: 200px; overflow: auto; }
            #spacer { height: 260px; }
            #target { width: 100px; height: 100px; }
            #vis { width: 80px; height: 80px; }
        </style></head><body>
            <div id="vis"></div>
            <div id="scroller"><div id="spacer"></div><div id="target"></div></div>
        </body></html>"#,
    );
    let res = rt
        .call_function_on_remote(
            r#"async () => {
                const out = {};
                const raf2 = () => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));

                // 1. No spurious duplicate burst notifications even after unrelated DOM mutations
                const vis = document.getElementById('vis');
                const entries1 = [];
                const io1 = new IntersectionObserver(e => entries1.push(...e), {
                    rootMargin: '10px 20px 30px 40px'
                });
                io1.observe(vis);
                await raf2();
                const dummy = document.createElement('div');
                document.body.appendChild(dummy);
                await new Promise(r => setTimeout(r, 180));
                out.singleDeliveryCount = entries1.length;

                // 2. Implicit root uses layout viewport (clientWidth/clientHeight) and
                //    rootBounds includes rootMargin expansion
                const e0 = entries1[0];
                const vw = document.documentElement.clientWidth;
                const vh = document.documentElement.clientHeight;
                out.rootBoundsMatchesExpandedViewport = !!e0 && !!e0.rootBounds &&
                    e0.rootBounds.left === -40 &&
                    e0.rootBounds.top === -10 &&
                    e0.rootBounds.width === vw + 60 &&
                    e0.rootBounds.height === vh + 40;
                io1.disconnect();

                // 3. scrollMargin expands clipping scroll container rect
                const target = document.getElementById('target');
                const entriesNoSm = [];
                const ioNoSm = new IntersectionObserver(e => entriesNoSm.push(...e));
                ioNoSm.observe(target);
                await raf2();
                out.withoutScrollMargin = entriesNoSm.length === 1 && entriesNoSm[0].isIntersecting === false;
                ioNoSm.disconnect();

                const entriesSm = [];
                const ioSm = new IntersectionObserver(e => entriesSm.push(...e), {
                    scrollMargin: '100px'
                });
                ioSm.observe(target);
                await raf2();
                out.withScrollMargin = entriesSm.length === 1 && entriesSm[0].isIntersecting === true;
                ioSm.disconnect();

                // 4. Detached target skips initial notification until connected
                const detached = document.createElement('div');
                detached.style.width = '50px';
                detached.style.height = '50px';
                const entriesDet = [];
                const ioDet = new IntersectionObserver(e => entriesDet.push(...e));
                ioDet.observe(detached);
                await raf2();
                out.detachedSkippedInitial = entriesDet.length === 0;
                document.body.appendChild(detached);
                await raf2();
                out.connectedEmits = entriesDet.length === 1 && entriesDet[0].isIntersecting === true;
                ioDet.disconnect();

                // 5. root === target is non-intersecting per W3C IO spec
                const scroller = document.getElementById('scroller');
                const entriesSelf = [];
                const ioSelf = new IntersectionObserver(e => entriesSelf.push(...e), { root: scroller });
                ioSelf.observe(scroller);
                await raf2();
                out.rootIsTargetNonIntersecting = entriesSelf.length === 1 &&
                    entriesSelf[0].isIntersecting === false &&
                    entriesSelf[0].intersectionRatio === 0;
                ioSelf.disconnect();

                return out;
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v = res.value.unwrap();
    assert_eq!(v["singleDeliveryCount"], 1, "no burst duplicates: {v}");
    assert_eq!(v["rootBoundsMatchesExpandedViewport"], true, "{v}");
    assert_eq!(v["withoutScrollMargin"], true, "{v}");
    assert_eq!(v["withScrollMargin"], true, "{v}");
    assert_eq!(v["detachedSkippedInitial"], true, "{v}");
    assert_eq!(v["connectedEmits"], true, "{v}");
    assert_eq!(v["rootIsTargetNonIntersecting"], true, "{v}");
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn phase7b_cluster7_resize_observer_box_model_and_entries() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><head><style>
            html, body { margin: 0; padding: 0; }
            #box {
                width: 100px; height: 60px;
                padding: 10px 12px 14px 16px;
                border: 4px solid black;
                margin: 25px;
            }
            #vert {
                writing-mode: vertical-rl;
                width: 80px; height: 150px;
                padding: 5px;
            }
            #inl { display: inline; }
        </style></head><body>
            <div id="box"></div>
            <div id="vert"></div>
            <span id="inl">inline text</span>
        </body></html>"#,
    );
    let res = rt
        .call_function_on_remote(
            r#"async () => {
                const out = {};
                const raf2 = () => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));

                // 1. Prototype getters, instanceof, DOMRectReadOnly, cached frozen arrays
                const box = document.getElementById('box');
                const got = [];
                const ro = new ResizeObserver(entries => got.push(...entries));
                ro.observe(box);
                await raf2();
                await new Promise(r => setTimeout(r, 160));
                out.singleInitialDelivery = got.length === 1;
                const e = got[0];
                out.instanceofEntry = e instanceof ResizeObserverEntry;
                out.noOwnDataProps = Object.getOwnPropertyNames(e).length === 0;
                out.protoHasGetters = typeof Object.getOwnPropertyDescriptor(ResizeObserverEntry.prototype, 'contentRect')?.get === 'function' &&
                    typeof Object.getOwnPropertyDescriptor(ResizeObserverEntry.prototype, 'borderBoxSize')?.get === 'function';
                out.contentRectIsReadOnly = e.contentRect instanceof DOMRectReadOnly;
                out.arraysCachedAndFrozen = e.borderBoxSize === e.borderBoxSize &&
                    e.contentBoxSize === e.contentBoxSize &&
                    e.devicePixelContentBoxSize === e.devicePixelContentBoxSize &&
                    Object.isFrozen(e.borderBoxSize) &&
                    e.borderBoxSize[0] instanceof ResizeObserverSize;

                // 2. Real box-model dimensions (contentRect x/y = paddingLeft/paddingTop, NOT viewport offset)
                out.contentRectBoxModel = {
                    x: e.contentRect.x,
                    y: e.contentRect.y,
                    w: e.contentRect.width,
                    h: e.contentRect.height,
                    r: e.contentRect.right,
                    b: e.contentRect.bottom,
                };
                out.borderBoxSize = {
                    inlineSize: e.borderBoxSize[0].inlineSize,
                    blockSize: e.borderBoxSize[0].blockSize,
                };
                out.contentBoxSize = {
                    inlineSize: e.contentBoxSize[0].inlineSize,
                    blockSize: e.contentBoxSize[0].blockSize,
                };
                out.dpContentBox = {
                    inlineSize: e.devicePixelContentBoxSize[0].inlineSize,
                    blockSize: e.devicePixelContentBoxSize[0].blockSize,
                };

                // 3. Invalid options.box throws TypeError
                let badBoxThrew = false;
                try { ro.observe(box, { box: 'margin-box' }); } catch (err) { badBoxThrew = err instanceof TypeError; }
                out.badBoxThrew = badBoxThrew;

                // 4. Re-observe with border-box overrides mode and notifies on border change
                ro.observe(box, { box: 'border-box' });
                await raf2();
                const afterReobserve = got.length;
                box.style.borderWidth = '8px';
                await raf2();
                out.reobserveBorderBoxNotified = got.length > afterReobserve &&
                    got[got.length - 1].borderBoxSize[0].inlineSize === 144;
                ro.disconnect();

                // 5. writing-mode: vertical-rl swaps physical width/height into blockSize/inlineSize
                const vert = document.getElementById('vert');
                const vEntries = [];
                const roV = new ResizeObserver(es => vEntries.push(...es));
                roV.observe(vert);
                await raf2();
                out.verticalWritingMode = vEntries.length === 1 &&
                    vEntries[0].contentBoxSize[0].inlineSize === 150 &&
                    vEntries[0].contentBoxSize[0].blockSize === 80;
                roV.disconnect();

                // 6. Non-replaced inline element reports 0x0
                const inl = document.getElementById('inl');
                const iEntries = [];
                const roI = new ResizeObserver(es => iEntries.push(...es));
                roI.observe(inl);
                await raf2();
                out.inlineZero = iEntries.length === 1 &&
                    iEntries[0].contentRect.width === 0 &&
                    iEntries[0].contentRect.height === 0;
                roI.disconnect();

                return out;
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v = res.value.unwrap();
    assert_eq!(v["singleInitialDelivery"], true, "{v}");
    assert_eq!(v["instanceofEntry"], true, "{v}");
    assert_eq!(v["noOwnDataProps"], true, "{v}");
    assert_eq!(v["protoHasGetters"], true, "{v}");
    assert_eq!(v["contentRectIsReadOnly"], true, "{v}");
    assert_eq!(v["arraysCachedAndFrozen"], true, "{v}");
    assert_eq!(
        v["contentRectBoxModel"],
        serde_json::json!({ "x": 16, "y": 10, "w": 100, "h": 60, "r": 116, "b": 70 }),
        "{v}"
    );
    assert_eq!(
        v["borderBoxSize"],
        serde_json::json!({ "inlineSize": 136, "blockSize": 92 }),
        "{v}"
    );
    assert_eq!(
        v["contentBoxSize"],
        serde_json::json!({ "inlineSize": 100, "blockSize": 60 }),
        "{v}"
    );
    assert_eq!(v["badBoxThrew"], true, "{v}");
    assert_eq!(v["reobserveBorderBoxNotified"], true, "{v}");
    assert_eq!(v["verticalWritingMode"], true, "{v}");
    assert_eq!(v["inlineZero"], true, "{v}");
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn phase7b_cluster9_scroll_into_view_and_no_layout_box() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><head><style>
            html, body { margin: 0; padding: 0; }
            #outer { width: 300px; height: 200px; overflow: auto; }
            #inner { width: 250px; height: 150px; overflow: auto; margin-top: 400px; }
            #child { width: 50px; height: 50px; margin-top: 300px; scroll-margin-top: 20px; }
            #fixedWrap { position: fixed; top: 10px; left: 10px; width: 100px; height: 100px; }
            #fixedChild { width: 40px; height: 40px; }
            #hidden { display: none; width: 100px; height: 100px; overflow: auto; }
            #rtlBox { width: 200px; height: 100px; overflow: auto; direction: rtl; }
            #rtlInner { width: 600px; height: 50px; }
            #pageFiller { height: 2000px; }
        </style></head><body>
            <div id="outer"><div id="inner"><div id="child"></div><div style="height: 400px"></div></div></div>
            <div id="fixedWrap"><div id="fixedChild"></div></div>
            <div id="hidden"><div style="height: 500px"></div></div>
            <div id="rtlBox"><div id="rtlInner"></div></div>
            <div id="shadowScroller" style="width: 200px; height: 120px; overflow: auto;">
                <div style="height: 250px"></div>
                <div id="shadowHost"></div>
                <div style="height: 200px"></div>
            </div>
            <div id="pageFiller"></div>
        </body></html>"#,
    );
    let res = rt
        .call_function_on_remote(
            r#"async () => {
                const out = {};

                // 1. container: "nearest" scrolls only inner scroller, not outer or window
                const outer = document.getElementById('outer');
                const inner = document.getElementById('inner');
                const child = document.getElementById('child');
                child.scrollIntoView({ block: 'start', container: 'nearest' });
                out.nearestOnlyScrolledInner = inner.scrollTop === 280 && outer.scrollTop === 0 && window.scrollY === 0;

                // 2. position: fixed barrier does not scroll window
                window.scrollTo(0, 500);
                const syBefore = window.scrollY;
                document.getElementById('fixedChild').scrollIntoView({ block: 'start' });
                out.fixedBarrierKeptWindowScroll = window.scrollY === syBefore;
                window.scrollTo(0, 0);

                // 3. Shadow DOM flat-tree walk scrolls light-DOM ancestor scroller across shadow boundary
                const shadowScroller = document.getElementById('shadowScroller');
                const host = document.getElementById('shadowHost');
                const sr = host.attachShadow({ mode: 'open' });
                sr.innerHTML = '<div id="st" style="height: 40px"></div>';
                const st = sr.getElementById('st');
                st.scrollIntoView({ block: 'start', container: 'nearest' });
                out.shadowScrolledHost = shadowScroller.scrollTop === 250;

                // 4. RTL negative scrollLeft round-trip
                const rtl = document.getElementById('rtlBox');
                rtl.scrollLeft = -120;
                out.rtlNegativeScrollLeft = rtl.scrollLeft === -120;

                // 5. No-layout-box (display: none & disconnected) scroll is no-op
                const hidden = document.getElementById('hidden');
                hidden.scrollTop = 100;
                hidden.scrollTo(50, 100);
                const detached = document.createElement('div');
                detached.scrollTop = 50;
                out.noLayoutBoxNoOp = hidden.scrollTop === 0 && hidden.scrollLeft === 0 && detached.scrollTop === 0;

                return out;
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v = res.value.unwrap();
    assert_eq!(v["nearestOnlyScrolledInner"], true, "{v}");
    assert_eq!(v["fixedBarrierKeptWindowScroll"], true, "{v}");
    assert_eq!(v["shadowScrolledHost"], true, "{v}");
    assert_eq!(v["rtlNegativeScrollLeft"], true, "{v}");
    assert_eq!(v["noLayoutBoxNoOp"], true, "{v}");
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn phase7b_cluster11_geometry_utils_box_quads_and_conversions() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><head><style>
            html, body { margin: 0; padding: 0; }
            #parent {
                position: absolute; left: 50px; top: 40px;
                width: 200px; height: 150px;
                padding: 10px; border: 5px solid black;
            }
            #child {
                width: 80px; height: 60px;
                margin: 8px; border: 2px solid red; padding: 6px;
            }
            #gone { display: none; }
        </style></head><body>
            <div id="parent"><div id="child">hello</div></div>
            <div id="gone"></div>
        </body></html>"#,
    );
    let res = rt
        .call_function_on_remote(
            r#"async () => {
                const out = {};
                const parent = document.getElementById('parent');
                const child = document.getElementById('child');
                const text = child.firstChild;

                // 1. Mixin installed on Element, Text, Document prototypes
                out.hasMethods = ['getBoxQuads', 'convertQuadFromNode', 'convertRectFromNode', 'convertPointFromNode']
                    .every(m => typeof Element.prototype[m] === 'function' &&
                                typeof Text.prototype[m] === 'function' &&
                                typeof Document.prototype[m] === 'function');

                // 2. getBoxQuads box types on child (border/padding/content/margin)
                const qb = child.getBoxQuads({ box: 'border' })[0];
                const qp = child.getBoxQuads({ box: 'padding' })[0];
                const qc = child.getBoxQuads({ box: 'content' })[0];
                const qm = child.getBoxQuads({ box: 'margin' })[0];
                out.quadIsDOMQuad = qb instanceof DOMQuad;
                out.boxDeltas = {
                    borderW: qb.p2.x - qb.p1.x,
                    paddingInset: qp.p1.x - qb.p1.x,
                    contentInset: qc.p1.x - qp.p1.x,
                    marginOutset: qb.p1.x - qm.p1.x,
                    contentW: qc.p2.x - qc.p1.x,
                    contentH: qc.p4.y - qc.p1.y,
                };

                // 3. relativeTo parent border box
                const qRel = child.getBoxQuads({ box: 'border', relativeTo: parent })[0];
                // parent border(5) + padding(10) + child margin(8) = 23
                out.relToParent = { x: qRel.p1.x, y: qRel.p1.y };

                // 4. convertPointFromNode & convertRectFromNode & convertQuadFromNode
                const pt = parent.convertPointFromNode({ x: 0, y: 0 }, child, { fromBox: 'border', toBox: 'border' });
                out.convertedPoint = { isDOMPoint: pt instanceof DOMPoint, x: pt.x, y: pt.y };
                const cq = parent.convertRectFromNode({ x: 0, y: 0, width: 10, height: 20 }, child);
                out.convertedRect = { isDOMQuad: cq instanceof DOMQuad, x: cq.p1.x, w: cq.p2.x - cq.p1.x, h: cq.p4.y - cq.p1.y };

                // 5. Text and Document getBoxQuads + display:none/disconnected return []
                const tq = text.getBoxQuads();
                const dq = document.getBoxQuads();
                out.textAndDocQuads = tq.length >= 1 && dq.length === 1 && dq[0].p2.x === document.documentElement.clientWidth;
                out.hiddenEmpty = document.getElementById('gone').getBoxQuads().length === 0 &&
                    document.createElement('div').getBoxQuads().length === 0;

                // 6. Invalid box enum throws TypeError
                let threw = false;
                try { child.getBoxQuads({ box: 'invalid-box' }); } catch (e) { threw = e instanceof TypeError; }
                out.invalidBoxThrew = threw;

                return out;
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v = res.value.unwrap();
    assert_eq!(v["hasMethods"], true, "{v}");
    assert_eq!(v["quadIsDOMQuad"], true, "{v}");
    assert_eq!(
        v["boxDeltas"],
        serde_json::json!({
            "borderW": 96,
            "paddingInset": 2,
            "contentInset": 6,
            "marginOutset": 8,
            "contentW": 80,
            "contentH": 60
        }),
        "{v}"
    );
    assert_eq!(
        v["relToParent"],
        serde_json::json!({ "x": 23, "y": 23 }),
        "{v}"
    );
    assert_eq!(
        v["convertedPoint"],
        serde_json::json!({ "isDOMPoint": true, "x": 23, "y": 23 }),
        "{v}"
    );
    assert_eq!(
        v["convertedRect"],
        serde_json::json!({ "isDOMQuad": true, "x": 23, "w": 10, "h": 20 }),
        "{v}"
    );
    assert_eq!(v["textAndDocQuads"], true, "{v}");
    assert_eq!(v["hiddenEmpty"], true, "{v}");
    assert_eq!(v["invalidBoxThrew"], true, "{v}");
}

#[tokio::test(flavor = "current_thread")]
async fn phase7b_cluster12_media_query_list_serialization_interop_and_iframe() {
    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    super::common::expose_priv_hooks(
        &mut rt,
        &[("__diting_setViewport", b"diting#g:setViewport")],
    );
    let res = rt
        .call_function_on_remote(
            r#"async () => {
                const out = {};
                const raf2 = () => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));

                // 1. CSSOM §6.7.2 serialization
                const bad = matchMedia('::');
                const badNot = matchMedia('not ::');
                const allDrop = matchMedia('(max-width: 199px), all and (min-width: 200px)');
                out.serialization = {
                    badMedia: bad.media,
                    badMatches: bad.matches,
                    badNotMedia: badNot.media,
                    badNotMatches: badNot.matches,
                    allDropMedia: allDrop.media,
                    emptyMedia: matchMedia('').media,
                    allOnlyMedia: matchMedia('ALL').media,
                };

                // 2. onchange is a prototype accessor, NOT an own data property
                const m = matchMedia('(min-width: 100px)');
                out.onchangeOnProto = Object.getOwnPropertyDescriptor(m, 'onchange') === undefined &&
                    typeof Object.getOwnPropertyDescriptor(MediaQueryList.prototype, 'onchange')?.get === 'function' &&
                    typeof Object.getOwnPropertyDescriptor(MediaQueryList.prototype, 'onchange')?.set === 'function' &&
                    m.onchange === null;

                // 3. addListener/removeListener null/undefined no-op + handleEvent + EventTarget interop
                m.addListener(null);
                m.addListener(undefined);
                m.removeListener(null);
                m.removeListener(undefined);
                let handleLookups = 0;
                const calls = [];
                const objLsn = {
                    get handleEvent() {
                        handleLookups++;
                        return (ev) => calls.push('obj:' + ev.type);
                    }
                };
                m.addListener(objLsn);
                m.addEventListener('change', objLsn); // deduplicates with addListener
                m.addEventListener('change', () => calls.push('capture'), true); // capture runs first
                m.dispatchEvent(new Event('change'));
                out.interopOrder = calls.slice();
                out.handleLookups = handleLookups;
                m.removeEventListener('change', objLsn); // removes listener added via addListener
                calls.length = 0;
                m.dispatchEvent(new Event('change'));
                out.afterRemoveEventListener = calls.slice();

                // 4. Two-pass flush: otherMql.matches is already updated inside first change listener
                __diting_setViewport(1000, 600);
                const m1 = matchMedia('(max-width: 500px)');
                const m2 = matchMedia('(max-width: 500px)');
                let bothAgreedInHandler = null;
                let eventCount = 0;
                const check = (e) => {
                    eventCount++;
                    if (bothAgreedInHandler === null) {
                        bothAgreedInHandler = (m1.matches === m2.matches && e.matches === true && e instanceof MediaQueryListEvent);
                    }
                };
                m1.addListener(check);
                m2.addListener(check);
                __diting_setViewport(400, 600);
                out.twoPass = { bothAgreedInHandler, eventCount };
                __diting_setViewport(1280, 720);

                // 5. Iframe resize triggers change event via rAF in MQL creation order
                const iframe = document.createElement('iframe');
                iframe.srcdoc = '';
                iframe.width = '100';
                iframe.height = '100';
                iframe.style.border = 'none';
                document.body.appendChild(iframe);
                await new Promise(r => setTimeout(r, 30));
                const im1 = iframe.contentWindow.matchMedia('(min-width: 200px)');
                const im2 = iframe.contentWindow.matchMedia('(min-width: 200px)');
                const iframeOrder = [];
                const initialMatches = im1.matches;
                im2.addListener((e) => iframeOrder.push('im2:' + e.matches));
                im1.addListener((e) => iframeOrder.push('im1:' + e.matches));
                iframe.width = '250';
                await raf2();
                out.iframeResize = { initialMatches, finalMatches: im1.matches, iframeOrder };

                return out;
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
        v["serialization"],
        serde_json::json!({
            "badMedia": "not all",
            "badMatches": false,
            "badNotMedia": "not all",
            "badNotMatches": false,
            "allDropMedia": "(max-width: 199px), (min-width: 200px)",
            "emptyMedia": "",
            "allOnlyMedia": "all"
        }),
        "{v}"
    );
    assert_eq!(v["onchangeOnProto"], true, "{v}");
    assert_eq!(
        v["interopOrder"],
        serde_json::json!(["capture", "obj:change"]),
        "{v}"
    );
    assert_eq!(v["handleLookups"], 1, "{v}");
    assert_eq!(
        v["afterRemoveEventListener"],
        serde_json::json!(["capture"]),
        "{v}"
    );
    assert_eq!(
        v["twoPass"],
        serde_json::json!({ "bothAgreedInHandler": true, "eventCount": 2 }),
        "{v}"
    );
    assert_eq!(
        v["iframeResize"],
        serde_json::json!({
            "initialMatches": false,
            "finalMatches": true,
            "iframeOrder": ["im1:true", "im2:true"]
        }),
        "{v}"
    );
}
