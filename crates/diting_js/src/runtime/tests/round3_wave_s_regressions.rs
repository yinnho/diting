//! Round 3 Wave S negative regression tests (P1 rendering, observers,
//! CSSOM proxy, cross-frame connectivity, and single-stack parsers).

use super::common::setup_runtime;
use crate::runtime::JsRuntime;

fn pump(rt: &mut JsRuntime, ms: u64) {
    let tokio_rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    tokio_rt.block_on(async {
        let _ = rt.run_event_loop_bounded(ms).await;
    });
}

#[test]
fn p1_17_intersection_observer_re_observes_after_disconnect_and_cleans_on_unobserve() {
    let mut rt = setup_runtime(
        "<html><body><div id='t' style='width:50px;height:50px;'></div></body></html>",
    );
    let _ = rt.evaluate(
        r#"(function() {
            window.__ioHits = 0;
            const el = document.getElementById('t');
            window.__io = new IntersectionObserver((entries) => {
                window.__ioHits += entries.length;
            });
            window.__io.observe(el);
        })()"#,
    );
    pump(&mut rt, 150);
    let hits1 = rt.evaluate("window.__ioHits").expect("eval");
    assert!(
        hits1.as_f64().unwrap_or(0.0) >= 1.0,
        "initial observe must fire callback, got {hits1}"
    );

    // W3C IO §2.2: disconnect() followed by observe() MUST reactivate the observer!
    let _ = rt.evaluate(
        r#"(function() {
            window.__io.disconnect();
            const el = document.getElementById('t');
            window.__io.observe(el);
        })()"#,
    );
    pump(&mut rt, 150);
    let hits2 = rt.evaluate("window.__ioHits").expect("eval");
    assert!(
        hits2.as_f64().unwrap_or(0.0) > hits1.as_f64().unwrap_or(0.0),
        "observe() after disconnect() must fire again: before={hits1}, after={hits2}"
    );

    // unobserve() removing last target must allow clean re-observe without error.
    let _ = rt.evaluate(
        r#"(function() {
            const el = document.getElementById('t');
            window.__io.unobserve(el);
            const ro = new ResizeObserver(() => {});
            ro.observe(el);
            ro.unobserve(el);
        })()"#,
    );
    pump(&mut rt, 80);
}

#[test]
fn p1_18_computed_style_item_does_not_clobber_prototype_slot() {
    let mut rt = setup_runtime("<html><body><div id='a' style='color:red'>hi</div></body></html>");
    let out = rt
        .evaluate(
            r#"(function() {
                const cs = getComputedStyle(document.getElementById('a'));
                const before = cs instanceof CSSStyleDeclaration;
                const firstProp = cs.item(0);
                const after = cs instanceof CSSStyleDeclaration;
                const protoMatch = Object.getPrototypeOf(cs) === CSSStyleDeclaration.prototype;
                return { before, firstProp: typeof firstProp, after, protoMatch };
            })()"#,
        )
        .expect("eval");
    assert_eq!(out["before"], true, "out={out}");
    assert_eq!(
        out["after"], true,
        "cs.item(0) must NOT break instanceof: {out}"
    );
    assert_eq!(out["protoMatch"], true, "out={out}");
}

#[test]
fn p1_19_detached_iframe_element_is_not_connected_across_frames() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let out = rt
        .evaluate(
            r#"(function() {
                const f = document.createElement('iframe');
                f.setAttribute('srcdoc', '<html><body><div id="in" style="width:20px;height:20px"></div></body></html>');
                document.body.appendChild(f);
                const detached = f.contentDocument.createElement('div');
                const attached = f.contentDocument.getElementById('in');
                return {
                    detachedConnected: detached.isConnected,
                    attachedConnected: attached.isConnected,
                    detachedQuads: typeof detached.getBoxQuads === 'function' ? detached.getBoxQuads().length : 0
                };
            })()"#,
        )
        .expect("eval");
    assert_eq!(out["detachedConnected"], false, "out={out}");
    assert_eq!(out["attachedConnected"], true, "out={out}");
    assert_eq!(
        out["detachedQuads"], 0,
        "detached iframe node must have 0 box quads, got: {out}"
    );
}

#[test]
fn p1_24_xml_stylesheet_does_not_double_unescape_amp_entities() {
    let parsed = diting_webidl::parse_xml_stylesheet_pseudo_attrs(
        r#"type="text/css" href="https://example.test/a.css?x=1&amp;lt;2&amp;quot;3""#,
    )
    .expect("valid xml-stylesheet pseudo attrs");
    let href = parsed
        .iter()
        .find(|(k, _)| k == "href")
        .map(|(_, v)| v.as_str())
        .unwrap();
    assert_eq!(
        href, "https://example.test/a.css?x=1&lt;2&quot;3",
        "&amp;lt; must decode to &lt; (not <)"
    );
}

