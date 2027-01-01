//! 事件派发/构造 + 焦点/点击激活/pointer 家族
use super::common::setup_runtime;

/// #335: window.event — the legacy IE global lives for the whole
/// synchronous dispatch. Chrome 157 pinned 2026-11-08: 'click' inside the
/// target handler AND every listener along the bubble path, nested
/// dispatchEvent restores the OUTER event when the inner returns (stack
/// discipline, not clear-to-undefined), undefined the moment the outermost
/// dispatchEvent returns, and never visible to async callbacks.
#[tokio::test(flavor = "current_thread")]
async fn window_event_during_dispatch() {
    let mut rt = setup_runtime("<html><body><button>b</button></body></html>");
    let out = rt.evaluate(r#"
        var b = document.querySelector('button');
        var r = {};
        var saw;
        b.onclick = function () { saw = window.event ? window.event.type : 'undefined'; };
        b.dispatchEvent(new MouseEvent('click', { bubbles: true }));
        r.in_handler = saw;
        var docSaw;
        document.addEventListener('click', function () {
            docSaw = window.event ? window.event.type : 'undefined';
        });
        b.dispatchEvent(new MouseEvent('click', { bubbles: true }));
        r.on_bubble_path = docSaw;
        r.after_return = String(window.event);
        // nested dispatch: the inner overwrites, its return restores the outer
        var nestedOuter, nestedInnerBack;
        var inner = new Event('inner');
        b.addEventListener('outer', function () {
            nestedOuter = window.event.type;
            var innerSaw;
            b.addEventListener('inner', function () { innerSaw = window.event.type; }, { once: true });
            b.dispatchEvent(inner);
            nestedInnerBack = window.event.type;
        }, { once: true });
        b.dispatchEvent(new Event('outer'));
        r.nested_outer = nestedOuter;
        r.nested_inner_back = nestedInnerBack;
        setTimeout(function () { window.__asyncSaw = String(window.event); }, 0);
        b.dispatchEvent(new Event('click'));
        JSON.stringify(r);
    "#).unwrap();
    let v: serde_json::Value = serde_json::from_str(out.as_str().unwrap()).unwrap();
    assert_eq!(
        v["in_handler"],
        serde_json::json!("click"),
        "target handler"
    );
    assert_eq!(
        v["on_bubble_path"],
        serde_json::json!("click"),
        "bubble path"
    );
    assert_eq!(
        v["after_return"],
        serde_json::json!("undefined"),
        "cleared after"
    );
    assert_eq!(v["nested_outer"], serde_json::json!("outer"));
    assert_eq!(
        v["nested_inner_back"],
        serde_json::json!("outer"),
        "inner dispatch return restores the outer event, not undefined"
    );
    let _ = rt.run_event_loop_bounded(100).await;
    let async_saw = rt.evaluate("window.__asyncSaw || 'never'").unwrap();
    assert_eq!(
        async_saw.as_str().unwrap_or("never"),
        "undefined",
        "async callbacks never see window.event"
    );
}

#[test]
fn test_button_click_dispatches_listener() {
    let mut rt = setup_runtime(r#"<button id="go">Go</button>"#);
    let result = rt
        .evaluate(
            r#"
            const button = document.getElementById('go');
            button.addEventListener('click', () => { button.dataset.clicked = 'yes'; });
            button.click();
            return button.dataset.clicked;
        "#,
        )
        .unwrap();
    assert_eq!(result, serde_json::json!("yes"));
}

#[test]
fn test_dispatch_mouse_event_runs_listener() {
    let mut rt = setup_runtime(r#"<button id="go">Go</button>"#);
    let result = rt
        .evaluate(
            r#"
            const button = document.getElementById('go');
            let count = 0;
            button.addEventListener('click', () => { count += 1; });
            button.dispatchEvent(new MouseEvent('click', { bubbles: true }));
            return count;
        "#,
        )
        .unwrap();
    assert_eq!(result.as_f64().unwrap() as i64, 1);
}

#[test]
fn test_dispatchevent_click_runs_activation_like_chrome() {
    // Chrome runs activation behavior for untrusted clicks too:
    // `cb.dispatchEvent(new MouseEvent('click'))` toggles the checkbox,
    // a preventDefault listener cancels the flip, and a synthetic click
    // on a label forwards to its labeled control (obscura#826 lineage —
    // our .click()/label.click() already matched; this closes the
    // dispatchEvent arm).
    let mut rt = setup_runtime(
        r#"<input type=checkbox id=syn><input type=checkbox id=cxl>
            <label for=syn id=lb>go</label><input type=radio name=g id=r1><input type=radio name=g id=r2 checked>"#,
    );
    let result = rt.evaluate(r#"
            const syn = document.getElementById('syn'), cxl = document.getElementById('cxl');
            let changes = 0;
            syn.addEventListener('change', () => changes++);
            syn.dispatchEvent(new MouseEvent('click', {bubbles: true, cancelable: true}));
            const synAfter = syn.checked;
            cxl.addEventListener('click', (e) => e.preventDefault());
            cxl.dispatchEvent(new MouseEvent('click', {bubbles: true, cancelable: true}));
            const cxlAfter = cxl.checked;
            document.getElementById('lb').dispatchEvent(new MouseEvent('click', {bubbles: true, cancelable: true}));
            document.getElementById('r2').dispatchEvent(new MouseEvent('click', {bubbles: true, cancelable: true}));
            return [synAfter, cxlAfter, syn.checked, changes,
                    document.getElementById('r1').checked, document.getElementById('r2').checked];
        "#).unwrap();
    assert_eq!(
        result,
        serde_json::json!([
            true,  // synthetic dispatch toggles
            false, // preventDefault cancels the flip
            false, // label dispatch forwards and toggles back
            2,     // change fired for both syn toggles
            false, // peer radio stays unchecked
            true,  // clicked radio checked
        ])
    );
}

#[test]
fn test_click_activation_flips_checked_without_page_traps() {
    // React 16's `_valueTracker` installs an own-property `checked` trap
    // on controlled radios/checkboxes whose setter mirrors every JS
    // assignment into a shadow "last value"; the change extraction later
    // diffs the DOM state against that shadow. Chrome's pre-click
    // activation flips `checked` in C++ — the page trap never runs, so
    // the diff sees false→true and onChange fires. An engine that flips
    // through the plain JS property routes the activation into the trap,
    // the shadow syncs ahead of the click event, the diff comes up empty
    // and every controlled radio onChange goes deaf (the #119 freight
    // radio face: model stuck on seller-pays). Activation — and its
    // cancel-restore — must call the prototype's native setter.
    let mut rt = setup_runtime(
        r#"<input type=radio name=g id=r1><input type=radio name=g id=r2 checked>
            <input type=checkbox id=cxl>"#,
    );
    let result = rt
        .evaluate(
            r#"
            const proto = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'checked');
            const hijack = (el) => {
                el.__trapCount = 0;
                Object.defineProperty(el, 'checked', {
                    get() { return proto.get.call(el); },
                    set(v) { el.__trapCount++; el.__shadow = '' + v; proto.set.call(el, v); },
                });
            };
            const r1 = document.getElementById('r1'), r2 = document.getElementById('r2'),
                  cxl = document.getElementById('cxl');
            [r1, r2, cxl].forEach(hijack);
            let fired = [];
            r1.addEventListener('change', () => fired.push('r1'));
            r1.click();                      // flips r1, unchecks peer r2
            const afterClick = [r1.checked, r2.checked, fired,
                                r1.__trapCount, r2.__trapCount, el0(r1)];
            cxl.addEventListener('click', (e) => e.preventDefault());
            cxl.click();                     // cancelled: restores without the trap
            const afterCancel = [cxl.checked, cxl.__trapCount, el0(cxl)];
            function el0(el) { return ('__shadow' in el) ? el.__shadow : null; }
            return [afterClick, afterCancel];
        "#,
        )
        .unwrap();
    assert_eq!(
        result,
        serde_json::json!([
            [true, false, ["r1"], 0, 0, null], // DOM flipped, change fired, traps never ran
            [false, 0, null],                  // cancel restored through the native path too
        ])
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_unhandled_rejection_dispatches_window_events() {
    // Chrome surfaces unhandled promise rejections on the window as
    // PromiseRejectionEvents (obscura#797 lineage): `unhandledrejection`
    // carries the real promise + reason, and `rejectionhandled` fires
    // when a handler is attached late. deno_core routes both through the
    // core callbacks bootstrap registers.
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.evaluate(r#"
            globalThis.__seen = [];
            addEventListener('unhandledrejection', function (e) {
                __seen.push(['unhandledrejection', String(e.reason && e.reason.message), e.promise instanceof Promise, e.cancelable]);
            });
            addEventListener('rejectionhandled', function (e) {
                __seen.push(['rejectionhandled', e.promise instanceof Promise]);
            });
            Promise.reject(new Error('boom-xyz'));
            globalThis.__late = Promise.reject(new Error('late-1'));
        "#).unwrap();
    let _ = rt.run_event_loop_bounded(300).await;
    rt.evaluate("globalThis.__late.catch(function () {})")
        .unwrap();
    let _ = rt.run_event_loop_bounded(300).await;
    let result = rt.evaluate("globalThis.__seen").unwrap();
    assert_eq!(
        result,
        serde_json::json!([
            ["unhandledrejection", "boom-xyz", true, true],
            ["unhandledrejection", "late-1", true, true],
            ["rejectionhandled", true],
        ])
    );
}

// #60: engine input paths carry isTrusted=true — Chrome's editing pipeline
// (execCommand insertText) and native file selection fire trusted events,
// and a site reading isTrusted on composer input is the cheapest automation
// tell there is. Page-JS events must STAY false with isTrusted as the only
// own key (the #303 face this fix must not regress).
#[tokio::test(flavor = "current_thread")]
async fn engine_input_events_are_trusted_and_page_events_stay_false() {
    let mut rt = setup_runtime("<html><body><input id=i></body></html>");
    let result = rt
        .evaluate(
            r#"return (() => {
                    const out = {};
                    const i = document.getElementById('i');
                    const e = new Event('x');
                    out.pageEvent = e.isTrusted;
                    out.ownKeys = Object.getOwnPropertyNames(e);
                    const seen = {};
                    i.addEventListener('beforeinput', (ev) => { seen.bi = ev.isTrusted; });
                    i.addEventListener('input', (ev) => { seen.in = ev.isTrusted; });
                    i.focus();
                    document.execCommand('insertText', false, 'hi');
                    out.execCmd = [seen.bi, seen.in, i.value];
                    return out;
                })()"#,
        )
        .unwrap();
    let out = result.as_object().expect("object result");
    assert_eq!(
        out["pageEvent"],
        serde_json::json!(false),
        "page-JS events stay untrusted"
    );
    assert_eq!(out["ownKeys"], serde_json::json!(["isTrusted"]));
    assert_eq!(
        out["execCmd"],
        serde_json::json!([true, true, "hi"]),
        "execCommand rides the editing pipeline — its beforeinput/input must be trusted like Chrome's"
    );
}

#[test]
fn test_create_event_custom_event_has_init_method() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let kind = rt
        .evaluate("typeof document.createEvent('CustomEvent').initCustomEvent")
        .unwrap();
    assert_eq!(kind, serde_json::json!("function"));
}

#[test]
fn test_init_custom_event_sets_fields() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.execute_script(
        "test",
        r#"
            globalThis.__e = document.createEvent('CustomEvent');
            globalThis.__e.initCustomEvent('myevent', true, false, {hello: 'world'});
        "#,
    )
    .unwrap();
    let t = rt.evaluate("globalThis.__e.type").unwrap();
    assert_eq!(t, serde_json::json!("myevent"));
    let b = rt.evaluate("globalThis.__e.bubbles").unwrap();
    assert_eq!(b, serde_json::json!(true));
    let c = rt.evaluate("globalThis.__e.cancelable").unwrap();
    assert_eq!(c, serde_json::json!(false));
    let d = rt.evaluate("globalThis.__e.detail.hello").unwrap();
    assert_eq!(d, serde_json::json!("world"));
}

#[test]
fn test_create_event_returns_correct_class() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let cust = rt
        .evaluate("document.createEvent('CustomEvent') instanceof CustomEvent")
        .unwrap();
    assert_eq!(cust, serde_json::json!(true));
    let mouse = rt
        .evaluate("document.createEvent('MouseEvent') instanceof MouseEvent")
        .unwrap();
    assert_eq!(mouse, serde_json::json!(true));
    let mouses = rt
        .evaluate("document.createEvent('MouseEvents') instanceof MouseEvent")
        .unwrap();
    assert_eq!(mouses, serde_json::json!(true));
    let kb = rt
        .evaluate("document.createEvent('KeyboardEvent') instanceof KeyboardEvent")
        .unwrap();
    assert_eq!(kb, serde_json::json!(true));
}

#[test]
fn test_create_event_unknown_type_returns_event() {
    // 7e6f403 flipped the contract: unknown interface names now throw
    // NotSupportedError (Chrome behavior) instead of returning a generic
    // Event whose init* methods would all be missing.
    let mut rt = setup_runtime("<html><body></body></html>");
    let kind = rt
        .evaluate(
            r#"(() => {
                    try { document.createEvent('NotARealType'); return 'no-throw'; }
                    catch (e) { return e.name; }
                })()"#,
        )
        .unwrap();
    assert_eq!(kind, serde_json::json!("NotSupportedError"));
}

#[test]
fn test_event_constructor_webidl_semantics() {
    // Upstream af1e15f: no-arg constructors throw, type coerces to string,
    // CustomEvent.detail defaults to null, createEvent still builds "" type.
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
        .evaluate(
            r#"
            const out = [];
            try { new Event(); out.push('no-throw'); } catch (e) { out.push(e.name); }
            try { new CustomEvent(); out.push('no-throw'); } catch (e) { out.push(e.name); }
            out.push(new Event(123).type + ':' + typeof new Event(123).type);
            out.push(String(new CustomEvent('x').detail));
            out.push(String(new CustomEvent('x', { detail: 7 }).detail));
            out.push(new Event('click').type);
            out.push(document.createEvent('Event').type);
            return out.join('|');
        "#,
        )
        .unwrap();
    assert_eq!(
        result,
        serde_json::json!("TypeError|TypeError|123:string|null|7|click|")
    );
}

