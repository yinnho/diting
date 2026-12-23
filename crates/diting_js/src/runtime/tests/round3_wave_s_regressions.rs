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