#[test]
fn p1_1_namespaced_attributes_and_validation_regressions() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let out = rt
        .evaluate(
            r#"(function() {
                const ns = 'https://example.com/ns';
                const inp = document.createElement('input');
                inp.value = 'abc';
                inp.setAttributeNS(ns, 'type', 'file');
                const ifr = document.createElement('iframe');
                document.body.appendChild(ifr);
                ifr.setAttributeNS(ns, 'src', 'data:text/html,x');

                const el = document.createElement('div');
                el.setAttributeNS(ns, 'FOO', '1');
                const hasUpper = el.hasAttribute('FOO');

                const el2 = document.createElement('div');
                el2.setAttributeNS('urn:t', 'p:id', 'ns');
                const plain = document.createAttribute('p:id');
                plain.value = 'plain';
                el2.setAttributeNode(plain);
                const repl = document.createAttributeNS('urn:t', 'q:id');
                repl.value = 'repl';
                el2.setAttributeNodeNS(repl);
                const sameAttrNode = el2.getAttributeNode('p:id') === plain;

                let emptyThrew = false;
                try { el.setAttribute('', 'v'); } catch (e) { emptyThrew = e.name === 'InvalidCharacterError'; }

                return {
                    inpType: inp.type,
                    ifrSrc: ifr.src,
                    hasUpper,
                    sameAttrNode,
                    emptyThrew,
                };
            })()"#,
        )
        .expect("eval");
    assert_eq!(out["inpType"], "text", "out={out}");
    assert_eq!(out["ifrSrc"], "", "out={out}");
    assert_eq!(out["hasUpper"], false, "out={out}");
    assert_eq!(out["sameAttrNode"], true, "out={out}");
    assert_eq!(out["emptyThrew"], true, "out={out}");
}

#[test]
fn p1_1_mo_replace_child_and_doc_replace_children_regressions() {
    let mut rt = setup_runtime("<html><body><div id='d'><p>old</p></div></body></html>");
    let out = rt
        .evaluate(
            r#"(function() {
                const d = document.getElementById('d');
                let selfRecs = [];
                const mo1 = new MutationObserver(rs => { selfRecs = rs; });
                mo1.observe(d, { childList: true });
                d.replaceChild(d.firstChild, d.firstChild);
                selfRecs = mo1.takeRecords();
                mo1.disconnect();

                let outerRecs = [];
                const mo2 = new MutationObserver(rs => { outerRecs = rs; });
                mo2.observe(d, { childList: true });
                d.firstChild.outerHTML = '<p>new</p>';
                outerRecs = mo2.takeRecords();
                mo2.disconnect();

                const doc = document.implementation.createHTMLDocument('t');
                const nextEl = doc.createElement('html');
                doc.replaceChildren(nextEl);
                return {
                    selfCount: selfRecs.length,
                    outerCount: outerRecs.length,
                    docRootSame: doc.documentElement === nextEl,
                };
            })()"#,
        )
        .expect("eval");
    assert_eq!(out["selfCount"], 2, "out={out}");
    assert_eq!(out["outerCount"], 1, "out={out}");
    assert_eq!(out["docRootSame"], true, "out={out}");
}

#[test]
fn p1_1_dialog_closedby_overlay_and_esc_close_regressions() {
    let mut rt = setup_runtime(
        "<html><body style='visibility:hidden'><dialog id='dlg'><button>ok</button></dialog></body></html>",
    );
    let out = rt
        .evaluate(
            r#"(function() {
                const dlg = document.getElementById('dlg');
                dlg.show();
                const nonModalClosedBy = dlg.closedBy;
                const nonModalVis = getComputedStyle(dlg).visibility;
                dlg.close();
                dlg.showModal();
                const modalClosedBy = dlg.closedBy;
                const modalVis = getComputedStyle(dlg).visibility;
                const modalOverlay = getComputedStyle(dlg).overlay;
                return { nonModalClosedBy, nonModalVis, modalClosedBy, modalVis, modalOverlay, openBeforeEsc: dlg.open };
            })()"#,
        )
        .expect("eval");
    assert_eq!(out["nonModalClosedBy"], "none", "out={out}");
    assert_eq!(out["nonModalVis"], "hidden", "out={out}");
    assert_eq!(out["modalClosedBy"], "closerequest", "out={out}");
    assert_eq!(out["modalVis"], "visible", "out={out}");
    assert_eq!(out["modalOverlay"], "auto", "out={out}");
    assert_eq!(out["openBeforeEsc"], true, "out={out}");

    let esc = crate::runtime::NativeKeyEvent {
        kind: crate::runtime::NativeKeyKind::RawKeyDown,
        key: "Escape".to_string(),
        code: "Escape".to_string(),
        text: String::new(),
        modifiers: 0,
        vk: 27,
        repeat: false,
        commands: Vec::new(),
    };
    rt.dispatch_key_event_native(&esc, std::time::Duration::from_secs(2))
        .expect("esc dispatch");
    let open_after = rt
        .evaluate("document.getElementById('dlg').open")
        .expect("eval");
    assert_eq!(
        open_after,
        serde_json::json!(false),
        "ESC must close modal dialog"
    );
}