#[test]
fn test_promise_rejection_event_requires_promise() {
    // Upstream 0ff1ba0 + 776c915: the promise member is required; the
    // class must exist globally (core-js feature-detects it).
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt.evaluate(r#"
            const promise = Promise.resolve(1);
            const event = new PromiseRejectionEvent('unhandledrejection', { promise, reason: 'failed' });
            let missingThrows = false;
            try { new PromiseRejectionEvent('unhandledrejection'); } catch (e) { missingThrows = e instanceof TypeError; }
            let nullInitThrows = false;
            try { new PromiseRejectionEvent('unhandledrejection', {}); } catch (e) { nullInitThrows = e instanceof TypeError; }
            return [event instanceof Event, event.promise === promise, event.reason, missingThrows, nullInitThrows];
        "#).unwrap();
    assert_eq!(
        result,
        serde_json::json!([true, true, "failed", true, true])
    );
}

#[test]
fn test_create_event_rejects_unknown_and_supports_legacy_aliases() {
    // Upstream 7e6f403: unknown interface names throw NotSupportedError;
    // the DOM Level 2 aliases and hashchange/message map entries resolve.
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt.evaluate(r#"
            let rejected = null;
            try { document.createEvent('NotAnEventInterface'); } catch (e) { rejected = [e.name, e instanceof DOMException]; }
            const aliases = ['Event', 'Events', 'HTMLEvents', 'SVGEvents'].map(name => {
                const event = document.createEvent(name);
                return [event instanceof Event, event.constructor === Event, event.type];
            });
            const hash = document.createEvent('HashChangeEvent') instanceof HashChangeEvent;
            const message = document.createEvent('MessageEvent') instanceof MessageEvent;
            let preRejects = null;
            try { document.createEvent('PromiseRejectionEvent'); } catch (e) { preRejects = e.name; }
            return [rejected, aliases, hash, message, preRejects];
        "#).unwrap();
    assert_eq!(
        result,
        serde_json::json!([
            ["NotSupportedError", true],
            [
                [true, true, ""],
                [true, true, ""],
                [true, true, ""],
                [true, true, ""]
            ],
            true,
            true,
            "NotSupportedError"
        ])
    );
}

#[test]
fn test_content_visibility_event_skipped_defaults() {
    // css-contain: one boolean, default false. The face is generated.
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt.evaluate(r#"
            const a = new ContentVisibilityAutoStateChangeEvent('x');
            const b = new ContentVisibilityAutoStateChangeEvent('x', { skipped: 1, bubbles: true });
            const c = new ContentVisibilityAutoStateChangeEvent('x', { skipped: 0 });
            let threw = '';
            try { new ContentVisibilityAutoStateChangeEvent(); } catch (e) { threw = e.name + ':' + e.message; }
            return [
                a instanceof ContentVisibilityAutoStateChangeEvent, a instanceof Event,
                a.skipped, b.skipped, b.bubbles, c.skipped,
                Object.getOwnPropertyNames(ContentVisibilityAutoStateChangeEvent.prototype),
                threw,
            ];
        "#).unwrap();
    assert_eq!(
        result,
        serde_json::json!([
            true,
            true,
            false,
            true,
            true,
            false,
            ["skipped", "constructor"],
            "TypeError:Failed to construct 'ContentVisibilityAutoStateChangeEvent': 1 argument required, but only 0 present."
        ])
    );
}

#[test]
fn test_progress_event_loaded_and_total_defaults() {
    // XHR: lengthComputable false, loaded and total 0. The face is generated.
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt.evaluate(r#"
            const a = new ProgressEvent('load');
            const b = new ProgressEvent('progress', { lengthComputable: 1, loaded: '4', total: 9, bubbles: true });
            const c = new ProgressEvent('loadend', { loaded: null, total: null });
            return [
                a instanceof ProgressEvent, a instanceof Event,
                a.lengthComputable, a.loaded, a.total,
                b.lengthComputable, b.loaded, b.total, b.bubbles,
                c.loaded, c.total,
                Object.getOwnPropertyNames(ProgressEvent.prototype),
                ProgressEvent.length,
            ];
        "#).unwrap();
    assert_eq!(
        result,
        serde_json::json!([
            true,
            true,
            false,
            0,
            0,
            true,
            4,
            9,
            true,
            0,
            0,
            ["lengthComputable", "loaded", "total", "constructor"],
            1
        ])
    );
}

#[test]
fn test_media_query_list_event_media_and_matches() {
    // cssom-view: media "" and matches false. The face is generated.
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt.evaluate(r#"
            const a = new MediaQueryListEvent('change');
            const b = new MediaQueryListEvent('change', { media: '(min-width: 1px)', matches: 1, bubbles: false });
            let threw = '';
            try { new MediaQueryListEvent(); } catch (e) { threw = e.name + ':' + e.message; }
            return [
                a instanceof MediaQueryListEvent, a instanceof Event, a.type,
                a.media, a.matches,
                b.media, b.matches,
                Object.getOwnPropertyNames(MediaQueryListEvent.prototype),
                MediaQueryListEvent.length,
                threw,
            ];
        "#).unwrap();
    assert_eq!(
        result,
        serde_json::json!([
            true,
            true,
            "change",
            "",
            false,
            "(min-width: 1px)",
            true,
            ["media", "matches", "constructor"],
            1,
            "TypeError:Failed to construct 'MediaQueryListEvent': 1 argument required, but only 0 present."
        ])
    );
}

#[test]
fn test_page_transition_event_persisted_defaults() {
    // HTML: persisted defaults to false. The face is generated.
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
        .evaluate(
            r#"
            const a = new PageTransitionEvent('pageshow');
            const b = new PageTransitionEvent('pagehide', { persisted: 1 });
            const c = new PageTransitionEvent('pageshow', { persisted: 0 });
            let threw = '';
            try { new PageTransitionEvent(); } catch (e) { threw = e.name + ':' + e.message; }
            return [
                a instanceof PageTransitionEvent, a instanceof Event, a.type, a.persisted,
                b.persisted, b.type, c.persisted,
                Object.getOwnPropertyNames(PageTransitionEvent.prototype),
                PageTransitionEvent.length,
                threw,
            ];
        "#,
        )
        .unwrap();
    assert_eq!(
        result,
        serde_json::json!([
            true,
            true,
            "pageshow",
            false,
            true,
            "pagehide",
            false,
            ["persisted", "constructor"],
            1,
            "TypeError:Failed to construct 'PageTransitionEvent': 1 argument required, but only 0 present."
        ])
    );
}

#[test]
fn test_pointer_event_class_matches_chrome_defaults() {
    // A weak `PointerEvent extends Event` used to squat on the name,
    // keeping the real MouseEvent subclass dead behind its typeof-guard.
    // Chrome shape: pointer events are MouseEvents; constructor defaults
    // are pointerId 0, pointerType '', isPrimary false, pressure 0,
    // width/height 1 — only real input carries 'mouse'/'pen'/'touch'.
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
        .evaluate(
            r#"
            const bare = new PointerEvent('pointerdown');
            const full = new PointerEvent('pointermove', {
                pointerId: 7, pointerType: 'touch', isPrimary: true,
                pressure: 0.25, clientX: 5, clientY: 6, button: 0,
            });
            return [
                bare instanceof MouseEvent, bare instanceof UIEvent, bare instanceof Event,
                bare.pointerId, bare.pointerType, bare.isPrimary, bare.pressure,
                bare.width, bare.height,
                full.pointerId, full.pointerType, full.isPrimary, full.pressure,
                full.clientX, full.bubbles,
            ];
        "#,
        )
        .unwrap();
    assert_eq!(
        result,
        serde_json::json!([
            true, true, true, 0, "", false, 0, 1, 1, 7, "touch", true, 0.25, 5, false,
        ])
    );
}

/// blitz#839's complaint through the whole stack: focus() must reach the
/// Rust tree (selector matching), so :focus/:focus-within/:focus-visible
/// rules actually re-style, and blur() clears them again. The old focus()
/// flipped a JS global only — every focus-dependent rule stayed inert.
#[cfg(feature = "screenshot")]
#[test]
fn test_focus_pseudo_styles_react_to_focus_and_blur() {
    let mut rt = setup_runtime(
        "<html><head><style>\
             #q:focus { background-color: rgb(10, 20, 30); }\
             form:focus-within { margin-top: 7px; }\
             #q:focus-visible { color: rgb(1, 2, 3); }\
             </style></head><body><form><input id=\"q\"></form></body></html>",
    );
    let result = rt
        .evaluate(
            r#"
            const q = document.getElementById("q");
            const form = document.querySelector("form");
            const before = getComputedStyle(q).backgroundColor;
            const formBefore = getComputedStyle(form).marginTop;
            q.focus();
            const focusedBg = getComputedStyle(q).backgroundColor;
            const visibleColor = getComputedStyle(q).color;
            const formWithin = getComputedStyle(form).marginTop;
            q.blur();
            return [before, focusedBg, visibleColor, formBefore, formWithin,
                    getComputedStyle(q).backgroundColor];
        "#,
        )
        .unwrap();
    let parts = result.as_array().expect("array result");
    let before = parts[0].as_str().expect("before is a string");
    let focused = parts[1].as_str().expect("focused is a string");
    assert_ne!(
        before, focused,
        ":focus rule must re-style the focused input"
    );
    assert_eq!(
        focused, "rgb(10, 20, 30)",
        "the :focus background lands in computed style"
    );
    assert_eq!(
        parts[2].as_str().expect("color string"),
        "rgb(1, 2, 3)",
        ":focus-visible matches — a text input shows the ring on programmatic focus"
    );
    assert_ne!(
        parts[3].as_str().expect("form before"),
        parts[4].as_str().expect("form within"),
        ":focus-within re-styles the containing form while the input holds focus"
    );
    assert_eq!(
        parts[5].as_str().expect("after blur"),
        before,
        "blur() returns the input to its unfocused style"
    );
}

/// #152's complaint through the whole stack, same shape as the blitz#839
/// focus test above: the hover mirror must reach the Rust tree so
/// :hover rules re-style — on the hit target, on ancestors, and through
/// descendant combinators off an hovered ancestor — and leaving must
/// clear them again.
#[cfg(feature = "screenshot")]
#[test]
fn test_hover_pseudo_styles_react_to_hover_state() {
    let mut rt = setup_runtime(
        "<!DOCTYPE html><html><head><style>\
             #a:hover { background-color: rgb(10, 20, 30); }\
             #outer:hover .menu { display: block; }\
             .menu { display: none; }\
             </style></head><body>\
             <div id=\"outer\"><div id=\"a\"></div><div class=\"menu\">m</div></div>\
             </body></html>",
    );
    let result = rt
        .evaluate_privileged(
            r#"
            const a = document.getElementById("a");
            const menu = document.querySelector(".menu");
            const before = getComputedStyle(a).backgroundColor;
            const menuHidden = getComputedStyle(menu).display;
            globalThis.__diting_cdp.setHoverTree(null, a);
            const hoveredBg = getComputedStyle(a).backgroundColor;
            const menuShown = getComputedStyle(menu).display;
            const matchesA = a.matches(":hover");
            globalThis.__diting_cdp.setHoverTree(a, null);
            return [before, hoveredBg, menuHidden, menuShown, matchesA,
                    getComputedStyle(a).backgroundColor, getComputedStyle(menu).display];
        "#,
        )
        .unwrap();
    let parts = result.as_array().expect("array result");
    let before = parts[0].as_str().expect("before is a string");
    let hovered = parts[1].as_str().expect("hovered is a string");
    assert_ne!(before, hovered, ":hover rule must re-style the hit target");
    assert_eq!(
        hovered, "rgb(10, 20, 30)",
        "the :hover background lands in computed style"
    );
    assert_eq!(
        parts[2].as_str().expect("menu hidden"),
        "none",
        "menu starts hidden"
    );
    assert_eq!(
        parts[3].as_str().expect("menu shown"),
        "block",
        "an ancestor's :hover flips a descendant-combinator rule"
    );
    assert_eq!(
        parts[4], true,
        "matches(':hover') agrees with computed style (single match path)"
    );
    assert_eq!(
        parts[5].as_str().expect("after leave"),
        before,
        "leaving restores the un-hovered style"
    );
    assert_eq!(
        parts[6].as_str().expect("menu re-hidden"),
        "none",
        "leaving re-hides the menu"
    );
}

/// `:target` follows location.hash, and an in-page anchor click does too.
/// The rule re-styles before the hashchange listener would read it.
#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn test_target_pseudo_follows_location_hash_and_anchor_click() {
    let mut rt = setup_runtime(
        "<!DOCTYPE html><html><head><style>\
             .panel { display: none; }\
             .panel:target { display: block; }\
             </style></head><body>\
             <a id=\"lnk\" href=\"#sec\">go</a>\
             <div id=\"sec\" class=\"panel\">COUPON</div>\
             </body></html>",
    );
    rt.evaluate(
        r#"
        window.__p = document.getElementById('sec');
        window.__before = getComputedStyle(window.__p).display;
        window.__beforeMatch = window.__p.matches(':target');
        window.__seen = '';
        addEventListener('hashchange', () => { if (!window.__seen) window.__seen = getComputedStyle(window.__p).display; });
        location.hash = 'sec';
        window.__after = getComputedStyle(window.__p).display;
        window.__afterMatch = window.__p.matches(':target');
        "#,
    )
    .unwrap();
    rt.run_event_loop_until_idle(50).await;
    let result = rt
        .evaluate(
            r#"
            location.hash = 'other';
            const cleared = getComputedStyle(window.__p).display;
            document.getElementById('lnk').click();
            return [window.__before, window.__beforeMatch, window.__after, window.__afterMatch,
                    window.__seen, cleared, getComputedStyle(window.__p).display, location.hash];
            "#,
        )
        .unwrap();
    let parts = result.as_array().expect("array result");
    assert_eq!(
        parts[0].as_str(),
        Some("none"),
        "no fragment, panel stays hidden"
    );
    assert_eq!(parts[1], false, "nothing is :target before a fragment");
    assert_eq!(
        parts[2].as_str(),
        Some("block"),
        "location.hash reveals :target"
    );
    assert_eq!(
        parts[3], true,
        "matches(':target') agrees with computed style"
    );
    assert_eq!(
        parts[4].as_str(),
        Some("block"),
        "hashchange sees the restyle, not the previous display"
    );
    assert_eq!(
        parts[5].as_str(),
        Some("none"),
        "a different fragment hides it again"
    );
    assert_eq!(
        parts[6].as_str(),
        Some("block"),
        "clicking an in-page anchor sets the fragment"
    );
    assert_eq!(parts[7].as_str(), Some("#sec"));
}

/// Blob/File structured clone keeps the bytes and the type. IndexedDB
/// stores that clone; a plain-object copy used to drop `_bytes`.
#[test]
fn test_structured_clone_blob_keeps_bytes_and_type() {
    let mut rt = setup_runtime("<!DOCTYPE html><html><body></body></html>");
    let v = rt
        .evaluate(
            r#"
            const b = structuredClone(new Blob(['HELLO_IDB'], { type: 'text/plain' }));
            const f = structuredClone(new File(['ab'], 'n.txt', { type: 'text/plain' }));
            return (b instanceof Blob) + ':' + b.size + ':' + b.type + '|' + (f instanceof File) + ':' + f.size + ':' + f.name;
            "#,
        )
        .unwrap();
    assert_eq!(v, "true:9:text/plain|true:2:n.txt");
}

/// :active window (#152): the press/release mirrors flip the state
/// around the dispatch window exactly like Chrome's gCS showed —
/// set before pointerdown, cleared before pointerup.
#[cfg(feature = "screenshot")]
#[test]
fn test_active_pseudo_styles_react_to_press_state() {
    let mut rt = setup_runtime(
        "<!DOCTYPE html><html><head><style>\
             #a:active { color: rgb(4, 5, 6); }\
             </style></head><body><div id=\"a\">x</div></body></html>",
    );
    let result = rt
        .evaluate_privileged(
            r#"
            const a = document.getElementById("a");
            const before = getComputedStyle(a).color;
            globalThis.__diting_cdp.setActiveTree(null, a);
            const activeColor = getComputedStyle(a).color;
            globalThis.__diting_cdp.setActiveTree(a, null);
            return [before, activeColor, getComputedStyle(a).color];
        "#,
        )
        .unwrap();
    let parts = result.as_array().expect("array result");
    assert_ne!(
        parts[0].as_str().expect("before"),
        parts[1].as_str().expect("active"),
        ":active rule must re-style mid-press"
    );
    assert_eq!(
        parts[1].as_str().expect("active"),
        "rgb(4, 5, 6)",
        "the :active color lands in computed style"
    );
    assert_eq!(
        parts[2].as_str().expect("after release"),
        parts[0].as_str().expect("before"),
        "release restores the un-pressed style"
    );
}

/// #100 (tmall SKU): blur/focus never bubble, so the only way a
/// delegated listener sees them is the capture leg — and React 16 traps
/// both at the root container as CAPTURE listeners. A dispatch model
/// with target+bubble legs only leaves every page's onBlur/onFocus deaf;
/// the SKU drawer's suggest input commits its typed value in onBlur, so
/// the whole publish flow died at "type a color, it never sticks".
#[test]
fn test_dispatch_runs_capture_phase_for_non_bubbling_events() {
    let mut rt = setup_runtime(r#"<html><body><div id="box"><input id="q"></div></body></html>"#);
    let result = rt.evaluate(
            r#"(function(){
                const log = [];
                const box = document.getElementById('box');
                const q = document.getElementById('q');
                document.addEventListener('blur', function(e){ log.push('doc-cap:' + e.target.id); }, true);
                box.addEventListener('blur', function(e){ log.push('box-cap:' + e.currentTarget.id); }, true);
                box.addEventListener('blur', function(){ log.push('box-bubble'); });
                q.addEventListener('blur', function(){ log.push('q-own'); }, true);
                q.dispatchEvent(new FocusEvent('blur'));
                return log.join('|');
            })()"#,
        ).unwrap();
    assert_eq!(
        result.as_str().unwrap_or(""),
        "doc-cap:q|box-cap:box|q-own",
        "capture runs document→container→target for blur; the bubble bucket on the container stays silent (blur does not bubble)"
    );

    // stopPropagation on the way down stops the whole rest of the
    // propagation path (container capture, target) — the target is
    // later on the path than the stopping listener. Fresh runtime: the
    // first leg's listeners would otherwise pollute this one.
    let mut rt = setup_runtime(r#"<html><body><div id="box"><input id="q"></div></body></html>"#);
    let result = rt.evaluate(
            r#"(function(){
                const log = [];
                const box = document.getElementById('box');
                const q = document.getElementById('q');
                document.addEventListener('blur', function(e){ e.stopPropagation(); log.push('stopped'); }, true);
                box.addEventListener('blur', function(){ log.push('box-cap'); }, true);
                q.addEventListener('blur', function(){ log.push('q-own'); });
                q.dispatchEvent(new FocusEvent('blur'));
                return log.join('|');
            })()"#,
        ).unwrap();
    assert_eq!(
        result.as_str().unwrap_or(""),
        "stopped",
        "stopPropagation in the capture leg prevents the target and container legs"
    );

    // The capture flag is part of listener identity for removal: a
    // capture registration is not removed by the bubble-signature call.
    let mut rt = setup_runtime(r#"<html><body><div id="box"><input id="q"></div></body></html>"#);
    let result = rt
        .evaluate(
            r#"(function(){
                const log = [];
                const box = document.getElementById('box');
                const q = document.getElementById('q');
                const cap = function(){ log.push('cap'); };
                box.addEventListener('blur', cap, true);
                box.removeEventListener('blur', cap);
                q.dispatchEvent(new FocusEvent('blur'));
                log.push('/');
                box.removeEventListener('blur', cap, true);
                q.dispatchEvent(new FocusEvent('blur'));
                return log.join('');
            })()"#,
        )
        .unwrap();
    assert_eq!(
        result.as_str().unwrap_or(""),
        "cap/",
        "removeEventListener with the matching capture flag unregisters; the bubble-signature call leaves the capture listener in place"
    );
}

/// #100 end-to-end pin: focus()/blur() fire the real focus family, and
/// React 16's exact registration shape — container capture listeners —
/// observes the non-bubbling halves. Before the capture phase this saw
/// nothing, which is the whole "typed value never commits" failure.
#[test]
fn test_focus_blur_family_reaches_container_capture_listeners() {
    let mut rt = setup_runtime(r#"<html><body><div id="root"><input id="q"></div></body></html>"#);
    let result = rt.evaluate(
            r#"(function(){
                const log = [];
                const root = document.getElementById('root');
                const q = document.getElementById('q');
                ['focus', 'blur'].forEach(function(t){
                    root.addEventListener(t, function(e){ log.push(t + '@' + e.target.id + ':capture'); }, true);
                    root.addEventListener(t, function(){ log.push(t + ':bubble'); });
                });
                ['focusin', 'focusout'].forEach(function(t){
                    root.addEventListener(t, function(){ log.push(t + ':bubble'); });
                });
                q.focus();
                q.blur();
                return log.join('|');
            })()"#,
        ).unwrap();
    assert_eq!(
        result.as_str().unwrap_or(""),
        "focus@q:capture|focusin:bubble|blur@q:capture|focusout:bubble",
        "focus/blur never bubble — only the container's capture leg sees them (React 16 traps them exactly there); the -in/-out halves bubble"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_close_event_interface() {
    // doudian's WS wrapper constructs CloseEvent on its reconnect path —
    // the class didn't exist and the ReferenceError killed the socket
    // layer. Chrome shape: code/reason/wasClean with WebIDL defaults, and
    // createEvent('CloseEvent') throws NotSupportedError (not in the DOM legacy list).
    let mut rt = setup_runtime("<html><body></body></html>");
    let script = r#"() => {
            const e1 = new CloseEvent('close', { code: 1005, reason: 'gone', wasClean: true });
            const e2 = new CloseEvent('close');
            return [
                e1 instanceof CloseEvent, e1 instanceof Event,
                e1.code, e1.reason, e1.wasClean,
                e2.code, e2.reason, e2.wasClean,
                (() => { try { document.createEvent('CloseEvent'); return 'ok'; } catch (e) { return e.name; } })(),
                Object.prototype.toString.call(e1),
            ];
        }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!([
            true,
            true,
            1005,
            "gone",
            true,
            0,
            "",
            false,
            "NotSupportedError",
            "[object CloseEvent]"
        ])
    );
}

