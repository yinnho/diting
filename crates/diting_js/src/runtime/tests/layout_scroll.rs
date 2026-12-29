//! 滚动与视口：scroller 级联/overflow 传播/scrollend/sticky
use super::common::setup_runtime;

#[tokio::test(flavor = "current_thread")]
async fn test_element_scroll_offsets_and_scroll_event_coalescing() {
    // Upstream 29e20ae + 1c7402d + CSSOM View §4.4: scrollTop/scrollLeft
    // round-trip, direct assignment fires a scroll event (only on change),
    // multiple synchronous scroll operations in the same frame coalesce to
    // one scroll event, and a subsequent frame's scroll fires another.
    let mut rt = setup_runtime("<html><body></body></html>");
    let script = r#"async () => {
            const el = document.createElement('div');
            document.body.appendChild(el);
            let events = 0;
            el.addEventListener('scroll', () => events++);
            el.scrollTop = 100;          // changed -> schedules coalesced event
            el.scrollTop = 100;          // unchanged -> no event
            el.scrollTo(0, 250);         // coalesces into same frame's event
            el.scrollBy({ left: 30, top: 50 });
            el.scroll(0, -5);            // clamps both axes back to 0
            const offsets = [el.scrollTop, el.scrollLeft];
            await new Promise(r => setTimeout(r, 10));
            const afterFrame1 = events;
            el.scrollTop = 40;           // new frame -> 2nd event
            await new Promise(r => setTimeout(r, 10));
            return [offsets, afterFrame1, events];
        }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    assert_eq!(result.value.unwrap(), serde_json::json!([[0, 0], 1, 2]));
}

#[tokio::test(flavor = "current_thread")]
async fn test_window_scroll_moves_page_offset_shared_with_scrolling_element() {
    // Upstream f6ca133: window scroll methods move the page offset stored
    // on the scrolling element; scrollX/scrollY/pageXOffset/pageYOffset are
    // views of it, and a window scroll reaches document AND window listeners.
    // Tall page: the root scroller clamps to the real scroll range now, so
    // the offsets below must stay inside it to actually move.
    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><body><div id="d"></div><div style="height:5000px"></div><div style="width:5000px;height:1px"></div></body></html>"#,
    );
    let script = r#"async () => {
            const isDocEl = document.scrollingElement === document.documentElement;
            window.scrollTo(0, 500);
            const afterTo = [window.scrollX, window.scrollY];
            window.scrollBy(0, 200);
            const afterBy = [window.pageXOffset, window.pageYOffset];
            window.scrollTo({ left: 10, top: 40 });
            const afterOptions = [window.scrollX, window.scrollY];
            window.scrollTo(0, -100);
            const afterClamp = window.scrollY;
            document.scrollingElement.scrollTop = 90;
            const viaWindow = window.scrollY;
            let win = 0, doc = 0;
            window.addEventListener('scroll', () => win++);
            document.addEventListener('scroll', () => doc++);
            window.scrollBy(0, 400);
            await new Promise(r => setTimeout(r, 10));
            // Multiple synchronous viewport scroll ops in one frame coalesce
            // into one bubbling scroll event at document reaching window.
            return [isDocEl, afterTo, afterBy, afterOptions, afterClamp, viaWindow, win, doc, window.scrollY];
        }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!([true, [0, 500], [0, 700], [10, 40], 0, 90, 1, 1, 490])
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_scrollend_fires_after_scroll_completes_and_not_without_translation() {
    // Blitz#354: scrollend trails scroll once scrolling finishes (same
    // tick here — our scrolls are instant) and, unlike scroll, bubbles —
    // so the element scrollend reaches document AND window listeners up
    // the chain (as in Chrome, via the M3 native core's document →
    // window path edge), while the window-path fire adds one more at
    // each. The negative clause holds too: a scroll op that translated
    // nothing fires neither scroll nor scrollend. Tall page so the
    // window scroll has a real range to move in (the root scroller
    // clamps to it now).
    let mut rt = setup_runtime("<html><body><div style=\"height:5000px\"></div></body></html>");
    let script = r#"async () => {
            const el = document.createElement('div');
            document.body.appendChild(el);
            let se = 0, wse = 0, dse = 0;
            el.addEventListener('scrollend', () => se++);
            window.addEventListener('scrollend', () => wse++);
            document.addEventListener('scrollend', () => dse++);
            el.scrollTop = 100;       // moved -> element scrollend (does not bubble per CSSOM-View)
            el.scrollTo(0, 100);      // same position -> no move -> nothing
            window.scrollTo(0, 400);  // moved -> document scrollend bubbles to window
            window.scrollTo(0, 400);  // same position -> no move -> nothing
            await new Promise(r => setTimeout(r, 10));
            return [se, wse, dse];
        }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    assert_eq!(result.value.unwrap(), serde_json::json!([1, 1, 1]));
}