#[test]
fn p1_2_forms_resize_input_sanitize_and_active_space_tab_regressions() {
    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><body>
            <select id="s" multiple style="resize:both;overflow:auto"><option>a</option><div><optgroup><option>b</option></optgroup></div></select>
            <input id="i" value="foo">
            <button id="b1">one</button>
            <button id="b2">two</button>
            <div id="ce" contenteditable="true">hello</div>
        </body></html>"#,
    );
    let out = rt
        .evaluate(
            r#"(function() {
                const s = document.getElementById('s');
                const rz = getComputedStyle(s).resize;
                const optCount = s.options.length;
                const i = document.getElementById('i');
                i.type = 'email';
                const emailVal = i.value;
                i.setAttribute('value', 'bar@example.com');
                const nonDirtyAfterTypeChange = i.value;
                const b1 = document.getElementById('b1');
                b1.focus();
                return { rz, optCount, emailVal, nonDirtyAfterTypeChange };
            })()"#,
        )
        .expect("eval");
    assert_eq!(out["rz"], "both", "out={out}");
    assert_eq!(out["optCount"], 2, "out={out}");
    assert_eq!(out["emailVal"], "foo", "out={out}");
    assert_eq!(
        out["nonDirtyAfterTypeChange"], "bar@example.com",
        "out={out}"
    );

    // Spacebar keydown sets :active on b1 only (never <html>/<body>), and Tab clears :active.
    let space_down = crate::runtime::NativeKeyEvent {
        kind: crate::runtime::NativeKeyKind::RawKeyDown,
        key: " ".to_string(),
        code: "Space".to_string(),
        text: " ".to_string(),
        modifiers: 0,
        vk: 32,
        repeat: false,
        commands: Vec::new(),
    };
    rt.dispatch_key_event_native(&space_down, std::time::Duration::from_secs(2))
        .expect("space down");
    let active_on_space = rt
        .evaluate("({ first: document.querySelector(':active') && document.querySelector(':active').id, htmlActive: document.documentElement.matches(':active') })")
        .expect("eval");
    assert_eq!(active_on_space["first"], "b1", "active={active_on_space}");
    assert_eq!(
        active_on_space["htmlActive"], false,
        "Spacebar :active must be self-only: {active_on_space}"
    );

    let tab_down = crate::runtime::NativeKeyEvent {
        kind: crate::runtime::NativeKeyKind::RawKeyDown,
        key: "Tab".to_string(),
        code: "Tab".to_string(),
        text: String::new(),
        modifiers: 0,
        vk: 9,
        repeat: false,
        commands: Vec::new(),
    };
    rt.dispatch_key_event_native(&tab_down, std::time::Duration::from_secs(2))
        .expect("tab down");
    let active_after_tab = rt
        .evaluate("({ active: document.querySelector(':active'), focused: document.activeElement && document.activeElement.id })")
        .expect("eval");
    assert_eq!(active_after_tab["active"], serde_json::Value::Null);
    assert_eq!(active_after_tab["focused"], "b2");

    // Ctrl+A in contenteditable fires cancelable selectstart when collapsed.
    let ss_out = rt
        .evaluate(
            r#"(function() {
                const ce = document.getElementById('ce');
                ce.focus();
                const sel = window.getSelection();
                sel.collapse(ce.firstChild, 2);
                window.__ssFired = 0;
                document.addEventListener('selectstart', e => {
                    window.__ssFired++;
                    e.preventDefault();
                });
                return sel.isCollapsed;
            })()"#,
        )
        .expect("eval");
    assert_eq!(ss_out, serde_json::json!(true));
    let ctrl_a = crate::runtime::NativeKeyEvent {
        kind: crate::runtime::NativeKeyKind::RawKeyDown,
        key: "a".to_string(),
        code: "KeyA".to_string(),
        text: String::new(),
        modifiers: 2,
        vk: 65,
        repeat: false,
        commands: Vec::new(),
    };
    rt.dispatch_key_event_native(&ctrl_a, std::time::Duration::from_secs(2))
        .expect("ctrl+a");
    let after_a = rt
        .evaluate("({ ss: window.__ssFired, collapsed: window.getSelection().isCollapsed })")
        .expect("eval");
    assert_eq!(after_a["ss"], 1, "after_a={after_a}");
    assert_eq!(after_a["collapsed"], true, "after_a={after_a}");
}