/// pointer_touch.js ratchet split (JS-SURFACE-PLAN step 3): PointerEvent,
/// pointer capture, Touch, TouchEvent left bootstrap.js. The capture
/// registry's __diting_* globals must register themselves in the hide list
/// (the list was built before this file loads), or they would show on window.
#[test]
fn pointer_touch_family_capture_and_hidden_registry() {
    let mut rt = setup_runtime("<html><body><div id='h'></div></body></html>");
    let out = rt
        .evaluate_privileged(
            r#"
        (function () {
            var h = document.getElementById('h');
            var pe = new PointerEvent('pointerdown', {pointerId: 7});
            var te = new TouchEvent('touchstart', {touches: [new Touch({identifier: 3, clientX: 5})]});
            var seen = [];
            h.addEventListener('gotpointercapture', function (e) { seen.push('got' + e.pointerId); });
            h.addEventListener('lostpointercapture', function (e) { seen.push('lost' + e.pointerId); });
            var before = h.hasPointerCapture(7);
            h.setPointerCapture(7);
            var during = h.hasPointerCapture(7);
            var forId = globalThis.__diting_cdp.pointerCaptureFor(7) === h;
            globalThis.__diting_cdp.pointerCaptureRelease(7);
            return JSON.stringify({
                pe: [pe.pointerId, pe.pointerType, pe.isPrimary, pe instanceof MouseEvent],
                te: [te.touches.length, te.touches[0].identifier, te.touches[0].clientX, te instanceof UIEvent],
                before: before, during: during, forId: forId,
                after: h.hasPointerCapture(7), seen: seen,
                nat: Element.prototype.setPointerCapture.toString().indexOf('[native code]') >= 0,
                hideGlobalAbsent: globalThis.__diting_hide_list === undefined,
            });
        })()
        "#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(out.as_str().unwrap()).unwrap();
    assert_eq!(v["pe"], serde_json::json!([7, "", false, true]), "{v}");
    assert_eq!(v["te"], serde_json::json!([1, 3, 5, true]));
    assert_eq!(v["before"], false);
    assert_eq!(v["during"], true);
    assert_eq!(v["forId"], true);
    assert_eq!(v["after"], false);
    assert_eq!(v["seen"], serde_json::json!(["got7", "lost7"]));
    assert_eq!(v["nat"], true);
    assert_eq!(v["hideGlobalAbsent"], true);
    let hide_list: Vec<String> = rt.runtime.with_scope(|scope| {
        let g = scope.get_current_context().global(scope);
        let mut out = Vec::new();
        if let Some(arr) = diting_webidl::global_priv_get(scope, g, b"diting#g:hide_list")
            .and_then(|val| v8::Local::<v8::Array>::try_from(val).ok())
        {
            for i in 0..arr.length() {
                if let Some(item) = arr.get_index(scope, i) {
                    out.push(item.to_rust_string_lossy(scope));
                }
            }
        }
        out
    });
    assert!(
        hide_list.iter().any(|s| s == "__diting_cdp"),
        "expected __diting_cdp in private hide_list"
    );
}

/// M4 knife 3: the EventTarget family's INHERITANCE face. Chrome truth
/// (eventtarget-chain-truth-157.json, 43 keys; 157 re-truth 2026-11-06) pins, for all 155 non-DOM
/// interfaces of the family: the full prototype chain (constructor names per
/// level), that the trio is never an own member of a leaf prototype
/// (ownTrio), live listener/dispatch round-trips on constructible leaves,
/// and singleton instance links (performance/screen/navigator.*/… instanceof
/// their class AND EventTarget). The repair is GENERATED — global_surface.js
/// ET_CHAIN/ET_ALIAS/ET_SINGLETON tables, emitted by gen_globals_surface.py
/// from this same truth — plus three legacy shrinks: the _MseEventTarget
/// intermediate deleted (media_source.js extends EventTarget directly),
/// _MediaQueryList renamed to MediaQueryList (constructor-name face), and
/// VisualViewport's inert trio stubs deleted (listeners now really work).
///
/// SHADOWED_TRIO ratchets the residue: seven pre-M3 shims still own a
/// hand-rolled trio on their prototype — dispatch registries with live
/// delivery paths reading them (WebSocket/EventSource/BroadcastChannel read
/// _lbox; MessagePort owns a message-only queue; IDB maps listeners to
/// on-handlers; MediaQueryList feeds the mq-flush registry). Rewiring each
/// onto the native core is its own family knife; when one lands, remove its
/// name here.
#[test]
fn eventtarget_chains_match_chrome_truth_except_known_gaps() {
    // 刀56 emptied the ratchet: the seven socket-like shims dropped their
    // hand-rolled trio shadows and inherit the native EventTarget core, so
    // NO interface owns addEventListener/removeEventListener/dispatchEvent
    // outside Chrome's own list. The mechanism stays for any future shim.
    const SHADOWED_TRIO: &[&str] = &[];
    let mut rt = setup_runtime("<html><body></body></html>");
    let probe = include_str!("../../../../../tools/webplatform/chrome/eventtarget-chain-probe.js");
    let engine: serde_json::Value =
        serde_json::from_str(rt.evaluate(probe).unwrap().as_str().unwrap()).unwrap();
    let truth: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../tools/webplatform/chrome/eventtarget-chain-truth-157.json"
    ))
    .unwrap();
    let mut bad = Vec::new();
    for (k, want) in truth.as_object().unwrap() {
        let got = &engine[k];
        match k.as_str() {
            // every interface's chain: level names exactly, and no
            // engine-only chains Chrome's family doesn't have.
            "chains" => {
                for (n, wchain) in want.as_object().unwrap() {
                    let gchain = &got[n];
                    if gchain != wchain {
                        bad.push(format!("chains.{n}: engine {gchain} chrome {wchain}"));
                    }
                }
                // WebMCP: shipped by the engine ahead of the Chrome 157 capture.
                const WEBMCP_AHEAD: &[&str] = &["ModelContext", "ToolManager", "ToolSource"];
                for n in got.as_object().unwrap().keys() {
                    if want.get(n).is_none() && !WEBMCP_AHEAD.contains(&n.as_str()) {
                        bad.push(format!(
                            "chains.{n}: engine-only chain (not in Chrome truth)"
                        ));
                    }
                }
                continue;
            }
            // the trio must be inherited at every leaf; the hand-rolled
            // dispatch shims are the ratcheted exception.
            "ownTrio" => {
                let g: Vec<&str> = got
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap())
                    .collect();
                let w: Vec<&str> = want
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap())
                    .collect();
                let mut exp: Vec<&str> = w.clone();
                exp.extend_from_slice(SHADOWED_TRIO);
                exp.sort();
                let mut gs = g.clone();
                gs.sort();
                if gs != exp {
                    for n in &gs {
                        if !exp.contains(n) {
                            bad.push(format!("ownTrio: {n} owns the trio unexpectedly"));
                        }
                    }
                    for n in &exp {
                        if !gs.contains(n) {
                            bad.push(format!(
                                "ownTrio: {n} no longer shadows - remove it from SHADOWED_TRIO"
                            ));
                        }
                    }
                }
                continue;
            }
            _ => {}
        }
        if got != want {
            bad.push(format!("{k}:\n   engine {got}\n   chrome {want}"));
        }
    }
    assert!(
        bad.is_empty(),
        "{} probe(s) off:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// M4 knife 8: the UI event family (uievent-probe.js, 112 keys, real Chrome
/// 145): UIEvent / MouseEvent / WheelEvent / KeyboardEvent / InputEvent /
/// FocusEvent / CompositionEvent / PointerEvent. The bootstrap classes kept a
/// hand-picked slice of the init dictionary (92 of 111 behavior keys off); the
/// platform module `uievent` now owns the eight interfaces: own-member order,
/// arity, constants and prototype chain (`shape`), constructor errors
/// (argument count, `new`, non-object init), WebIDL dictionary conversions per
/// member type (long/ulong/short/ushort, truncating double, float32, DOMString,
/// Window/EventTarget/InputDeviceCapabilities unions) with Chrome's exact
/// "Failed to read the 'x' property from 'YInit'" wording, derived members
/// (`which`, layerX/offsetX/pageX, wheelDelta*, altitudeAngle/azimuthAngle <->
/// tiltX/tiltY bit-identical to Chrome's libm), getModifierState, init*
/// legacy initializers, and event inheritance. The offsetX/Y write of the
/// dispatch chokepoint goes through the hidden __diting_uiOffset hook.
#[tokio::test(flavor = "current_thread")]
async fn uievent_family_matches_chrome_truth() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let probe = include_str!("../../../../../tools/webplatform/chrome/uievent-probe.js");
    let result = rt
        .call_function_on_remote(&format!("() => ({})", probe), None, &[], true, true)
        .await
        .unwrap();
    let engine: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    let truth: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../tools/webplatform/chrome/uievent-truth-157.json"
    ))
    .unwrap();
    let mut bad = Vec::new();
    for (k, want) in truth.as_object().unwrap() {
        if k == "shape" {
            for (cls, tshape) in want.as_object().unwrap() {
                for (facet, tv) in tshape.as_object().unwrap() {
                    if &engine["shape"][cls][facet] != tv {
                        bad.push(format!(
                            "shape {cls}.{facet}:\n   engine {}\n   chrome {tv}",
                            engine["shape"][cls][facet]
                        ));
                    }
                }
            }
        } else if &engine[k] != want {
            bad.push(format!("{k}:\n   engine {}\n   chrome {want}", engine[k]));
        }
    }
    assert!(
        bad.is_empty(),
        "{} probe(s) off:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// M4 knife 37: the main window's prototype chain now contains Window.prototype and EventTarget.prototype
/// (`window instanceof EventTarget` was false; Chrome: true), while window event listeners still work through the
/// named-access holder that sits ahead of them.
#[tokio::test(flavor = "current_thread")]
async fn window_chain_reaches_event_target() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let v = rt
        .evaluate_remote(
            "(async () => { let n = 0; const f = () => { n++; }; window.addEventListener('zz', f); window.dispatchEvent(new Event('zz')); \
             window.removeEventListener('zz', f); window.dispatchEvent(new Event('zz')); \
             return [window instanceof EventTarget, window instanceof Window, Object.prototype.toString.call(window), n, typeof window.addEventListener]; })()",
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        v.value.unwrap(),
        serde_json::json!([true, true, "[object Window]", 1, "function"])
    );
}