#[tokio::test(flavor = "current_thread")]
async fn test_focus_and_scrollintoview_move_viewport() {
    // #215 (obscura #1133): focus() implies scrollIntoView
    // nearest/nearest, and explicit scrollIntoView modes align the box
    // in the scrollport. Tall page so the root scroller has a real range.
    let mut rt = setup_runtime(
        r#"<html><body><div style="height:4000px"></div><input id="f"><div style="height:6000px"></div></body></html>"#,
    );
    let script = r#"async () => {
            const f = document.getElementById('f');
            f.focus();
            const r1 = f.getBoundingClientRect();
            const nearestBottom = Math.abs(r1.bottom - innerHeight) < 2;
            f.scrollIntoView({block: 'center'});
            const r2 = f.getBoundingClientRect();
            const centered = Math.abs((r2.top + r2.bottom) / 2 - innerHeight / 2) < 2;
            f.scrollIntoView(true);
            const r3 = f.getBoundingClientRect();
            const atTop = Math.abs(r3.top) < 2;
            f.scrollIntoView(false);
            const r4 = f.getBoundingClientRect();
            const atBottom = Math.abs(r4.bottom - innerHeight) < 2;
            window.scrollTo(0, 0);
            f.blur();
            f.focus({preventScroll: true});
            const afterPrevent = window.scrollY;
            f.blur();
            f.focus();
            const afterRefocus = window.scrollY;
            return [nearestBottom, centered, atTop, atBottom, afterPrevent, afterRefocus > 0];
        }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!([true, true, true, true, 0, true]),
        "focus scrolls nearest, block:center/start/end align, preventScroll opts out, refocus scrolls again"
    );
}

#[tokio::test(flavor = "current_thread")]
#[cfg(feature = "screenshot")]
async fn test_root_scroll_mirrors_to_native_band_paint_state() {
    // AginxOS P0 + CSSOM View Quirks vs Standards: the CDP band painter reads
    // the root scroll offset from JsState. window.scrollTo and writes to the
    // mode-appropriate scrollingElement (documentElement in Standards Mode,
    // body in Quirks Mode) must land in that one native pair while the
    // non-scrolling partner stays at 0.
    let mut rt_std = setup_runtime(
        r#"<!DOCTYPE html><html><body><div style="height:5000px"></div><div style="width:5000px;height:1px"></div></body></html>"#,
    );
    let script_std = r#"async () => {
            window.scrollTo(0, 300);
            document.documentElement.scrollLeft = 20;
            document.documentElement.scrollTop = 1000;
            document.body.scrollTop = 500;   // standards mode: body does not scroll viewport
            await new Promise(r => setTimeout(r, 10));
            return [
                window.scrollY,
                document.documentElement.scrollTop,
                document.body.scrollTop,
            ];
        }"#;
    let res_std = rt_std
        .call_function_on_remote(script_std, None, &[], true, true)
        .await
        .unwrap();
    assert_eq!(res_std.value.unwrap(), serde_json::json!([1000, 1000, 0]));
    let (sx, sy) = rt_std.with_state(|st| st.scroll_offset);
    assert_eq!((sx, sy), (20.0, 1000.0));

    let mut rt_quirks = setup_runtime(
        r#"<html><body><div style="height:5000px"></div><div style="width:5000px;height:1px"></div></body></html>"#,
    );
    let script_quirks = r#"async () => {
            window.scrollTo(0, 300);
            document.body.scrollLeft = 20;
            document.body.scrollTop = 1000;
            document.documentElement.scrollTop = 500; // quirks mode: html does not scroll viewport
            await new Promise(r => setTimeout(r, 10));
            return [
                window.scrollY,
                document.body.scrollTop,
                document.documentElement.scrollTop,
            ];
        }"#;
    let res_quirks = rt_quirks
        .call_function_on_remote(script_quirks, None, &[], true, true)
        .await
        .unwrap();
    assert_eq!(
        res_quirks.value.unwrap(),
        serde_json::json!([1000, 1000, 0])
    );
    let (qx, qy) = rt_quirks.with_state(|st| st.scroll_offset);
    assert_eq!((qx, qy), (20.0, 1000.0));
}

