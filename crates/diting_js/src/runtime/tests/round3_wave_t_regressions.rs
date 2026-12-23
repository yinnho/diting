//! Round 3 Wave T regression tests (P2 security, V8 runtime isolation,
//! hit-testing, inline-wrapper layout, and CSP inheritance).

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
fn t2_blank_popup_javascript_url_inherits_creator_csp_eval_block() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://a.test/page.html");
    let mut csp = crate::security::CspPolicyList::default();
    // Allow inline `javascript:` URL navigation, but block `eval`/`Function` (no `'unsafe-eval'`).
    csp.add_header_value("script-src 'self' 'unsafe-inline'");
    rt.set_csp(csp);
    let _ = rt.evaluate(
        r#"(function() {
            window.__popupLogs = [];
            window.__spvDirectives = [];
            const origLog = console.log;
            console.log = function(x) {
                window.__popupLogs.push(String(x));
                if (origLog) return origLog.apply(console, arguments);
            };
            window.addEventListener("securitypolicyviolation", (e) => {
                window.__spvDirectives.push(e.effectiveDirective || e.violatedDirective);
            });
            window.open(
                "javascript:try { eval('1+1'); console.log('allowed'); } catch (e) { console.log('blocked:' + e.name); }",
                "_blank",
                "noopener"
            );
        })()"#,
    );
    pump(&mut rt, 100);
    let out = rt
        .evaluate("({ logs: window.__popupLogs, spv: window.__spvDirectives })")
        .expect("eval");
    let logs = out["logs"].as_array().expect("logs array");
    assert!(
        logs.iter().any(|v| v == "blocked:EvalError"),
        "window.open('javascript:...', '_blank', 'noopener') must inherit creator CSP eval block, got {out}"
    );
}

#[test]
fn t2_sw_host_storage_preserves_response_csp_headers() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://sw-t2.test/app/index.html");
    rt.expose_ops_for_test();
    let out = rt
        .evaluate(
            r#"(function() {
                const hdrs = JSON.stringify([
                    "default-src 'none'; script-src 'self'",
                    "img-src 'none'",
                    "default=\"https://sw-t2.test/reports\"",
                    "{\"group\":\"default\"}",
                    "no-referrer"
                ]);
                _OPS.op_sw_store_reg(
                    "https://sw-t2.test/app/",
                    "https://sw-t2.test/app/sw.js",
                    "console.log('sw');",
                    hdrs
                );
                const list = _OPS.op_sw_list_regs();
                const hit = _OPS.op_sw_lookup_for_url("https://sw-t2.test/app/page");
                return { list, hit };
            })()"#,
        )
        .expect("eval");
    let hits = out["hit"].as_array().expect("lookup results array");
    assert_eq!(hits.len(), 1, "expected 1 matching SW registration: {out}");
    let hit = hits[0].as_array().expect("lookup 4-tuple");
    assert_eq!(
        hit.len(),
        4,
        "lookup must return 4-tuple with resp headers: {out}"
    );
    let resp_hdrs = hit[3].as_array().expect("5-element resp header array");
    assert_eq!(resp_hdrs[0], "default-src 'none'; script-src 'self'");
    assert_eq!(resp_hdrs[1], "img-src 'none'");
    assert_eq!(resp_hdrs[2], "default=\"https://sw-t2.test/reports\"");
    assert_eq!(resp_hdrs[3], "{\"group\":\"default\"}");
    assert_eq!(resp_hdrs[4], "no-referrer");
}

#[test]
fn t10_throwing_rejectionhandled_does_not_suppress_unhandledrejection() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let _ = rt.evaluate(
        r#"(function() {
            window.__rhFired = 0;
            window.__urFired = 0;
            window.addEventListener("rejectionhandled", () => {
                window.__rhFired++;
                throw new Error("boom in rejectionhandled");
            });
            window.addEventListener("unhandledrejection", (ev) => {
                window.__urFired++;
                ev.preventDefault();
            });
            window.__p1 = Promise.reject(new Error("first"));
        })()"#,
    );
    pump(&mut rt, 50);
    let _ = rt.evaluate(
        r#"(function() {
            // Handle p1 late (triggers Phase 1 rejectionhandled which throws)
            // AND create a new unhandled rejection in the same turn (Phase 2).
            window.__p1.catch(() => {});
            Promise.reject(new Error("second"));
        })()"#,
    );
    pump(&mut rt, 50);
    let out = rt
        .evaluate("({ rh: window.__rhFired, ur: window.__urFired })")
        .expect("eval");
    assert_eq!(out["rh"], 1, "rejectionhandled must have fired: {out}");
    assert_eq!(
        out["ur"], 2,
        "throwing rejectionhandled listener must NOT suppress Phase 2 unhandledrejection: {out}"
    );
}

#[test]
fn t10_message_channel_port_sweep_disarms_after_close() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let _ = rt.evaluate(
        r#"(function() {
            const ch = new MessageChannel();
            window.__got = null;
            ch.port1.onmessage = (e) => { window.__got = e.data; };
            ch.port2.postMessage("ping");
            setTimeout(() => {
                ch.port1.close();
                ch.port2.close();
            }, 10);
        })()"#,
    );
    pump(&mut rt, 100);
    let got = rt.evaluate("window.__got").expect("eval");
    assert_eq!(got, "ping");
}

#[cfg(feature = "screenshot")]
#[test]
fn t11_element_from_point_tiebreaks_by_dom_tree_order_not_node_id() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><body style="margin:0">
            <div id="a" style="position:absolute;left:0;top:0;width:50px;height:50px;background:red"></div>
            <div id="b" style="position:absolute;left:0;top:0;width:50px;height:50px;background:blue"></div>
        </body></html>"#,
    );
    let out = rt
        .evaluate(
            r#"(function() {
                const before = document.elementFromPoint(25, 25)?.id || null;
                // Move #a (smaller NodeId) AFTER #b in DOM order; #a must now paint on top.
                const a = document.getElementById("a");
                document.body.appendChild(a);
                const after = document.elementFromPoint(25, 25)?.id || null;
                return { before, after };
            })()"#,
        )
        .expect("eval");
    assert_eq!(
        out["before"], "b",
        "initially #b is later in DOM order: {out}"
    );
    assert_eq!(
        out["after"], "a",
        "after moving #a after #b, DOM tree order tie-break must pick #a: {out}"
    );
}

#[cfg(feature = "screenshot")]
#[test]
fn t12_nowrap_parent_preserves_wrapping_normal_inline_span() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><body style="margin:0;font-size:16px;line-height:20px">
            <div style="width:60px;white-space:nowrap">
                <span id="s" style="white-space:normal">one two three four five six</span>
            </div>
        </body></html>"#,
    );
    let out = rt
        .evaluate(
            r#"(function() {
                const r = document.getElementById("s").getBoundingClientRect();
                return { w: r.width, h: r.height };
            })()"#,
        )
        .expect("eval");
    let h = out["h"].as_f64().unwrap_or(0.0);
    assert!(
        h > 30.0,
        "white-space:normal inline span inside white-space:nowrap parent must wrap across multiple lines, got {out}"
    );
}