#[test]
fn test_load_event_path_stops_at_document() {
    // DOM §4.5: a Document's get-the-parent is null for `load` — an element
    // or document load never reaches window listeners. github.com/settings
    // (2026-11-06) ran web-vitals' whenReady, a window capture 'load'
    // listener that re-registers a fresh one while readyState isn't
    // complete; with the document → window hop every <link> load doubled
    // the listeners — exponential sync work that pinned the pump ~100s.
    let mut rt = setup_runtime("<html><head></head><body></body></html>");
    let v = rt
        .evaluate(
            r#"(() => {
            let calls = 0;
            const R = () => { calls++; addEventListener('load', () => R(), true); };
            addEventListener('load', () => R(), true);
            let winHandler = 0;
            window.onload = () => { winHandler++; };
            const l = document.createElement('link');
            document.head.appendChild(l);
            let path = null;
            l.addEventListener('load', e => { path = e.composedPath().length; });
            for (let i = 0; i < 16; i++) l.dispatchEvent(new Event('load'));
            document.dispatchEvent(new Event('load'));
            let ping = 0;
            addEventListener('ping', () => { ping++; });
            l.dispatchEvent(new Event('ping', { bubbles: true }));
            return JSON.stringify({ calls, winHandler, path, ping });
        })()"#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(v.as_str().unwrap()).unwrap();
    assert_eq!(
        v["calls"], 0,
        "element/document load must not reach window capture listeners"
    );
    assert_eq!(v["winHandler"], 0, "nor window.onload");
    assert_eq!(
        v["path"], 4,
        "composedPath = [link, head, html, document], no window"
    );
    assert_eq!(v["ping"], 1, "non-load events still propagate to window");
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn iframe_mouse_and_pointer_events_use_iframe_realm_prototypes() {
    use super::super::{NativeMouseEvent, NativeMouseKind};
    use std::time::Duration;

    let mut rt = setup_runtime(r#"<!DOCTYPE html><html><body style="margin:0"></body></html>"#);
    rt.evaluate(
        r#"(() => {
            const f = document.createElement('iframe');
            f.id = 'f';
            f.style.cssText = 'position:fixed;left:20px;top:30px;width:200px;height:200px;border:0;padding:0;margin:0;';
            f.setAttribute('srcdoc', `<!DOCTYPE html><body style="margin:0;padding:0"><button id="btn" style="position:fixed;left:0;top:0;width:120px;height:120px">go</button><script>
                const btn = document.getElementById('btn');
                window.__log = [];
                const types = [
                    'pointerover', 'pointerenter', 'mouseover', 'mouseenter',
                    'pointerdown', 'mousedown', 'focus', 'focusin',
                    'gotpointercapture', 'pointermove', 'mousemove',
                    'pointerup', 'mouseup', 'click', 'lostpointercapture'
                ];
                for (const t of types) {
                    btn.addEventListener(t, (e) => {
                        window.__log.push({
                            type: e.type,
                            ownPE: e instanceof PointerEvent,
                            ownME: e instanceof MouseEvent,
                            ownFE: e instanceof FocusEvent,
                            ownE: e instanceof Event,
                            topPE: e instanceof top.PointerEvent,
                            topME: e instanceof top.MouseEvent,
                            topFE: e instanceof top.FocusEvent,
                            topE: e instanceof top.Event,
                            trusted: e.isTrusted,
                            docMatch: document === btn.ownerDocument,
                        });
                        if (t === 'pointerdown') {
                            btn.setPointerCapture(e.pointerId);
                        }
                    });
                }
            </script></body>`);
            document.body.appendChild(f);
        })()"#,
    )
    .unwrap();
    rt.resolve_promises_until(|_| false, 100).await;

    rt.evaluate(
        r#"(() => {
            const topWin = globalThis;
            const f = document.getElementById('f');
            const btn = f.contentDocument.getElementById('btn');
            topWin.__lostInFrameScope = false;
            btn.addEventListener('lostpointercapture', () => {
                topWin.__lostInFrameScope = (document === f.contentDocument);
            });
        })()"#,
    )
    .unwrap();

    let timeout = Duration::from_secs(5);
    rt.dispatch_mouse_event_native(
        NativeMouseEvent {
            kind: NativeMouseKind::Down,
            x: 60.0,
            y: 70.0,
            button_code: 0,
            buttons: 1,
            click_count: 1,
            modifiers: 0,
        },
        timeout,
    )
    .unwrap();
    rt.dispatch_mouse_event_native(
        NativeMouseEvent {
            kind: NativeMouseKind::Move,
            x: 65.0,
            y: 75.0,
            button_code: 0,
            buttons: 1,
            click_count: 0,
            modifiers: 0,
        },
        timeout,
    )
    .unwrap();
    rt.dispatch_mouse_event_native(
        NativeMouseEvent {
            kind: NativeMouseKind::Up,
            x: 65.0,
            y: 75.0,
            button_code: 0,
            buttons: 0,
            click_count: 1,
            modifiers: 0,
        },
        timeout,
    )
    .unwrap();

    let raw = rt
        .evaluate(
            r#"JSON.stringify({
                log: document.getElementById('f').contentWindow.__log,
                stillCaptured: document.getElementById('f').contentDocument.getElementById('btn').hasPointerCapture(1),
                lostInFrameScope: window.__lostInFrameScope,
            })"#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(raw.as_str().unwrap()).unwrap();
    assert_eq!(v["stillCaptured"], false, "capture released on Up: {v}");
    assert_eq!(
        v["lostInFrameScope"], true,
        "lostpointercapture runs in captured element frame scope: {v}"
    );
    let log = v["log"].as_array().expect("log array");
    let find = |ty: &str| {
        log.iter()
            .find(|e| e["type"].as_str() == Some(ty))
            .unwrap_or_else(|| panic!("missing event {ty} in {log:?}"))
    };
    for ty in [
        "pointerover",
        "pointerenter",
        "pointerdown",
        "gotpointercapture",
        "pointermove",
        "pointerup",
        "click",
        "lostpointercapture",
    ] {
        let e = find(ty);
        assert_eq!(e["ownPE"], true, "{ty} own PointerEvent: {e}");
        assert_eq!(e["ownME"], true, "{ty} own MouseEvent: {e}");
        assert_eq!(e["ownE"], true, "{ty} own Event: {e}");
        assert_eq!(e["topPE"], false, "{ty} must not be top.PointerEvent: {e}");
        assert_eq!(e["topME"], false, "{ty} must not be top.MouseEvent: {e}");
        assert_eq!(e["topE"], false, "{ty} must not be top.Event: {e}");
        assert_eq!(e["trusted"], true, "{ty} must be trusted: {e}");
        assert_eq!(e["docMatch"], true, "{ty} docMatch: {e}");
    }
    for ty in [
        "mouseover",
        "mouseenter",
        "mousedown",
        "mousemove",
        "mouseup",
    ] {
        let e = find(ty);
        assert_eq!(e["ownME"], true, "{ty} own MouseEvent: {e}");
        assert_eq!(e["ownE"], true, "{ty} own Event: {e}");
        assert_eq!(e["topME"], false, "{ty} must not be top.MouseEvent: {e}");
        assert_eq!(e["topE"], false, "{ty} must not be top.Event: {e}");
        assert_eq!(e["trusted"], true, "{ty} must be trusted: {e}");
    }
    for ty in ["focus", "focusin"] {
        let e = find(ty);
        assert_eq!(e["ownFE"], true, "{ty} own FocusEvent: {e}");
        assert_eq!(e["ownE"], true, "{ty} own Event: {e}");
        assert_eq!(e["topFE"], false, "{ty} must not be top.FocusEvent: {e}");
        assert_eq!(e["topE"], false, "{ty} must not be top.Event: {e}");
        assert_eq!(e["trusted"], true, "{ty} must be trusted: {e}");
    }
    let idx = |ty: &str| {
        log.iter()
            .position(|e| e["type"].as_str() == Some(ty))
            .unwrap()
    };
    assert!(
        idx("click") < idx("lostpointercapture"),
        "lostpointercapture fires after click on Up: {log:?}"
    );
}

#[test]
fn pointer_capture_long_coercion_recapture_and_disconnected_guard() {
    let mut rt = setup_runtime(r#"<html><body><div id="a"></div><div id="b"></div></body></html>"#);
    let raw = rt
        .evaluate(
            r#"(() => {
                const a = document.getElementById('a');
                const b = document.getElementById('b');
                const events = [];
                for (const [name, el] of [['a', a], ['b', b]]) {
                    for (const t of ['gotpointercapture', 'lostpointercapture']) {
                        el.addEventListener(t, (e) => {
                            events.push({
                                el: name,
                                type: t,
                                pid: e.pointerId,
                                pidType: typeof e.pointerId,
                                trusted: e.isTrusted,
                                viewIsWin: e.view === window,
                                hasNow: el.hasPointerCapture(e.pointerId),
                            });
                        });
                    }
                }

                // 1. Disconnected element throws InvalidStateError DOMException.
                const detached = document.createElement('div');
                let detachedErr = null;
                try {
                    detached.setPointerCapture(1);
                } catch (e) {
                    detachedErr = [e instanceof DOMException, e.name];
                }

                // 2. Symbol throws TypeError on set/has/release.
                const symErrs = [];
                for (const fn of [
                    () => a.setPointerCapture(Symbol()),
                    () => a.hasPointerCapture(Symbol()),
                    () => a.releasePointerCapture(Symbol()),
                ]) {
                    try {
                        fn();
                        symErrs.push('no-throw');
                    } catch (e) {
                        symErrs.push(e instanceof TypeError ? 'TypeError' : e.name);
                    }
                }

                // 3. WebIDL long coercion: "7" -> 7, 7.9 -> 7, 2^32 + 7 -> 7.
                a.setPointerCapture('7');
                const hasNum = a.hasPointerCapture(7);
                const hasFrac = a.hasPointerCapture(7.9);
                const hasWrap = a.hasPointerCapture(4294967296 + 7);
                // Re-capturing same id on same element is a no-op (no duplicate gotpointercapture).
                a.setPointerCapture(7.4);
                const countAfterSame = events.length;

                // 4. Re-capturing on another element fires lostpointercapture on old BEFORE gotpointercapture on new.
                b.setPointerCapture('7.9');
                const hasAAfterTransfer = a.hasPointerCapture(7);
                const hasBAfterTransfer = b.hasPointerCapture(7);

                // 5. Poisoned PointerEvent / dispatchEvent cannot break capture release dispatch.
                const origPE = window.PointerEvent;
                window.PointerEvent = function () { throw new Error('poisoned ctor'); };
                b.dispatchEvent = function () { throw new Error('poisoned dispatch'); };
                b.releasePointerCapture(7.9);
                window.PointerEvent = origPE;
                delete b.dispatchEvent;
                const hasBAfterRelease = b.hasPointerCapture(7);

                return JSON.stringify({
                    detachedErr,
                    detachedHas: detached.hasPointerCapture(1),
                    symErrs,
                    hasNum,
                    hasFrac,
                    hasWrap,
                    countAfterSame,
                    hasAAfterTransfer,
                    hasBAfterTransfer,
                    hasBAfterRelease,
                    events,
                });
            })()"#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(raw.as_str().unwrap()).unwrap();
    assert_eq!(
        v["detachedErr"],
        serde_json::json!([true, "InvalidStateError"]),
        "{v}"
    );
    assert_eq!(v["detachedHas"], false, "{v}");
    assert_eq!(
        v["symErrs"],
        serde_json::json!(["TypeError", "TypeError", "TypeError"]),
        "{v}"
    );
    assert_eq!(v["hasNum"], true, "{v}");
    assert_eq!(v["hasFrac"], true, "{v}");
    assert_eq!(v["hasWrap"], true, "{v}");
    assert_eq!(
        v["countAfterSame"], 1,
        "no duplicate gotpointercapture: {v}"
    );
    assert_eq!(v["hasAAfterTransfer"], false, "{v}");
    assert_eq!(v["hasBAfterTransfer"], true, "{v}");
    assert_eq!(v["hasBAfterRelease"], false, "{v}");
    assert_eq!(
        v["events"],
        serde_json::json!([
            { "el": "a", "type": "gotpointercapture", "pid": 7, "pidType": "number", "trusted": true, "viewIsWin": true, "hasNow": true },
            { "el": "a", "type": "lostpointercapture", "pid": 7, "pidType": "number", "trusted": true, "viewIsWin": true, "hasNow": false },
            { "el": "b", "type": "gotpointercapture", "pid": 7, "pidType": "number", "trusted": true, "viewIsWin": true, "hasNow": true },
            { "el": "b", "type": "lostpointercapture", "pid": 7, "pidType": "number", "trusted": true, "viewIsWin": true, "hasNow": false },
        ]),
        "{v}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn pointer_capture_cleaned_up_on_iframe_navigation_and_detach() {
    let mut rt = setup_runtime(r#"<html><body><div id="top-el"></div></body></html>"#);
    rt.evaluate(
        r#"(() => {
            const f1 = document.createElement('iframe');
            f1.id = 'f1';
            f1.setAttribute('srcdoc', '<body><div id="a">a</div></body>');
            document.body.appendChild(f1);

            const f2 = document.createElement('iframe');
            f2.id = 'f2';
            f2.setAttribute('srcdoc', '<body><div id="b">b</div></body>');
            document.body.appendChild(f2);
        })()"#,
    )
    .unwrap();
    rt.resolve_promises_until(|_| false, 100).await;

    let before = rt
        .evaluate_privileged(
            r#"(() => {
                const topEl = document.getElementById('top-el');
                const f1 = document.getElementById('f1');
                const f2 = document.getElementById('f2');
                window.__a = f1.contentDocument.getElementById('a');
                window.__b = f2.contentDocument.getElementById('b');
                window.__lostNav = 0;
                window.__lostDetach = 0;
                window.__a.addEventListener('lostpointercapture', () => { window.__lostNav++; });
                window.__b.addEventListener('lostpointercapture', () => { window.__lostDetach++; });
                window.__a.setPointerCapture(11);
                window.__b.setPointerCapture(12);
                topEl.setPointerCapture(13);
                const snap = {
                    aCap: globalThis.__diting_cdp.pointerCaptureFor(11) === window.__a,
                    bCap: globalThis.__diting_cdp.pointerCaptureFor(12) === window.__b,
                    tCap: globalThis.__diting_cdp.pointerCaptureFor(13) === topEl,
                };
                f1.setAttribute('srcdoc', '<body><div id="a2">a2</div></body>');
                f2.remove();
                return JSON.stringify(snap);
            })()"#,
        )
        .unwrap();
    let bv: serde_json::Value = serde_json::from_str(before.as_str().unwrap()).unwrap();
    assert_eq!(bv["aCap"], true, "{bv}");
    assert_eq!(bv["bCap"], true, "{bv}");
    assert_eq!(bv["tCap"], true, "{bv}");

    rt.resolve_promises_until(|_| false, 100).await;

    let after = rt
        .evaluate_privileged(
            r#"JSON.stringify({
                for11: globalThis.__diting_cdp.pointerCaptureFor(11) === null,
                for12: globalThis.__diting_cdp.pointerCaptureFor(12) === null,
                for13: globalThis.__diting_cdp.pointerCaptureFor(13) === document.getElementById('top-el'),
                aHas: window.__a.hasPointerCapture(11),
                bHas: window.__b.hasPointerCapture(12),
                lostNav: window.__lostNav,
                lostDetach: window.__lostDetach,
            })"#,
        )
        .unwrap();
    let av: serde_json::Value = serde_json::from_str(after.as_str().unwrap()).unwrap();
    assert_eq!(av["for11"], true, "capture cleaned up on iframe nav: {av}");
    assert_eq!(
        av["for12"], true,
        "capture cleaned up on iframe detach: {av}"
    );
    assert_eq!(av["for13"], true, "unrelated top capture kept: {av}");
    assert_eq!(av["aHas"], false, "{av}");
    assert_eq!(av["bHas"], false, "{av}");
    assert_eq!(av["lostNav"], 0, "no event fired on unloading doc: {av}");
    assert_eq!(av["lostDetach"], 0, "no event fired on detached doc: {av}");
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn nested_iframe_pointer_capture_coordinate_mapping() {
    use super::super::{NativeMouseEvent, NativeMouseKind};
    use std::time::Duration;

    let mut rt = setup_runtime(r#"<!DOCTYPE html><html><body style="margin:0"></body></html>"#);
    rt.evaluate(
        r#"(() => {
            const outer = document.createElement('iframe');
            outer.id = 'outer';
            outer.style.cssText = 'position:fixed;left:40px;top:30px;width:300px;height:300px;border:0;padding:0;margin:0;';
            outer.setAttribute(
                'srcdoc',
                '<!DOCTYPE html><body style="margin:0;padding:0"><iframe id="inner" style="position:fixed;left:20px;top:15px;width:200px;height:200px;border:0;padding:0;margin:0;"></iframe></body>'
            );
            document.body.appendChild(outer);
        })()"#,
    )
    .unwrap();
    rt.resolve_promises_until(|_| false, 100).await;

    rt.evaluate(
        r#"(() => {
            const inner = document.getElementById('outer').contentDocument.getElementById('inner');
            inner.setAttribute('srcdoc', `<!DOCTYPE html><body style="margin:0;padding:0">
                <div id="box" style="position:fixed;left:0;top:0;width:80px;height:80px"></div>
                <div id="host" style="position:fixed;left:0;top:100px;width:80px;height:80px"></div>
                <script>
                    const box = document.getElementById('box');
                    window.__boxLog = [];
                    for (const t of ['pointerdown', 'pointermove', 'pointerup', 'lostpointercapture']) {
                        box.addEventListener(t, (e) => {
                            window.__boxLog.push({
                                type: t,
                                x: Math.round(e.clientX),
                                y: Math.round(e.clientY),
                                ownPE: e instanceof PointerEvent,
                                topPE: e instanceof top.PointerEvent,
                            });
                            if (t === 'pointerdown') box.setPointerCapture(e.pointerId);
                        });
                    }
                    const sr = document.getElementById('host').attachShadow({ mode: 'open' });
                    const cap = document.createElement('div');
                    cap.id = 'cap';
                    cap.style.cssText = 'position:fixed;left:0;top:100px;width:80px;height:80px';
                    sr.appendChild(cap);
                    window.__shadowCap = cap;
                    window.__shadowLog = [];
                    for (const t of ['pointermove', 'pointerup', 'lostpointercapture']) {
                        cap.addEventListener(t, (e) => {
                            window.__shadowLog.push({
                                type: t,
                                x: Math.round(e.clientX),
                                y: Math.round(e.clientY),
                                ownPE: e instanceof PointerEvent,
                                topPE: e instanceof top.PointerEvent,
                            });
                        });
                    }
                </script></body>`);
        })()"#,
    )
    .unwrap();
    rt.resolve_promises_until(|_| false, 100).await;

    let timeout = Duration::from_secs(5);
    // Part A: Down inside nested inner iframe #box (outer 40,30 + inner 20,15 = 60,45) -> (15, 15).
    rt.dispatch_mouse_event_native(
        NativeMouseEvent {
            kind: NativeMouseKind::Down,
            x: 75.0,
            y: 60.0,
            button_code: 0,
            buttons: 1,
            click_count: 1,
            modifiers: 0,
        },
        timeout,
    )
    .unwrap();
    // Drag outside both iframes to top (5, 5) -> captured #box maps to (-55, -40).
    rt.dispatch_mouse_event_native(
        NativeMouseEvent {
            kind: NativeMouseKind::Move,
            x: 5.0,
            y: 5.0,
            button_code: 0,
            buttons: 1,
            click_count: 0,
            modifiers: 0,
        },
        timeout,
    )
    .unwrap();
    rt.dispatch_mouse_event_native(
        NativeMouseEvent {
            kind: NativeMouseKind::Up,
            x: 5.0,
            y: 5.0,
            button_code: 0,
            buttons: 0,
            click_count: 1,
            modifiers: 0,
        },
        timeout,
    )
    .unwrap();

    // Part B: ShadowRoot element inside nested inner iframe holds pointer capture.
    rt.evaluate(
        r#"(() => {
            const innerWin = document.getElementById('outer').contentDocument.getElementById('inner').contentWindow;
            innerWin.__shadowCap.setPointerCapture(1);
        })()"#,
    )
    .unwrap();
    rt.dispatch_mouse_event_native(
        NativeMouseEvent {
            kind: NativeMouseKind::Move,
            x: 110.0,
            y: 95.0,
            button_code: 0,
            buttons: 1,
            click_count: 0,
            modifiers: 0,
        },
        timeout,
    )
    .unwrap();
    rt.dispatch_mouse_event_native(
        NativeMouseEvent {
            kind: NativeMouseKind::Up,
            x: 120.0,
            y: 105.0,
            button_code: 0,
            buttons: 0,
            click_count: 1,
            modifiers: 0,
        },
        timeout,
    )
    .unwrap();

    let raw = rt
        .evaluate(
            r#"(() => {
                const iw = document.getElementById('outer').contentDocument.getElementById('inner').contentWindow;
                return JSON.stringify({
                    boxLog: iw.__boxLog,
                    shadowLog: iw.__shadowLog,
                    shadowStillCap: iw.__shadowCap.hasPointerCapture(1),
                });
            })()"#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(raw.as_str().unwrap()).unwrap();
    assert_eq!(v["shadowStillCap"], false, "{v}");
    assert_eq!(
        v["boxLog"],
        serde_json::json!([
            { "type": "pointerdown", "x": 15, "y": 15, "ownPE": true, "topPE": false },
            { "type": "pointermove", "x": -55, "y": -40, "ownPE": true, "topPE": false },
            { "type": "pointerup", "x": -55, "y": -40, "ownPE": true, "topPE": false },
            { "type": "lostpointercapture", "x": 0, "y": 0, "ownPE": true, "topPE": false },
        ]),
        "{v}"
    );
    assert_eq!(
        v["shadowLog"],
        serde_json::json!([
            { "type": "pointermove", "x": 50, "y": 50, "ownPE": true, "topPE": false },
            { "type": "pointerup", "x": 60, "y": 60, "ownPE": true, "topPE": false },
            { "type": "lostpointercapture", "x": 0, "y": 0, "ownPE": true, "topPE": false },
        ]),
        "{v}"
    );
}