#[tokio::test(flavor = "current_thread")]
#[cfg(feature = "screenshot")]
async fn test_sticky_with_z_index_outranks_later_static_content() {
    // #434 second half: a sticky with an explicit z-index joins the
    // hoisted positive band. On uv-docs (mkdocs-material) the stuck
    // .md-header carries z-index:4 while a later static .md-container
    // spans the whole scroll — before sticky counted as positioned, the
    // header ranked static (level 0) and lost both paint and hit order
    // to that sibling. (Cross-level ordering vs an absolute overlay
    // parented at the ICB stays out of scope: per-parent bands are the
    // engine's documented approximation.)
    let mut rt = setup_runtime(
        r#"<html><body><div id="head" style="position:sticky; top:0; height:40px; background:#ccc; z-index:4">H</div><div id="tall" style="height:4000px; background:#eee">filler</div></body></html>"#,
    );
    let script = r#"async () => {
            window.scrollTo(0, 300);
            await new Promise(r => setTimeout(r, 10));
            const pick = (y) => {
                const el = document.elementFromPoint(10, y);
                return el ? (el.id || el.tagName) : 'null';
            };
            const stack = document.elementsFromPoint(10, 5)
                .slice(0, 2).map(el => el.id || el.tagName);
            const out = [pick(5), pick(45), stack];
            window.scrollTo(0, 0);
            return out;
        }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!(["head", "tall", ["head", "tall"]]),
        "stuck z:4 header owns its band; past the band the static sibling answers again"
    );
}

#[tokio::test(flavor = "current_thread")]
#[cfg(feature = "screenshot")]
async fn test_sticky_header_stops_at_containing_block_end() {
    // #434: the sticky shift clamps to the containing block — a 40px
    // header inside a 200px wrap never scrolls past wrap.bottom - 40,
    // however deep the document scrolls.
    let mut rt = setup_runtime(
        r#"<html><body><div id="wrap" style="height:200px"><div id="head" style="position:sticky; top:0; height:40px; background:#ccc">H</div></div><div style="height:4000px"></div></body></html>"#,
    );
    let script = r#"async () => {
            const head = document.getElementById('head');
            const wrap = document.getElementById('wrap');
            window.scrollTo(0, 300);
            await new Promise(r => setTimeout(r, 10));
            const stuck = head.getBoundingClientRect().top;
            const stop = wrap.getBoundingClientRect().top + wrap.getBoundingClientRect().height - 40;
            return [Math.abs(stuck - stop) < 0.5, stuck];
        }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let value = result.value.unwrap();
    assert_eq!(
        value.as_array().unwrap().first().unwrap(),
        &serde_json::json!(true),
        "stuck top == wrap.bottom - 40 (raw value: {value})"
    );
}

#[tokio::test(flavor = "current_thread")]
#[cfg(feature = "screenshot")]
async fn test_element_scroller_clamps_and_shifts_descendant_gbcr() {
    // sticky v2: an overflow:auto element is a real scroll container.
    // scrollTop clamps to extent-client (1000-200), the write mirrors
    // into the native scroll table, and the child's gBCR travels by
    // exactly the scroll — gBCR and paint read the same shift map.
    let mut rt = setup_runtime(
        r#"<html><body><div id="box" style="height:200px; overflow:auto; margin:0; padding:0; border:none"><div id="kid" style="height:1000px">x</div></div></body></html>"#,
    );
    let script = r#"async () => {
            const box = document.getElementById('box');
            const kid = document.getElementById('kid');
            const before = kid.getBoundingClientRect().top;
            box.scrollTop = 99999;
            await new Promise(r => setTimeout(r, 10));
            const after = kid.getBoundingClientRect().top;
            const sh = box.scrollHeight;
            return [box.scrollTop, Math.round(before - after), sh >= 1000 && sh <= 1016];
        }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!([800, 800, true]),
        "clamped to extent-client, child gBCR drops by the scroll, scrollHeight reflects content"
    );
}