#[cfg(feature = "screenshot")]
#[test]
fn mouse_and_pointer_event_fields_modifiers_buttons_button_and_movement() {
    use super::super::{NativeMouseEvent, NativeMouseKind};
    use std::time::Duration;

    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><body style="margin:0">
            <div id="a" style="position:fixed;left:0;top:0;width:100px;height:100px">A</div>
            <div id="b" style="position:fixed;left:100px;top:0;width:100px;height:100px">B</div>
        </body></html>"#,
    );
    rt.evaluate(
        r#"(() => {
            window.__ev = [];
            const types = [
                'pointerover', 'pointerenter', 'pointerout', 'pointerleave',
                'mouseover', 'mouseenter', 'mouseout', 'mouseleave',
                'pointerdown', 'mousedown', 'pointermove', 'mousemove',
                'pointerup', 'mouseup', 'auxclick', 'click',
            ];
            for (const id of ['a', 'b']) {
                const el = document.getElementById(id);
                for (const t of types) {
                    el.addEventListener(t, (e) => {
                        window.__ev.push({
                            el: id,
                            type: e.type,
                            button: e.button,
                            buttons: e.buttons,
                            alt: e.altKey,
                            ctrl: e.ctrlKey,
                            meta: e.metaKey,
                            shift: e.shiftKey,
                            mx: e.movementX,
                            my: e.movementY,
                        });
                    });
                }
            }
        })()"#,
    )
    .unwrap();

    let timeout = Duration::from_secs(5);
    // 1. Down on #a at (50, 50) with Alt|Ctrl|Shift (1|2|8 = 11) and buttons=1.
    rt.dispatch_mouse_event_native(
        NativeMouseEvent {
            kind: NativeMouseKind::Down,
            x: 50.0,
            y: 50.0,
            button_code: 0,
            buttons: 1,
            click_count: 1,
            modifiers: 1 | 2 | 8,
        },
        timeout,
    )
    .unwrap();
    // 2. Five sub-pixel moves of +0.4 px each: 50.0 -> 52.0 (Meta|Shift = 12).
    //    Sum of movementX/movementY must telescope to exact +2 (not drift to 0).
    for step in 1..=5 {
        let p = 50.0 + 0.4 * (step as f64);
        rt.dispatch_mouse_event_native(
            NativeMouseEvent {
                kind: NativeMouseKind::Move,
                x: p,
                y: p,
                button_code: 0,
                buttons: 1,
                click_count: 0,
                modifiers: 4 | 8,
            },
            timeout,
        )
        .unwrap();
    }
    // 3. Move onto #b at (150, 50) with Ctrl (2) and buttons=1 -> tests hover leave/enter forwarding.
    rt.dispatch_mouse_event_native(
        NativeMouseEvent {
            kind: NativeMouseKind::Move,
            x: 150.0,
            y: 50.0,
            button_code: 0,
            buttons: 1,
            click_count: 0,
            modifiers: 2,
        },
        timeout,
    )
    .unwrap();
    // 4. Up back over #a at (50, 50) with Alt (1) -> hover_move on Up forwards buttons=0, modifiers=Alt.
    rt.dispatch_mouse_event_native(
        NativeMouseEvent {
            kind: NativeMouseKind::Up,
            x: 50.0,
            y: 50.0,
            button_code: 0,
            buttons: 0,
            click_count: 1,
            modifiers: 1,
        },
        timeout,
    )
    .unwrap();
    // 5. Right-button Down + Up on #b -> button=2 on pointerdown/mousedown/pointerup/mouseup/auxclick.
    rt.dispatch_mouse_event_native(
        NativeMouseEvent {
            kind: NativeMouseKind::Down,
            x: 150.0,
            y: 50.0,
            button_code: 2,
            buttons: 2,
            click_count: 1,
            modifiers: 8,
        },
        timeout,
    )
    .unwrap();
    rt.dispatch_mouse_event_native(
        NativeMouseEvent {
            kind: NativeMouseKind::Up,
            x: 150.0,
            y: 50.0,
            button_code: 2,
            buttons: 0,
            click_count: 1,
            modifiers: 8,
        },
        timeout,
    )
    .unwrap();

    let raw = rt.evaluate("JSON.stringify(window.__ev)").unwrap();
    let evs: Vec<serde_json::Value> = serde_json::from_str(raw.as_str().unwrap()).unwrap();

    let find_first = |el: &str, ty: &str| {
        evs.iter()
            .find(|e| e["el"].as_str() == Some(el) && e["type"].as_str() == Some(ty))
            .unwrap_or_else(|| panic!("missing {el}:{ty} in {evs:?}"))
    };
    for ty in ["pointerover", "pointerenter"] {
        let e = find_first("a", ty);
        assert_eq!(e["button"], -1, "{ty} button=-1: {e}");
        assert_eq!(e["buttons"], 1, "{ty} buttons=1: {e}");
        assert_eq!(
            (
                e["alt"].as_bool(),
                e["ctrl"].as_bool(),
                e["meta"].as_bool(),
                e["shift"].as_bool(),
            ),
            (Some(true), Some(true), Some(false), Some(true)),
            "{ty} modifiers: {e}"
        );
    }
    for ty in ["mouseover", "mouseenter"] {
        let e = find_first("a", ty);
        assert_eq!(e["button"], 0, "{ty} button=0: {e}");
        assert_eq!(e["buttons"], 1, "{ty} buttons=1: {e}");
        assert_eq!(
            (
                e["alt"].as_bool(),
                e["ctrl"].as_bool(),
                e["meta"].as_bool(),
                e["shift"].as_bool(),
            ),
            (Some(true), Some(true), Some(false), Some(true)),
            "{ty} modifiers: {e}"
        );
    }

    let a_pm: Vec<_> = evs
        .iter()
        .filter(|e| e["el"].as_str() == Some("a") && e["type"].as_str() == Some("pointermove"))
        .collect();
    let a_mm: Vec<_> = evs
        .iter()
        .filter(|e| e["el"].as_str() == Some("a") && e["type"].as_str() == Some("mousemove"))
        .collect();
    assert_eq!(a_pm.len(), 5, "{a_pm:?}");
    assert_eq!(a_mm.len(), 5, "{a_mm:?}");
    let sum_pm_x: i64 = a_pm.iter().map(|e| e["mx"].as_i64().unwrap()).sum();
    let sum_pm_y: i64 = a_pm.iter().map(|e| e["my"].as_i64().unwrap()).sum();
    let sum_mm_x: i64 = a_mm.iter().map(|e| e["mx"].as_i64().unwrap()).sum();
    let sum_mm_y: i64 = a_mm.iter().map(|e| e["my"].as_i64().unwrap()).sum();
    assert_eq!(
        (sum_pm_x, sum_pm_y),
        (2, 2),
        "pointermove telescoping: {a_pm:?}"
    );
    assert_eq!(
        (sum_mm_x, sum_mm_y),
        (2, 2),
        "mousemove telescoping: {a_mm:?}"
    );
    for e in &a_pm {
        assert_eq!(e["button"], -1, "pointermove button=-1: {e}");
        assert_eq!(e["buttons"], 1, "pointermove buttons=1: {e}");
        assert_eq!(e["meta"], true, "{e}");
        assert_eq!(e["shift"], true, "{e}");
    }
    for e in &a_mm {
        assert_eq!(e["button"], 0, "mousemove button=0: {e}");
        assert_eq!(e["buttons"], 1, "mousemove buttons=1: {e}");
    }

    for (el, ty, exp_btn) in [
        ("a", "pointerout", -1),
        ("a", "pointerleave", -1),
        ("b", "pointerover", -1),
        ("b", "pointerenter", -1),
        ("a", "mouseout", 0),
        ("a", "mouseleave", 0),
        ("b", "mouseover", 0),
        ("b", "mouseenter", 0),
    ] {
        let e = evs
            .iter()
            .find(|e| {
                e["el"].as_str() == Some(el)
                    && e["type"].as_str() == Some(ty)
                    && e["ctrl"] == true
                    && e["alt"] == false
            })
            .unwrap_or_else(|| panic!("missing Move transition {el}:{ty} in {evs:?}"));
        assert_eq!(e["button"], exp_btn, "{el}:{ty}: {e}");
        assert_eq!(e["buttons"], 1, "{el}:{ty}: {e}");
    }
    let b_pm = find_first("b", "pointermove");
    assert_eq!(b_pm["button"], -1, "{b_pm}");
    assert_eq!(
        (b_pm["mx"].as_i64(), b_pm["my"].as_i64()),
        (Some(98), Some(-2)),
        "{b_pm}"
    );

    for (el, ty, exp_btn) in [
        ("b", "pointerout", -1),
        ("b", "pointerleave", -1),
        ("a", "pointerover", -1),
        ("a", "pointerenter", -1),
        ("b", "mouseout", 0),
        ("a", "mouseover", 0),
    ] {
        let e = evs
            .iter()
            .find(|e| {
                e["el"].as_str() == Some(el)
                    && e["type"].as_str() == Some(ty)
                    && e["alt"] == true
                    && e["ctrl"] == false
            })
            .unwrap_or_else(|| panic!("missing Up transition {el}:{ty} in {evs:?}"));
        assert_eq!(e["button"], exp_btn, "Up {el}:{ty}: {e}");
        assert_eq!(e["buttons"], 0, "Up {el}:{ty} buttons=0: {e}");
    }

    for (ty, exp_btns) in [
        ("pointerdown", 2),
        ("mousedown", 2),
        ("pointerup", 0),
        ("mouseup", 0),
        ("auxclick", 0),
    ] {
        let e = find_first("b", ty);
        assert_eq!(e["button"], 2, "right {ty}: {e}");
        assert_eq!(e["buttons"], exp_btns, "right {ty}: {e}");
        assert_eq!(e["shift"], true, "right {ty}: {e}");
    }
}