#[tokio::test(flavor = "current_thread")]
#[cfg(feature = "screenshot")]
async fn test_nested_element_scrollers_compose_shifts() {
    // Two stacked scrollers: outer=100 shifts the inner BOX (and its
    // subtree) by -100; inner=50 shifts the leaf another -50. The
    // nearest-source base telescopes, so the leaf's gBCR drop is the
    // SUM, 150 — outer's later write must not clobber inner's more
    // specific descendant shift.
    let mut rt = setup_runtime(
        r#"<html><body><div id="outer" style="height:200px; overflow:auto; margin:0; padding:0; border:none"><div id="spacer" style="height:500px"></div><div id="inner" style="height:150px; overflow:auto; margin:0; padding:0; border:none"><div id="leaf" style="height:600px">L</div></div></div></body></html>"#,
    );
    let script = r#"async () => {
            const outer = document.getElementById('outer');
            const inner = document.getElementById('inner');
            const leaf = document.getElementById('leaf');
            const before = leaf.getBoundingClientRect().top;
            outer.scrollTop = 100;
            inner.scrollTop = 50;
            await new Promise(r => setTimeout(r, 10));
            const after = leaf.getBoundingClientRect().top;
            return [outer.scrollTop, inner.scrollTop, Math.round(before - after)];
        }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!([100, 50, 150]),
        "both writes round-trip clamped, leaf drop = outer + inner"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_intersection_observer_drives_infinite_scroll_to_completion() {
    // Infinite-scroll sentinel pattern: each batch of 10 cards (100px tall)
    // pushes #sentinel below the 800px viewport so IO transitions to
    // isIntersecting=false; scrolling down brings #sentinel back into view,
    // firing isIntersecting=true for the next batch until MAX=30.
    let mut rt = setup_runtime(
        "<html><body style='margin:0'><div id=feed></div><div id=sentinel style='height:20px'></div></body></html>",
    );
    let script = r#"async () => {
            const feed = document.getElementById('feed');
            const sentinel = document.getElementById('sentinel');
            let loaded = 0;
            const BATCH = 10, MAX = 30;
            const cardH = Math.max(200, Math.ceil(window.innerHeight / 4));
            const io = new IntersectionObserver((entries) => {
                for (const e of entries) {
                    if (e.isIntersecting && loaded < MAX) {
                        for (let i = 0; i < BATCH && loaded < MAX; i++) {
                            const card = document.createElement('div');
                            card.className = 'card';
                            card.style.height = cardH + 'px';
                            feed.appendChild(card);
                            loaded++;
                        }
                        if (loaded >= MAX) { io.disconnect(); window.__done = 'io:' + loaded; }
                    }
                }
            });
            io.observe(sentinel);
            for (let k = 0; k < 20 && !window.__done; k++) {
                await new Promise(r => requestAnimationFrame(() => setTimeout(r, 15)));
                if (!window.__done) {
                    const y = Math.max(0, loaded * cardH - Math.floor(window.innerHeight / 2));
                    window.scrollTo(0, y);
                }
            }
            return [loaded, String(window.__done || '')];
        }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    assert_eq!(result.value.unwrap(), serde_json::json!([30, "io:30"]));
}

#[cfg(feature = "screenshot")]
#[test]
fn test_scroll_height_reports_overflow_extent_not_own_box() {
    // blitz#444 family: scrollHeight must be the scrollable overflow
    // extent (union of the laid-out subtree), not the element's own box
    // height — otherwise scrollHeight - clientHeight is always 0 and
    // neither our wheel helper nor a page's lazy loader can detect
    // scrollability. client* keep the box contract; scroll* must move.
    let mut rt = setup_runtime(
        "<html><body><div id=\"box\" style=\"width:200px;height:100px;overflow:auto\"><div style=\"height:500px\"></div></div></body></html>",
    );
    let result = rt
        .evaluate(
            r#"
            const el = document.getElementById("box");
            return [el.scrollHeight, el.clientHeight,
                    el.scrollWidth, el.clientWidth,
                    el.scrollHeight - el.clientHeight > 0];
        "#,
        )
        .unwrap();
    let parts = result.as_array().expect("array result");
    assert_eq!(
        parts[0],
        serde_json::json!(500),
        "scrollHeight serves the descendant overflow extent, not 100"
    );
    assert_eq!(
        parts[1],
        serde_json::json!(100),
        "clientHeight stays the box"
    );
    assert_eq!(
        parts[2],
        serde_json::json!(185),
        "no horizontal overflow -> scrollWidth equals clientWidth (200 - 15px classic vertical bar)"
    );
    assert_eq!(parts[3], serde_json::json!(185));
    assert_eq!(
        parts[4],
        serde_json::json!(true),
        "scrollability is now detectable via scrollHeight - clientHeight"
    );
}