#[cfg(feature = "screenshot")]
#[test]
fn touch_tap_synthesizes_bubbling_click_and_active_state() {
    use super::super::{NativeTouchKind, NativeTouchPoint};
    use std::time::Duration;

    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><body style="margin:0">
            <div id="board" style="position:fixed;left:0;top:0;width:200px;height:200px">
                <div class="cell" data-idx="40" style="position:fixed;left:10px;top:10px;width:80px;height:80px">40</div>
                <div class="cell" data-idx="41" style="position:fixed;left:100px;top:10px;width:80px;height:80px">41</div>
            </div>
        </body></html>"#,
    );
    rt.evaluate(
        r#"(() => {
            window.__log = [];
            window.__delegated = [];
            const board = document.getElementById('board');
            const c40 = document.querySelector('.cell[data-idx="40"]');
            const c41 = document.querySelector('.cell[data-idx="41"]');
            for (const ty of ['pointerdown', 'touchstart', 'pointerup', 'touchend', 'mousedown', 'mouseup', 'click']) {
                c40.addEventListener(ty, (e) => {
                    window.__log.push({
                        type: e.type,
                        active: c40.matches(':active'),
                        trusted: e.isTrusted,
                        pt: e.pointerType || null,
                    });
                });
            }
            board.addEventListener('click', (e) => {
                const cell = e.target && e.target.closest ? e.target.closest('.cell') : null;
                window.__delegated.push({
                    idx: cell ? cell.getAttribute('data-idx') : null,
                    pt: e.pointerType || null,
                    trusted: e.isTrusted,
                });
            });
            c41.addEventListener('touchstart', (e) => e.preventDefault());
        })()"#,
    )
    .unwrap();

    let timeout = Duration::from_secs(5);
    let pt40 = NativeTouchPoint {
        id: 7,
        x: 50.0,
        y: 50.0,
        radius_x: 10.0,
        radius_y: 10.0,
        rotation_angle: 0.0,
        force: 1.0,
    };
    rt.dispatch_touch_native(NativeTouchKind::Start, &[pt40], timeout)
        .unwrap();
    let active_while_down = rt
        .evaluate(r#"document.querySelector('.cell[data-idx="40"]').matches(':active')"#)
        .unwrap();
    assert_eq!(active_while_down, serde_json::json!(true));

    rt.dispatch_touch_native(
        NativeTouchKind::End,
        &[NativeTouchPoint { force: 0.0, ..pt40 }],
        timeout,
    )
    .unwrap();
    let active_after_up = rt
        .evaluate(r#"document.querySelector('.cell[data-idx="40"]').matches(':active')"#)
        .unwrap();
    assert_eq!(active_after_up, serde_json::json!(false));

    // Touch on c41 where touchstart calls preventDefault() must suppress click.
    let pt41 = NativeTouchPoint {
        id: 8,
        x: 140.0,
        y: 50.0,
        radius_x: 10.0,
        radius_y: 10.0,
        rotation_angle: 0.0,
        force: 1.0,
    };
    rt.dispatch_touch_native(NativeTouchKind::Start, &[pt41], timeout)
        .unwrap();
    rt.dispatch_touch_native(
        NativeTouchKind::End,
        &[NativeTouchPoint { force: 0.0, ..pt41 }],
        timeout,
    )
    .unwrap();

    let raw = rt
        .evaluate("JSON.stringify({ log: window.__log, delegated: window.__delegated })")
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(raw.as_str().unwrap()).unwrap();
    let types: Vec<&str> = v["log"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        vec![
            "pointerdown",
            "touchstart",
            "pointerup",
            "touchend",
            "mousedown",
            "mouseup",
            "click",
        ],
        "unexpected touch tap event order: {v}"
    );
    assert_eq!(v["log"][1]["active"], true, "active during touchstart: {v}");
    assert_eq!(v["log"][3]["active"], false, "cleared on touchend: {v}");
    assert_eq!(v["log"][6]["pt"], "touch", "click pointerType=touch: {v}");
    assert_eq!(v["log"][6]["trusted"], true, "click isTrusted: {v}");
    assert_eq!(
        v["delegated"],
        serde_json::json!([{ "idx": "40", "pt": "touch", "trusted": true }]),
        "c40 delegated click must fire and c41 prevented touchstart must suppress click: {v}"
    );
}

#[cfg(feature = "screenshot")]
#[test]
fn touch_drag_scrolls_local_overflow_container_and_suppresses_click() {
    use super::super::{NativeTouchKind, NativeTouchPoint};
    use std::time::Duration;

    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><body style="margin:0">
            <div id="scroller" style="position:fixed;left:0;top:0;width:300px;height:300px;overflow-y:auto">
                <div id="inner" style="width:280px;height:1200px">tall content</div>
            </div>
        </body></html>"#,
    );
    rt.evaluate(
        r#"(() => {
            const sc = document.getElementById('scroller');
            window.__scrollEvents = [];
            window.__clicks = 0;
            sc.addEventListener('scroll', () => window.__scrollEvents.push('scroll'));
            sc.addEventListener('scrollend', () => window.__scrollEvents.push('scrollend'));
            document.addEventListener('click', () => { window.__clicks += 1; });
        })()"#,
    )
    .unwrap();

    let timeout = Duration::from_secs(5);
    let mk = |y: f64, force: f64| NativeTouchPoint {
        id: 1,
        x: 100.0,
        y,
        radius_x: 10.0,
        radius_y: 10.0,
        rotation_angle: 0.0,
        force,
    };
    rt.dispatch_touch_native(NativeTouchKind::Start, &[mk(240.0, 1.0)], timeout)
        .unwrap();
    rt.dispatch_touch_native(NativeTouchKind::Move, &[mk(120.0, 1.0)], timeout)
        .unwrap();
    rt.dispatch_touch_native(NativeTouchKind::End, &[mk(120.0, 0.0)], timeout)
        .unwrap();

    let raw = rt
        .evaluate(
            r#"JSON.stringify({
                scrollTop: document.getElementById('scroller').scrollTop,
                events: window.__scrollEvents,
                clicks: window.__clicks,
            })"#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(raw.as_str().unwrap()).unwrap();
    let st = v["scrollTop"].as_f64().unwrap();
    assert!(st > 100.0, "expected scrollTop > 100, got {v}");
    assert!(
        v["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e == "scroll"),
        "expected scroll event: {v}"
    );
    assert!(
        v["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e == "scrollend"),
        "expected scrollend event: {v}"
    );
    assert_eq!(v["clicks"], 0, "touch scroll must suppress click: {v}");
}

#[cfg(feature = "screenshot")]
#[test]
fn native_scroll_op_scrolls_local_overflow_container_and_reports_truth() {
    use super::super::NativeInputOp;
    use std::time::Duration;

    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><body style="margin:0">
            <div id="scroller" style="position:fixed;left:0;top:0;width:300px;height:300px;overflow-y:auto">
                <div style="width:280px;height:600px">content</div>
            </div>
        </body></html>"#,
    );
    let timeout = Duration::from_secs(5);
    let op = NativeInputOp::Scroll {
        dx: 0.0,
        dy: 200.0,
        x: None,
        y: None,
        selector: None,
    };
    let r1 = rt.dispatch_native_input(&op, timeout).unwrap();
    assert_eq!(r1["scrolled"], true, "first scroll must succeed: {r1}");
    assert_eq!(r1["scroll_top"].as_f64(), Some(200.0), "{r1}");

    let r2 = rt.dispatch_native_input(&op, timeout).unwrap();
    assert_eq!(r2["scrolled"], true, "second scroll reaches bottom: {r2}");
    assert_eq!(r2["scroll_top"].as_f64(), Some(300.0), "{r2}");

    let r3 = rt.dispatch_native_input(&op, timeout).unwrap();
    assert_eq!(
        r3["scrolled"], false,
        "at bottom must report scrolled=false: {r3}"
    );
    assert_eq!(r3["scroll_top"].as_f64(), Some(300.0), "{r3}");
}

#[cfg(feature = "screenshot")]
#[test]
fn hit_test_selector_returns_concise_selector_with_data_attr() {
    use super::super::NativeInputOp;
    use std::time::Duration;

    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><body style="margin:0">
            <div class="cell active" data-idx="40" style="position:fixed;left:10px;top:10px;width:60px;height:60px">40</div>
            <button class="pad-btn" data-num="7" style="position:fixed;left:90px;top:10px;width:60px;height:60px">7</button>
            <button id="btn-clear" class="pad-btn" data-num="0" style="position:fixed;left:170px;top:10px;width:60px;height:60px">Clear</button>
        </body></html>"#,
    );
    let timeout = Duration::from_secs(5);
    assert_eq!(
        rt.hit_test_selector_native(40.0, 40.0, timeout).unwrap(),
        Some(".cell[data-idx='40']".to_string())
    );
    assert_eq!(
        rt.dispatch_native_input(
            &NativeInputOp::HitTestSelector { x: 120.0, y: 40.0 },
            timeout
        )
        .unwrap(),
        serde_json::json!(".pad-btn[data-num='7']")
    );
    assert_eq!(
        rt.hit_test_selector_native(200.0, 40.0, timeout).unwrap(),
        Some("#btn-clear".to_string())
    );
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn active_css_anims_tracks_running_paused_finished_and_raf_cadence() {
    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><head><style>
            @keyframes fade { from { opacity: 0; } to { opacity: 1; } }
            .go { animation: fade 60ms linear forwards; }
            .paused { animation-play-state: paused; }
        </style></head><body><div id="box">hi</div></body></html>"#,
    );

    // Static page has 0 active animations and default 8ms rAF cadence.
    assert_eq!(
        diting_webidl::realm_state::active_css_anim_count_ref(&rt.runtime),
        0
    );
    assert!(!diting_webidl::realm_state::has_active_css_animations_ref(
        &rt.runtime
    ));
    assert_eq!(diting_webidl::realm_state::raf_frame_ms_ref(&rt.runtime), 8);
    diting_webidl::realm_state::set_raf_frame_ms_ref(&rt.runtime, 16);
    assert_eq!(
        diting_webidl::realm_state::raf_frame_ms_ref(&rt.runtime),
        16
    );

    // Start finite animation -> active count rises to 1.
    rt.evaluate(r#"document.getElementById('box').className = 'go'"#)
        .unwrap();
    let _ = rt.run_event_loop_bounded(15).await;
    assert_eq!(
        diting_webidl::realm_state::active_css_anim_count_ref(&rt.runtime),
        1
    );
    assert!(diting_webidl::realm_state::has_active_css_animations_ref(
        &rt.runtime
    ));

    // Pause animation -> active count drops to 0.
    rt.evaluate(r#"document.getElementById('box').className = 'go paused'"#)
        .unwrap();
    let _ = rt.run_event_loop_bounded(15).await;
    assert_eq!(
        diting_webidl::realm_state::active_css_anim_count_ref(&rt.runtime),
        0
    );

    // Resume and let animation finish -> active count returns to 0 on animationend.
    rt.evaluate(r#"document.getElementById('box').className = 'go'"#)
        .unwrap();
    let _ = rt.run_event_loop_bounded(200).await;
    assert_eq!(
        diting_webidl::realm_state::active_css_anim_count_ref(&rt.runtime),
        0
    );
    assert!(!diting_webidl::realm_state::has_active_css_animations_ref(
        &rt.runtime
    ));
}

#[cfg(feature = "screenshot")]
#[test]
fn mouse_drag_on_draggable_tile_fires_full_html5_dnd_lifecycle_with_data_transfer() {
    use super::super::{NativeMouseEvent, NativeMouseKind};
    use std::time::Duration;

    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><body style="margin:0">
            <div id="grid" style="position:fixed;left:0;top:0;width:180px;height:180px">
                <div class="tile" id="tile-0" draggable="true" style="position:fixed;left:0;top:0;width:60px;height:60px">0</div>
                <div class="tile" id="tile-1" draggable="true" style="position:fixed;left:60px;top:0;width:60px;height:60px">1</div>
                <div class="tile" id="tile-2" draggable="true" style="position:fixed;left:120px;top:0;width:60px;height:60px">2</div>
                <div class="tile" id="tile-3" draggable="true" style="position:fixed;left:0;top:60px;width:60px;height:60px">3</div>
                <div class="tile" id="tile-4" draggable="true" style="position:fixed;left:60px;top:60px;width:60px;height:60px">4</div>
                <div class="tile" id="tile-5" draggable="true" style="position:fixed;left:120px;top:60px;width:60px;height:60px">5</div>
                <div class="tile" id="tile-6" draggable="true" style="position:fixed;left:0;top:120px;width:60px;height:60px">6</div>
                <div class="tile" id="tile-7" draggable="true" style="position:fixed;left:60px;top:120px;width:60px;height:60px">7</div>
                <div class="tile" id="tile-8" draggable="true" style="position:fixed;left:120px;top:120px;width:60px;height:60px">8</div>
            </div>
            <div id="dropzone" style="position:fixed;left:220px;top:20px;width:120px;height:120px">Drop here</div>
        </body></html>"#,
    );

    rt.evaluate(
        r#"(() => {
            window.__events = [];
            window.__dropCount = 0;
            window.__droppedId = null;
            window.__dropZoneClicks = 0;
            window.__overTypes = null;
            window.__overRead = null;
            window.__endDropEffect = null;
            window.__endTypesLen = null;
            window.__endRead = null;

            const tile4 = document.getElementById('tile-4');
            const zone = document.getElementById('dropzone');

            for (const ty of ['pointerdown', 'mousedown', 'pointermove', 'mousemove', 'pointerup', 'mouseup', 'click']) {
                tile4.addEventListener(ty, (e) => {
                    window.__events.push(e.type);
                });
            }
            tile4.addEventListener('dragstart', (e) => {
                window.__events.push(e.type);
                e.dataTransfer.effectAllowed = 'move';
                e.dataTransfer.setData('text/plain', tile4.id);
                window.__dragStartTrusted = e.isTrusted;
                window.__dragStartIsDragEvent = e instanceof DragEvent;
            });
            tile4.addEventListener('drag', (e) => {
                if (window.__events[window.__events.length - 1] !== 'drag') {
                    window.__events.push(e.type);
                }
            });
            tile4.addEventListener('dragleave', (e) => {
                window.__tileLeft = true;
            });
            tile4.addEventListener('dragend', (e) => {
                window.__events.push(e.type);
                window.__endDropEffect = e.dataTransfer.dropEffect;
                window.__endTypesLen = e.dataTransfer.types.length;
                window.__endRead = e.dataTransfer.getData('text/plain');
            });

            zone.addEventListener('dragenter', (e) => {
                window.__events.push(e.type);
                e.preventDefault();
            });
            zone.addEventListener('dragover', (e) => {
                if (window.__events[window.__events.length - 1] !== 'dragover') {
                    window.__events.push(e.type);
                }
                window.__overTypes = Array.from(e.dataTransfer.types);
                window.__overRead = e.dataTransfer.getData('text/plain');
                e.dataTransfer.dropEffect = 'move';
                e.preventDefault();
            });
            zone.addEventListener('drop', (e) => {
                window.__events.push(e.type);
                e.preventDefault();
                const id = e.dataTransfer.getData('text/plain');
                window.__droppedId = id;
                window.__dropCount += 1;
                const dragged = document.getElementById(id);
                if (dragged) {
                    const tmp = dragged.textContent;
                    dragged.textContent = zone.textContent;
                    zone.textContent = tmp;
                }
            });
            zone.addEventListener('click', () => {
                window.__dropZoneClicks += 1;
            });
        })()"#,
    )
    .unwrap();

    let timeout = Duration::from_secs(5);
    let mk = |kind, x, y, buttons| NativeMouseEvent {
        kind,
        x,
        y,
        button_code: 0,
        buttons,
        click_count: if kind == NativeMouseKind::Move { 0 } else { 1 },
        modifiers: 0,
    };

    // Down on #tile-4 center (90, 90).
    rt.dispatch_mouse_event_native(mk(NativeMouseKind::Down, 90.0, 90.0, 1), timeout)
        .unwrap();
    // Move past 4px threshold inside #tile-4 (98, 90) -> triggers dragstart + drag.
    rt.dispatch_mouse_event_native(mk(NativeMouseKind::Move, 98.0, 90.0, 1), timeout)
        .unwrap();
    // Move onto #dropzone center (280, 80) -> drag + dragenter + dragleave(tile4) + dragover.
    rt.dispatch_mouse_event_native(mk(NativeMouseKind::Move, 280.0, 80.0, 1), timeout)
        .unwrap();
    // Up on #dropzone center (280, 80) -> drop + dragend, no mouseup/click.
    rt.dispatch_mouse_event_native(mk(NativeMouseKind::Up, 280.0, 80.0, 0), timeout)
        .unwrap();

    let raw = rt
        .evaluate(
            r#"JSON.stringify({
                events: window.__events,
                dropCount: window.__dropCount,
                droppedId: window.__droppedId,
                dropZoneClicks: window.__dropZoneClicks,
                dragStartTrusted: window.__dragStartTrusted,
                dragStartIsDragEvent: window.__dragStartIsDragEvent,
                tileLeft: !!window.__tileLeft,
                overTypes: window.__overTypes,
                overRead: window.__overRead,
                endDropEffect: window.__endDropEffect,
                endTypesLen: window.__endTypesLen,
                endRead: window.__endRead,
                tileText: document.getElementById('tile-4').textContent,
                zoneText: document.getElementById('dropzone').textContent,
                tileStillActive: document.getElementById('tile-4').matches(':active'),
            })"#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(raw.as_str().unwrap()).unwrap();
    assert_eq!(
        v["events"],
        serde_json::json!([
            "pointerdown",
            "mousedown",
            "dragstart",
            "drag",
            "dragenter",
            "dragover",
            "drop",
            "dragend"
        ]),
        "unexpected DnD lifecycle event sequence: {v}"
    );
    assert_eq!(v["dropCount"], 1, "{v}");
    assert_eq!(v["droppedId"], "tile-4", "{v}");
    assert_eq!(v["dropZoneClicks"], 0, "no stray click on drop zone: {v}");
    assert_eq!(v["dragStartTrusted"], true, "{v}");
    assert_eq!(v["dragStartIsDragEvent"], true, "{v}");
    assert_eq!(v["tileLeft"], true, "{v}");
    assert_eq!(v["overTypes"], serde_json::json!(["text/plain"]), "{v}");
    assert_eq!(
        v["overRead"], "",
        "protected mode during dragover hides getData: {v}"
    );
    assert_eq!(v["endDropEffect"], "move", "{v}");
    assert_eq!(v["endTypesLen"], 0, "disabled mode on dragend: {v}");
    assert_eq!(v["endRead"], "", "disabled mode on dragend: {v}");
    assert_eq!(v["tileText"], "Drop here", "tile swapped: {v}");
    assert_eq!(v["zoneText"], "4", "zone swapped: {v}");
    assert_eq!(v["tileStillActive"], false, ":active cleared on Up: {v}");
}