#[cfg(feature = "screenshot")]
#[test]
fn test_document_scroll_height_tracks_page_extent_with_viewport_floor() {
    // The document scrolling area must track real page extent (tall page
    // -> scrollHeight > innerHeight) and clamp UP to the viewport on
    // short pages — Chrome never lets the root scrolling area be smaller
    // than the window. clientHeight keeps the viewport contract either
    // way, so scrollHeight - clientHeight stays a working overflow probe.
    // 5000px, not 2000px: the stealth persona draws innerHeight from its
    // screen pool (a 4K panel gives 2080), so a "tall" page must be tall
    // against the largest plausible persona viewport, not just 800.
    let mut rt = setup_runtime("<html><body><div style=\"height:5000px\"></div></body></html>");
    let result = rt
        .evaluate(
            r#"
            return [document.documentElement.scrollHeight > innerHeight,
                    document.body.scrollHeight > innerHeight,
                    document.documentElement.scrollHeight >= document.body.scrollHeight];
        "#,
        )
        .unwrap();
    let parts = result.as_array().expect("array result");
    assert_eq!(
        parts[0],
        serde_json::json!(true),
        "documentElement.scrollHeight reports the real page extent"
    );
    assert_eq!(
        parts[1],
        serde_json::json!(true),
        "body.scrollHeight reports the real content extent"
    );
    assert_eq!(
        parts[2],
        serde_json::json!(true),
        "html extent contains the body extent"
    );

    let mut rt = setup_runtime("<!DOCTYPE html><html><body><p>short</p></body></html>");
    let result = rt
        .evaluate(
            r#"
            return [document.documentElement.scrollHeight === innerHeight,
                    document.documentElement.clientHeight === innerHeight,
                    document.body.clientHeight < innerHeight];
        "#,
        )
        .unwrap();
    let parts = result.as_array().expect("array result");
    assert_eq!(
        parts[0],
        serde_json::json!(true),
        "short page clamps the standards-mode root scrolling area up to the viewport"
    );
    assert_eq!(
        parts[1],
        serde_json::json!(true),
        "standards-mode documentElement.clientHeight keeps the viewport contract"
    );
    assert_eq!(
        parts[2],
        serde_json::json!(true),
        "standards-mode body.clientHeight tracks body content height"
    );

    let mut rt_q = setup_runtime("<html><body><p>short</p></body></html>");
    let res_q = rt_q
        .evaluate(
            r#"
            return [document.body.scrollHeight === innerHeight,
                    document.body.clientHeight === innerHeight,
                    document.documentElement.clientHeight < innerHeight];
        "#,
        )
        .unwrap();
    let qparts = res_q.as_array().expect("array result");
    assert_eq!(
        qparts[0],
        serde_json::json!(true),
        "short quirks-mode page clamps body.scrollHeight up to the viewport"
    );
    assert_eq!(
        qparts[1],
        serde_json::json!(true),
        "quirks-mode body.clientHeight keeps the viewport contract"
    );
    assert_eq!(
        qparts[2],
        serde_json::json!(true),
        "quirks-mode documentElement.clientHeight tracks root box height"
    );
}

#[cfg(feature = "screenshot")]
#[test]
fn test_body_overflow_hidden_propagates_to_viewport() {
    // css-overflow-3 §3.3 + Chromium: body's `overflow: hidden` propagates to
    // the viewport when html is visible — suppressing the classic viewport
    // scrollbar (`clientWidth === innerWidth`) and user wheel scrolling while
    // keeping full `scrollHeight` and programmatic `window.scrollTo`.
    let mut rt = setup_runtime(
        "<html><body style=\"overflow:hidden\"><div style=\"height:5000px\"></div></body></html>",
    );
    let result = rt
        .evaluate(
            r#"
            window.scrollTo(0, 1000);
            return [document.documentElement.clientWidth === innerWidth,
                    document.documentElement.scrollHeight > innerHeight,
                    window.scrollY === 1000,
                    document.body.scrollHeight > innerHeight];
        "#,
        )
        .unwrap();
    let parts = result.as_array().expect("array result");
    assert_eq!(
        parts[0],
        serde_json::json!(true),
        "propagated hidden suppresses the classic viewport scrollbar"
    );
    assert_eq!(
        parts[1],
        serde_json::json!(true),
        "scrollingElement.scrollHeight preserves content extent"
    );
    assert_eq!(
        parts[2],
        serde_json::json!(true),
        "programmatic window.scrollTo still scrolls a hidden viewport"
    );
    assert_eq!(
        parts[3],
        serde_json::json!(true),
        "body keeps its content extent (used overflow became visible)"
    );
}

#[cfg(feature = "screenshot")]
#[test]
fn test_html_overflow_hidden_collapses_scroll_range() {
    // Same propagation rule for html's own `overflow: hidden`: it applies to
    // the viewport, suppressing the classic viewport scrollbar while keeping
    // full `scrollHeight` and programmatic `window.scrollTo`.
    let mut rt = setup_runtime(
        "<html style=\"overflow:hidden\"><body><div style=\"height:5000px\"></div></body></html>",
    );
    let result = rt
        .evaluate(
            r#"
            window.scrollTo(0, 1000);
            return [document.documentElement.clientWidth === innerWidth,
                    document.documentElement.scrollHeight > innerHeight,
                    window.scrollY === 1000];
        "#,
        )
        .unwrap();
    let parts = result.as_array().expect("array result");
    assert_eq!(parts[0], serde_json::json!(true));
    assert_eq!(parts[1], serde_json::json!(true));
    assert_eq!(parts[2], serde_json::json!(true));
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn test_body_overflow_scroll_still_scrollable() {
    // Regression guard for the propagation fix: an explicit scrollable
    // value on body propagates too (viewport overflow = auto/scroll) and
    // the viewport must keep scrolling — the collapse only fires for
    // hidden/clip.
    let mut rt = setup_runtime(
        "<html><body style=\"overflow:scroll\"><div style=\"height:5000px\"></div></body></html>",
    );
    let result = rt
        .evaluate(
            r#"
            window.scrollTo(0, 1000);
            return [document.documentElement.scrollHeight > innerHeight,
                    window.scrollY === 1000];
        "#,
        )
        .unwrap();
    let parts = result.as_array().expect("array result");
    assert_eq!(parts[0], serde_json::json!(true));
    assert_eq!(
        parts[1],
        serde_json::json!(true),
        "propagated scroll keeps the viewport scrollable"
    );
}

#[cfg(feature = "screenshot")]
#[test]
fn test_bare_text_body_scroll_height_serves_text_extent() {
    // blitz#444's text-only residual: a body holding nothing but text
    // nodes has no element box past html/body — and those stretch to the
    // viewport — so the element walk sees no overflow and the page could
    // never scroll past its first screenful. The Text paint items carry
    // the true extent (wrap-model estimate, errs high); the root fold
    // lifts scrollHeight past innerHeight. 1000 chars at width 20 ≈ 9600
    // estimated px, safely above the largest persona viewport (2080).
    let html = format!(
        "<html><body style=\"width:20px;font-size:16px;line-height:20px\">{}</body></html>",
        "x".repeat(1000)
    );
    let mut rt = setup_runtime(&html);
    let result = rt
        .evaluate(
            r#"
            return [document.documentElement.scrollHeight > innerHeight,
                    document.body.scrollHeight > innerHeight,
                    document.documentElement.scrollHeight >= document.body.scrollHeight];
        "#,
        )
        .unwrap();
    let parts = result.as_array().expect("array result");
    assert_eq!(
        parts[0],
        serde_json::json!(true),
        "bare text taller than the viewport must make the root scrollable"
    );
    assert_eq!(
        parts[1],
        serde_json::json!(true),
        "body scrollHeight must serve the text extent, not its stretched box"
    );
    assert_eq!(
        parts[2],
        serde_json::json!(true),
        "html extent contains the body extent"
    );
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn track_b1_scroll_overflow_coalescing_clamping_and_fixed_cb() {
    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><head><style>
            html, body { margin: 0; padding: 0; }
            #neg-wrap { width: 90px; border: 10px solid #ccc; overflow: hidden; }
            #neg-in { width: 100px; height: 100px; margin: -10px; }
            #pad-vis { width: 20px; padding: 10px 20px; display: flex; flex-direction: column; overflow: visible; }
            #pad-vis > div { margin: -5px -7px; }
            #pad-vis > div > div { width: 20px; height: 20px; }
            #rev-col { box-sizing: border-box; display: flex; flex-direction: column-reverse; overflow-y: auto; width: 100px; height: 206px; padding: 100px 0; }
            #rev-col > div { flex-shrink: 0; height: 38px; }
            #contain-flex { contain: layout; width: 0; height: 0; padding: 2px; display: flex; }
            #contain-inline { contain: layout; width: 0; height: 0; display: inline; overflow: scroll; }
            #clamp-box { width: 100px; height: 100px; overflow: auto; }
            #clamp-child { width: 50px; height: 400px; }
            #fixed-box { position: fixed; top: 50px; left: 50px; width: 200px; height: 200px; overflow: auto; }
            #fixed-abs { position: absolute; width: 40px; height: 40px; margin-top: 300px; }
            #vrl { writing-mode: vertical-rl; padding-inline-start: 25px; width: 100px; height: 100px; border-top: 10px solid #000; }
        </style></head><body>
            <div id="neg-wrap"><div id="neg-in"></div></div>
            <div id="pad-vis"><div><div></div></div><div><div></div></div><div><div></div></div><div><div></div></div></div>
            <div id="rev-col"><div></div><div></div></div>
            <div id="contain-flex"><div style="height:2000px"></div></div>
            <div id="contain-inline"><div style="height:2000px"></div></div>
            <div id="clamp-box"><div id="clamp-child"></div></div>
            <div id="fixed-box"><div id="fixed-abs"></div></div>
            <div id="vrl"></div>
        </body></html>"#,
    );
    let out = rt
        .evaluate(
            r#"(() => {
                const nw = document.getElementById('neg-wrap');
                const pv = document.getElementById('pad-vis');
                const rc = document.getElementById('rev-col');
                const cf = document.getElementById('contain-flex');
                const cfVisW = cf.scrollWidth;
                cf.style.overflow = 'auto';
                const cfAutoW = cf.scrollWidth;
                const ci = document.getElementById('contain-inline');
                const vrl = document.getElementById('vrl');
                const fb = document.getElementById('fixed-box');
                const fa = document.getElementById('fixed-abs');
                fa.scrollIntoView({ block: 'start', inline: 'start' });
                return {
                    negW: nw.scrollWidth,
                    negH: nw.scrollHeight,
                    padVisDiffH: pv.scrollHeight - pv.clientHeight,
                    padVisDiffW: pv.scrollWidth - pv.clientWidth,
                    revH: rc.scrollHeight,
                    cfMatch: cfVisW === cfAutoW,
                    ciW: ci.scrollWidth,
                    vrlPadTop: getComputedStyle(vrl).paddingTop,
                    fixedScrollTop: fb.scrollTop,
                };
            })()"#,
        )
        .unwrap();
    assert_eq!(out["negW"], serde_json::json!(90), "{out}");
    assert_eq!(out["negH"], serde_json::json!(90), "{out}");
    assert_eq!(out["padVisDiffH"], serde_json::json!(0), "{out}");
    assert_eq!(out["padVisDiffW"], serde_json::json!(0), "{out}");
    assert_eq!(out["revH"], serde_json::json!(276), "{out}");
    assert_eq!(out["cfMatch"], serde_json::json!(true), "{out}");
    assert_eq!(out["ciW"], serde_json::json!(0), "{out}");
    assert_eq!(out["vrlPadTop"], serde_json::json!("25px"), "{out}");
    assert!(
        out["fixedScrollTop"].as_f64().unwrap_or(0.0) >= 100.0,
        "abs child inside fixed scroller must keep CB-relative static pos: {out}"
    );

    // Layout clamping on rAF + scrollend event when overflow shrinks.
    rt.evaluate(
        r#"(() => {
            window.__clampEvents = [];
            const box = document.getElementById('clamp-box');
            const ch = document.getElementById('clamp-child');
            box.scrollTop = 200;
            box.addEventListener('scrollend', () => window.__clampEvents.push(box.scrollTop));
            ch.style.height = '120px';
            requestAnimationFrame(() => {});
        })()"#,
    )
    .unwrap();
    for _ in 0..8 {
        rt.run_event_loop_until_idle(25).await;
    }
    let clamped = rt
        .evaluate(
            "[document.getElementById('clamp-box').scrollTop, window.__clampEvents.slice(-1)[0]]",
        )
        .unwrap();
    assert_eq!(
        clamped[0],
        serde_json::json!(20),
        "rAF layout clamping must reduce scrollTop to new maxScroll: {clamped}"
    );
    assert_eq!(
        clamped[1],
        serde_json::json!(20),
        "rAF layout clamping must fire scrollend at clamped offset: {clamped}"
    );

    // Synchronous read clamping when content shrinks without waiting for rAF
    // (matches Chromium layout-on-scrollTop-read so infinite-scroll handlers
    // comparing `scrollTop` vs `scrollHeight - clientHeight` stay in sync).
    let sync_clamped = rt
        .evaluate(
            r#"(() => {
                const box = document.getElementById('clamp-box');
                const ch = document.getElementById('clamp-child');
                ch.style.height = '400px';
                box.scrollTop = 300;
                const before = box.scrollTop;
                ch.style.height = '180px';
                const after = box.scrollTop;
                return [before, after, box.scrollHeight - box.clientHeight];
            })()"#,
        )
        .unwrap();
    assert_eq!(
        sync_clamped,
        serde_json::json!([300, 80, 80]),
        "reading scrollTop after height shrink must re-clamp immediately: {sync_clamped}"
    );
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn track1_resize_observer_stamp_skip_scroll_clamp_and_css_anim_raf_preempt() {
    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><head><style>
            @keyframes pulse { from { opacity: 0.2; } to { opacity: 1; } }
            #anim { width: 40px; height: 40px; animation: pulse 1s linear infinite; }
            #ro-a { width: 100px; height: 50px; }
            #ro-b { width: 80px; height: 40px; }
            #sc { width: 100px; height: 100px; overflow: auto; }
            #sc-in { width: 50px; height: 400px; }
        </style></head><body>
            <div id="anim"></div>
            <div id="ro-a"></div>
            <div id="ro-b"></div>
            <div id="sc"><div id="sc-in"></div></div>
        </body></html>"#,
    );
    let script = r#"async () => {
        const roCalls = [];
        const ro = new ResizeObserver((entries) => {
            for (const e of entries) {
                roCalls.push(e.target.id + ':' + Math.round(e.contentRect.width));
            }
        });
        const a = document.getElementById('ro-a');
        const b = document.getElementById('ro-b');
        ro.observe(a);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const afterInitial = roCalls.slice();

        // Observing a second target while geometry stamp is unchanged must still
        // invalidate the ResizeObserver clean-stamp fast path and deliver it.
        ro.observe(b);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const afterSecondObserve = roCalls.slice();

        // Resizing target `a` must deliver the updated size.
        a.style.width = '140px';
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const afterResize = roCalls.slice();

        // Scroll to 0 drops tracking cleanly; scrolling non-zero then shrinking
        // content still clamps on the next frame.
        const sc = document.getElementById('sc');
        const scIn = document.getElementById('sc-in');
        sc.scrollTop = 50;
        sc.scrollTop = 0;
        await new Promise((r) => requestAnimationFrame(r));
        sc.scrollTop = 200;
        scIn.style.height = '130px';
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const clampedTop = sc.scrollTop;

        // While a CSS animation is active with no pending user rAF, requesting
        // a real rAF must cancel any 50ms slow CSS-anim timer and fire promptly.
        await new Promise((r) => setTimeout(r, 30));
        const t0 = performance.now();
        await new Promise((r) => requestAnimationFrame(r));
        const rafLatencyMs = performance.now() - t0;

        ro.disconnect();
        return { afterInitial, afterSecondObserve, afterResize, clampedTop, rafLatencyMs };
    }"#;
    let res = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap()
        .value
        .unwrap();
    assert_eq!(
        res["afterInitial"],
        serde_json::json!(["ro-a:100"]),
        "{res}"
    );
    assert_eq!(
        res["afterSecondObserve"],
        serde_json::json!(["ro-a:100", "ro-b:80"]),
        "{res}"
    );
    assert_eq!(
        res["afterResize"],
        serde_json::json!(["ro-a:100", "ro-b:80", "ro-a:140"]),
        "{res}"
    );
    assert_eq!(res["clampedTop"], serde_json::json!(30), "{res}");
    assert!(
        res["rafLatencyMs"].as_f64().unwrap_or(999.0) < 250.0,
        "user rAF must preempt CSS-anim slow timer cleanly: {res}"
    );
}