#[cfg(feature = "screenshot")]
#[test]
fn mouse_drag_on_img_element_starts_html5_drag_with_src_uri() {
    use super::super::{NativeMouseEvent, NativeMouseKind};
    use std::time::Duration;

    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><body style="margin:0">
            <img id="crab" src="https://example.com/crab.png" style="position:fixed;left:10px;top:10px;width:80px;height:80px">
            <a id="link" href="https://example.com/guide" style="position:fixed;left:10px;top:110px;width:80px;height:40px;display:block">Guide</a>
            <div id="zone" style="position:fixed;left:150px;top:10px;width:120px;height:140px">Drop</div>
        </body></html>"#,
    );

    rt.evaluate(
        r#"(() => {
            window.__drops = [];
            const zone = document.getElementById('zone');
            zone.addEventListener('dragover', (e) => e.preventDefault());
            zone.addEventListener('drop', (e) => {
                e.preventDefault();
                window.__drops.push({
                    uri: e.dataTransfer.getData('text/uri-list'),
                    plain: e.dataTransfer.getData('text/plain'),
                    types: Array.from(e.dataTransfer.types),
                });
            });
        })()"#,
    )
    .unwrap();

    let timeout = Duration::from_secs(5);
    let drag = |rt: &mut crate::runtime::JsRuntime, sx: f64, sy: f64, ex: f64, ey: f64| {
        for (kind, x, y, btns) in [
            (NativeMouseKind::Down, sx, sy, 1),
            (NativeMouseKind::Move, (sx + ex) * 0.5, (sy + ey) * 0.5, 1),
            (NativeMouseKind::Move, ex, ey, 1),
            (NativeMouseKind::Up, ex, ey, 0),
        ] {
            rt.dispatch_mouse_event_native(
                NativeMouseEvent {
                    kind,
                    x,
                    y,
                    button_code: 0,
                    buttons: btns,
                    click_count: if kind == NativeMouseKind::Move { 0 } else { 1 },
                    modifiers: 0,
                },
                timeout,
            )
            .unwrap();
        }
    };

    // Drag <img> onto #zone.
    drag(&mut rt, 50.0, 50.0, 200.0, 60.0);
    // Drag <a href> onto #zone.
    drag(&mut rt, 50.0, 130.0, 200.0, 120.0);

    let raw = rt.evaluate("JSON.stringify(window.__drops)").unwrap();
    let v: serde_json::Value = serde_json::from_str(raw.as_str().unwrap()).unwrap();
    assert_eq!(
        v,
        serde_json::json!([
            {
                "uri": "https://example.com/crab.png",
                "plain": "https://example.com/crab.png",
                "types": ["text/uri-list", "text/plain"]
            },
            {
                "uri": "https://example.com/guide",
                "plain": "https://example.com/guide",
                "types": ["text/uri-list", "text/plain"]
            }
        ]),
        "unexpected img/a drag drop payloads: {v}"
    );
}

#[cfg(feature = "screenshot")]
#[test]
fn mouse_drag_honors_mousedown_prevent_default_and_dragstart_prevent_default() {
    use super::super::{NativeMouseEvent, NativeMouseKind};
    use std::time::Duration;

    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><body style="margin:0">
            <div id="md-prevent" draggable="true" style="position:fixed;left:0;top:0;width:80px;height:40px">MD</div>
            <div id="ds-prevent" draggable="true" style="position:fixed;left:0;top:50px;width:80px;height:40px">DS</div>
            <div id="outer-drag" draggable="true" style="position:fixed;left:0;top:100px;width:80px;height:40px">
                <div id="no-drag" draggable="false" style="width:80px;height:40px">NoDrag</div>
            </div>
            <div id="slider" draggable="true" style="position:fixed;left:0;top:150px;width:80px;height:40px">Slider</div>
            <div id="click-tile" draggable="true" style="position:fixed;left:0;top:200px;width:80px;height:40px">Click</div>
            <div id="zone" style="position:fixed;left:150px;top:0;width:120px;height:260px">Zone</div>
        </body></html>"#,
    );

    rt.evaluate(
        r#"(() => {
            window.__r = {
                md: { dragstart: 0, mousemove: 0, mouseup: 0 },
                ds: { dragstart: 0, drag: 0, mousemove: 0, mouseup: 0 },
                nd: { dragstart: 0, mousemove: 0, mouseup: 0 },
                sl: { dragstart: 0, pointermove: 0, pointerup: 0 },
                cl: { dragstart: 0, click: 0 },
                drops: 0,
            };
            const md = document.getElementById('md-prevent');
            md.addEventListener('mousedown', (e) => e.preventDefault());
            md.addEventListener('dragstart', () => { window.__r.md.dragstart++; });

            const ds = document.getElementById('ds-prevent');
            ds.addEventListener('dragstart', (e) => { window.__r.ds.dragstart++; e.preventDefault(); });
            ds.addEventListener('drag', () => { window.__r.ds.drag++; });

            const outer = document.getElementById('outer-drag');
            outer.addEventListener('dragstart', () => { window.__r.nd.dragstart++; });

            const sl = document.getElementById('slider');
            sl.addEventListener('pointerdown', (e) => sl.setPointerCapture(e.pointerId));
            sl.addEventListener('pointermove', () => { window.__r.sl.pointermove++; });
            sl.addEventListener('pointerup', () => { window.__r.sl.pointerup++; });
            sl.addEventListener('dragstart', () => { window.__r.sl.dragstart++; });

            const cl = document.getElementById('click-tile');
            cl.addEventListener('dragstart', () => { window.__r.cl.dragstart++; });
            cl.addEventListener('click', () => { window.__r.cl.click++; });

            let activeBucket = null;
            window.__setBucket = (b) => { activeBucket = b; };
            document.addEventListener('mousemove', () => {
                if (activeBucket && window.__r[activeBucket].mousemove !== undefined) {
                    window.__r[activeBucket].mousemove++;
                }
            });
            document.addEventListener('mouseup', () => {
                if (activeBucket && window.__r[activeBucket].mouseup !== undefined) {
                    window.__r[activeBucket].mouseup++;
                }
            });

            const zone = document.getElementById('zone');
            zone.addEventListener('dragover', (e) => e.preventDefault());
            zone.addEventListener('drop', (e) => { e.preventDefault(); window.__r.drops++; });
        })()"#,
    )
    .unwrap();

    let timeout = Duration::from_secs(5);
    let drag_seq = |rt: &mut crate::runtime::JsRuntime, bucket: &str, y: f64, end_x: f64| {
        rt.evaluate(&format!("window.__setBucket('{bucket}')"))
            .unwrap();
        for (kind, x, btns) in [
            (NativeMouseKind::Down, 40.0, 1),
            (NativeMouseKind::Move, 60.0, 1),
            (NativeMouseKind::Move, end_x, 1),
            (NativeMouseKind::Up, end_x, 0),
        ] {
            rt.dispatch_mouse_event_native(
                NativeMouseEvent {
                    kind,
                    x,
                    y,
                    button_code: 0,
                    buttons: btns,
                    click_count: if kind == NativeMouseKind::Move { 0 } else { 1 },
                    modifiers: 0,
                },
                timeout,
            )
            .unwrap();
        }
    };

    drag_seq(&mut rt, "md", 20.0, 200.0);
    drag_seq(&mut rt, "ds", 70.0, 200.0);
    drag_seq(&mut rt, "nd", 120.0, 200.0);
    drag_seq(&mut rt, "sl", 170.0, 200.0);

    // Sub-threshold click (< 4px jitter) on a draggable tile fires click and no dragstart.
    rt.evaluate("window.__setBucket('cl')").unwrap();
    for (kind, x, btns) in [
        (NativeMouseKind::Down, 40.0, 1),
        (NativeMouseKind::Move, 42.0, 1),
        (NativeMouseKind::Up, 42.0, 0),
    ] {
        rt.dispatch_mouse_event_native(
            NativeMouseEvent {
                kind,
                x,
                y: 220.0,
                button_code: 0,
                buttons: btns,
                click_count: if kind == NativeMouseKind::Move { 0 } else { 1 },
                modifiers: 0,
            },
            timeout,
        )
        .unwrap();
    }

    let raw = rt.evaluate("JSON.stringify(window.__r)").unwrap();
    let v: serde_json::Value = serde_json::from_str(raw.as_str().unwrap()).unwrap();
    assert_eq!(v["drops"], 0, "no HTML5 drops should occur: {v}");
    assert_eq!(
        v["md"]["dragstart"], 0,
        "mousedown.preventDefault blocks dragstart: {v}"
    );
    assert!(v["md"]["mousemove"].as_i64().unwrap() >= 2, "{v}");
    assert_eq!(v["md"]["mouseup"], 1, "{v}");

    assert_eq!(
        v["ds"]["dragstart"], 1,
        "dragstart fired once before cancel: {v}"
    );
    assert_eq!(
        v["ds"]["drag"], 0,
        "dragstart.preventDefault aborts drag: {v}"
    );
    assert!(v["ds"]["mousemove"].as_i64().unwrap() >= 2, "{v}");
    assert_eq!(v["ds"]["mouseup"], 1, "{v}");

    assert_eq!(
        v["nd"]["dragstart"], 0,
        "draggable=false blocks ancestor drag: {v}"
    );
    assert!(v["nd"]["mousemove"].as_i64().unwrap() >= 2, "{v}");
    assert_eq!(v["nd"]["mouseup"], 1, "{v}");

    assert_eq!(
        v["sl"]["dragstart"], 0,
        "setPointerCapture blocks HTML5 drag: {v}"
    );
    assert!(v["sl"]["pointermove"].as_i64().unwrap() >= 2, "{v}");
    assert_eq!(v["sl"]["pointerup"], 1, "{v}");

    assert_eq!(
        v["cl"]["dragstart"], 0,
        "sub-4px click does not start drag: {v}"
    );
    assert_eq!(v["cl"]["click"], 1, "sub-4px click fires normal click: {v}");
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn mouse_drag_on_draggable_tile_inside_iframe_fires_dnd_in_child_realm() {
    use super::super::{NativeMouseEvent, NativeMouseKind};
    use std::time::Duration;

    let mut rt = setup_runtime(r#"<!DOCTYPE html><html><body style="margin:0"></body></html>"#);
    rt.evaluate(
        r#"(() => {
            const ifr = document.createElement('iframe');
            ifr.id = 'f';
            ifr.style.cssText = 'position:fixed;left:100px;top:80px;width:360px;height:200px;border:0;padding:0;margin:0;';
            ifr.setAttribute('srcdoc', `<!DOCTYPE html><body style="margin:0;padding:0">
                <div id="tile" draggable="true" style="position:fixed;left:20px;top:20px;width:60px;height:60px">Tile</div>
                <div id="zone" style="position:fixed;left:180px;top:20px;width:100px;height:100px">Zone</div>
                <script>
                    window.__log = [];
                    window.__dropped = null;
                    window.__zoneClicks = 0;
                    const tile = document.getElementById('tile');
                    const zone = document.getElementById('zone');
                    tile.addEventListener('dragstart', (e) => {
                        window.__log.push({
                            type: 'dragstart',
                            x: Math.round(e.clientX),
                            y: Math.round(e.clientY),
                            ownDE: e instanceof DragEvent,
                            topDE: e instanceof top.DragEvent,
                            ownDT: e.dataTransfer instanceof DataTransfer,
                            trusted: e.isTrusted,
                        });
                        e.dataTransfer.setData('text/plain', 'iframe-tile-1');
                    });
                    tile.addEventListener('drag', () => {
                        if (window.__log[window.__log.length - 1]?.type !== 'drag') {
                            window.__log.push({ type: 'drag' });
                        }
                    });
                    tile.addEventListener('dragend', (e) => {
                        window.__log.push({
                            type: 'dragend',
                            dropEffect: e.dataTransfer.dropEffect,
                            ownDE: e instanceof DragEvent,
                        });
                    });
                    zone.addEventListener('dragenter', (e) => {
                        window.__log.push({ type: 'dragenter', ownDE: e instanceof DragEvent });
                        e.preventDefault();
                    });
                    zone.addEventListener('dragover', (e) => {
                        if (window.__log[window.__log.length - 1]?.type !== 'dragover') {
                            window.__log.push({ type: 'dragover' });
                        }
                        e.preventDefault();
                    });
                    zone.addEventListener('drop', (e) => {
                        e.preventDefault();
                        window.__dropped = e.dataTransfer.getData('text/plain');
                        window.__log.push({
                            type: 'drop',
                            x: Math.round(e.clientX),
                            y: Math.round(e.clientY),
                            ownDE: e instanceof DragEvent,
                            topDE: e instanceof top.DragEvent,
                            ownDT: e.dataTransfer instanceof DataTransfer,
                            data: window.__dropped,
                        });
                    });
                    zone.addEventListener('click', () => { window.__zoneClicks++; });
                </script></body>`);
            document.body.appendChild(ifr);
        })()"#,
    )
    .unwrap();
    rt.resolve_promises_until(|_| false, 100).await;

    let timeout = Duration::from_secs(5);
    let mk = |kind, x, y, buttons| NativeMouseEvent {
        kind,
        x,
        y,
        button_code: 0,
        buttons,
        click_count: if kind == NativeMouseKind::Move { 0 } else { 1 },
        modifiers: 0,
    };

    // Iframe sits at (100, 80). Tile center is iframe-local (50, 50) -> top (150, 130).
    rt.dispatch_mouse_event_native(mk(NativeMouseKind::Down, 150.0, 130.0, 1), timeout)
        .unwrap();
    // Move to iframe-local (100, 50) -> top (200, 130) (crosses 4px threshold).
    rt.dispatch_mouse_event_native(mk(NativeMouseKind::Move, 200.0, 130.0, 1), timeout)
        .unwrap();
    // Move onto zone center iframe-local (230, 70) -> top (330, 150).
    rt.dispatch_mouse_event_native(mk(NativeMouseKind::Move, 330.0, 150.0, 1), timeout)
        .unwrap();
    // Release on zone center -> drop + dragend.
    rt.dispatch_mouse_event_native(mk(NativeMouseKind::Up, 330.0, 150.0, 0), timeout)
        .unwrap();

    let raw = rt
        .evaluate(
            r#"(() => {
                const iw = document.getElementById('f').contentWindow;
                return JSON.stringify({
                    log: iw.__log,
                    dropped: iw.__dropped,
                    zoneClicks: iw.__zoneClicks,
                });
            })()"#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(raw.as_str().unwrap()).unwrap();
    assert_eq!(v["dropped"], "iframe-tile-1", "{v}");
    assert_eq!(v["zoneClicks"], 0, "no stray click inside iframe: {v}");
    let log = v["log"].as_array().expect("log array");
    let types: Vec<&str> = log.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(
        types,
        vec![
            "dragstart",
            "drag",
            "dragenter",
            "dragover",
            "drop",
            "dragend"
        ],
        "unexpected iframe DnD order: {v}"
    );
    assert_eq!(
        log[0],
        serde_json::json!({
            "type": "dragstart",
            "x": 50,
            "y": 50,
            "ownDE": true,
            "topDE": false,
            "ownDT": true,
            "trusted": true,
        }),
        "{v}"
    );
    assert_eq!(
        log[4],
        serde_json::json!({
            "type": "drop",
            "x": 230,
            "y": 70,
            "ownDE": true,
            "topDE": false,
            "ownDT": true,
            "data": "iframe-tile-1",
        }),
        "{v}"
    );
    assert_eq!(log[5]["dropEffect"], "copy", "{v}");
    assert_eq!(log[5]["ownDE"], true, "{v}");
}

#[cfg(feature = "screenshot")]
#[test]
fn multitouch_moba_strict_isolation_pointer_and_touch_lists() {
    use super::super::{NativeTouchKind, NativeTouchPoint};
    use std::time::Duration;

    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><body style="margin:0;overflow:hidden">
            <div id="joy" style="position:fixed;left:0;top:0;width:180px;height:300px"></div>
            <div id="skill" style="position:fixed;left:200px;top:0;width:180px;height:140px"></div>
            <div id="atk" style="position:fixed;left:200px;top:160px;width:180px;height:140px"></div>
            <canvas id="hud" width="400" height="300" style="position:fixed;left:0;top:320px;width:400px;height:300px"></canvas>
        </body></html>"#,
    );
    rt.evaluate(
        r#"(() => {
            window.__pe = [];
            window.__te = [];
            const ids = (list) => Array.from(list, (t) => t.identifier);
            for (const name of ['joy', 'skill', 'atk', 'hud']) {
                const el = document.getElementById(name);
                for (const ty of ['pointerdown', 'pointermove', 'pointerup', 'pointercancel']) {
                    el.addEventListener(ty, (e) => {
                        if (ty === 'pointerdown' && el.setPointerCapture) {
                            el.setPointerCapture(e.pointerId);
                        }
                        window.__pe.push({
                            el: name,
                            type: ty,
                            pid: e.pointerId,
                            pt: e.pointerType,
                            primary: e.isPrimary,
                            x: Math.round(e.clientX),
                            y: Math.round(e.clientY),
                        });
                    });
                }
                for (const ty of ['touchstart', 'touchmove', 'touchend', 'touchcancel']) {
                    el.addEventListener(ty, (e) => {
                        window.__te.push({
                            el: name,
                            type: ty,
                            touches: ids(e.touches),
                            targetTouches: ids(e.targetTouches),
                            changed: ids(e.changedTouches),
                            force: e.changedTouches[0] ? e.changedTouches[0].force : null,
                        });
                    });
                }
            }
        })()"#,
    )
    .unwrap();

    let timeout = Duration::from_secs(5);
    let pt = |id: i64, x: f64, y: f64, force: f64| NativeTouchPoint {
        id,
        x,
        y,
        radius_x: 10.0,
        radius_y: 10.0,
        rotation_angle: 0.0,
        force,
    };

    // Part 1: Separate targets (#joy, #skill, #atk) — verifies strict finger isolation and targetTouches filtering.
    rt.dispatch_touch_native(NativeTouchKind::Start, &[pt(0, 60.0, 150.0, 1.0)], timeout)
        .unwrap();
    rt.dispatch_touch_native(NativeTouchKind::Move, &[pt(0, 90.0, 150.0, 1.0)], timeout)
        .unwrap();
    rt.dispatch_touch_native(NativeTouchKind::Start, &[pt(1, 260.0, 70.0, 1.0)], timeout)
        .unwrap();
    rt.dispatch_touch_native(NativeTouchKind::Move, &[pt(1, 300.0, 90.0, 1.0)], timeout)
        .unwrap();
    // Critical regression check: lifting id=1 while id=0 is held MUST lift ONLY id=1!
    rt.dispatch_touch_native(NativeTouchKind::End, &[pt(1, 310.0, 95.0, 0.0)], timeout)
        .unwrap();
    // Concurrent attack tap id=2 while id=0 is STILL held.
    rt.dispatch_touch_native(NativeTouchKind::Start, &[pt(2, 260.0, 220.0, 1.0)], timeout)
        .unwrap();
    rt.dispatch_touch_native(NativeTouchKind::End, &[pt(2, 260.0, 220.0, 0.0)], timeout)
        .unwrap();
    // Stray move and stray up for inactive id=5 MUST NOT hijack or cancel id=0.
    rt.dispatch_touch_native(NativeTouchKind::Move, &[pt(5, 350.0, 250.0, 1.0)], timeout)
        .unwrap();
    rt.dispatch_touch_native(NativeTouchKind::End, &[pt(5, 350.0, 250.0, 0.0)], timeout)
        .unwrap();
    // Finger 0 continues moving (even after drifting over #skill coordinates) and finally lifts.
    rt.dispatch_touch_native(NativeTouchKind::Move, &[pt(0, 250.0, 150.0, 1.0)], timeout)
        .unwrap();
    rt.dispatch_touch_native(NativeTouchKind::End, &[pt(0, 250.0, 150.0, 0.0)], timeout)
        .unwrap();

    // Part 2: Shared <canvas id="hud"> (exact moba-3d MultiTouchController topology with pointerCapture).
    rt.dispatch_touch_native(NativeTouchKind::Start, &[pt(0, 80.0, 420.0, 1.0)], timeout)
        .unwrap();
    rt.dispatch_touch_native(NativeTouchKind::Start, &[pt(1, 300.0, 460.0, 1.0)], timeout)
        .unwrap();
    rt.dispatch_touch_native(NativeTouchKind::End, &[pt(1, 305.0, 465.0, 0.0)], timeout)
        .unwrap();
    let hud_cap_after_id1_up = rt
        .evaluate(
            r#"(() => {
                const hud = document.getElementById('hud');
                const hudEvs = window.__pe.filter((e) => e.el === 'hud');
                const p0 = hudEvs[0].pid;
                const p1 = hudEvs[1].pid;
                return JSON.stringify({
                    p0Cap: hud.hasPointerCapture(p0),
                    p1Cap: hud.hasPointerCapture(p1),
                });
            })()"#,
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(hud_cap_after_id1_up.as_str().unwrap()).unwrap(),
        serde_json::json!({ "p0Cap": true, "p1Cap": false }),
        "lifting id=1 must release ONLY id=1's pointer capture while keeping id=0 captured"
    );
    rt.dispatch_touch_native(NativeTouchKind::Move, &[pt(0, 120.0, 440.0, 1.0)], timeout)
        .unwrap();
    rt.dispatch_touch_native(NativeTouchKind::End, &[pt(0, 120.0, 440.0, 0.0)], timeout)
        .unwrap();

    let raw = rt
        .evaluate("JSON.stringify({ pe: window.__pe, te: window.__te })")
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(raw.as_str().unwrap()).unwrap();
    let pe = v["pe"].as_array().unwrap();
    let te = v["te"].as_array().unwrap();

    // Part 1 assertions (9 events: no spurious events from stray id=5).
    assert_eq!(
        pe.len(),
        14,
        "expected 9 Part-1 + 5 Part-2 pointer events: {pe:?}"
    );
    for ev in pe {
        assert_eq!(ev["pt"], "touch", "pointerType must be touch: {ev}");
    }

    let pid0 = pe[0]["pid"].as_i64().unwrap();
    let pid1 = pe[2]["pid"].as_i64().unwrap();
    let pid2 = pe[5]["pid"].as_i64().unwrap();
    assert!(
        pid0 >= 2 && pid1 > pid0 && pid2 > pid1,
        "monotonic distinct pids: {pe:?}"
    );

    assert_eq!(
        pe[0],
        serde_json::json!({"el":"joy","type":"pointerdown","pid":pid0,"pt":"touch","primary":true,"x":60,"y":150})
    );
    assert_eq!(
        pe[1],
        serde_json::json!({"el":"joy","type":"pointermove","pid":pid0,"pt":"touch","primary":true,"x":90,"y":150})
    );
    assert_eq!(
        pe[2],
        serde_json::json!({"el":"skill","type":"pointerdown","pid":pid1,"pt":"touch","primary":false,"x":260,"y":70})
    );
    assert_eq!(
        pe[3],
        serde_json::json!({"el":"skill","type":"pointermove","pid":pid1,"pt":"touch","primary":false,"x":300,"y":90})
    );
    assert_eq!(
        pe[4],
        serde_json::json!({"el":"skill","type":"pointerup","pid":pid1,"pt":"touch","primary":false,"x":310,"y":95})
    );
    assert_eq!(
        pe[5],
        serde_json::json!({"el":"atk","type":"pointerdown","pid":pid2,"pt":"touch","primary":false,"x":260,"y":220})
    );
    assert_eq!(
        pe[6],
        serde_json::json!({"el":"atk","type":"pointerup","pid":pid2,"pt":"touch","primary":false,"x":260,"y":220})
    );
    assert_eq!(
        pe[7],
        serde_json::json!({"el":"joy","type":"pointermove","pid":pid0,"pt":"touch","primary":true,"x":250,"y":150})
    );
    assert_eq!(
        pe[8],
        serde_json::json!({"el":"joy","type":"pointerup","pid":pid0,"pt":"touch","primary":true,"x":250,"y":150})
    );

    // Part 2 assertions on shared #hud canvas.
    let hud_p0 = pe[9]["pid"].as_i64().unwrap();
    let hud_p1 = pe[10]["pid"].as_i64().unwrap();
    assert!(
        hud_p0 > pid2 && hud_p1 > hud_p0,
        "fresh monotonic pids on #hud: {pe:?}"
    );
    assert_eq!(pe[9]["primary"], true);
    assert_eq!(pe[10]["primary"], false);
    assert_eq!(
        pe[11],
        serde_json::json!({"el":"hud","type":"pointerup","pid":hud_p1,"pt":"touch","primary":false,"x":305,"y":465})
    );
    assert_eq!(
        pe[12],
        serde_json::json!({"el":"hud","type":"pointermove","pid":hud_p0,"pt":"touch","primary":true,"x":120,"y":440})
    );
    assert_eq!(
        pe[13],
        serde_json::json!({"el":"hud","type":"pointerup","pid":hud_p0,"pt":"touch","primary":true,"x":120,"y":440})
    );

    // TouchEvent list invariants across both Part 1 (distinct targets) and Part 2 (shared #hud).
    assert_eq!(
        te,
        &vec![
            serde_json::json!({"el":"joy","type":"touchstart","touches":[0],"targetTouches":[0],"changed":[0],"force":1}),
            serde_json::json!({"el":"joy","type":"touchmove","touches":[0],"targetTouches":[0],"changed":[0],"force":1}),
            serde_json::json!({"el":"skill","type":"touchstart","touches":[0,1],"targetTouches":[1],"changed":[1],"force":1}),
            serde_json::json!({"el":"skill","type":"touchmove","touches":[0,1],"targetTouches":[1],"changed":[1],"force":1}),
            serde_json::json!({"el":"skill","type":"touchend","touches":[0],"targetTouches":[],"changed":[1],"force":0}),
            serde_json::json!({"el":"atk","type":"touchstart","touches":[0,2],"targetTouches":[2],"changed":[2],"force":1}),
            serde_json::json!({"el":"atk","type":"touchend","touches":[0],"targetTouches":[],"changed":[2],"force":0}),
            serde_json::json!({"el":"joy","type":"touchmove","touches":[0],"targetTouches":[0],"changed":[0],"force":1}),
            serde_json::json!({"el":"joy","type":"touchend","touches":[],"targetTouches":[],"changed":[0],"force":0}),
            serde_json::json!({"el":"hud","type":"touchstart","touches":[0],"targetTouches":[0],"changed":[0],"force":1}),
            serde_json::json!({"el":"hud","type":"touchstart","touches":[0,1],"targetTouches":[0,1],"changed":[1],"force":1}),
            serde_json::json!({"el":"hud","type":"touchend","touches":[0],"targetTouches":[0],"changed":[1],"force":0}),
            serde_json::json!({"el":"hud","type":"touchmove","touches":[0],"targetTouches":[0],"changed":[0],"force":1}),
            serde_json::json!({"el":"hud","type":"touchend","touches":[],"targetTouches":[],"changed":[0],"force":0}),
        ],
        "TouchEvent touches/targetTouches/changedTouches mismatch"
    );
}
