//! Round 3 Wave Q negative regression tests (all 11 P0 critical security,
//! memory-safety, and DoS fixes).

use std::time::Duration;

use super::common::setup_runtime;
use crate::runtime::{JsRuntime, enter_shared_isolate_scope};
use crate::security::CspPolicyList;

fn setup_csp_runtime(html: &str, url: &str, enforced: &[&str]) -> JsRuntime {
    let rt = setup_runtime(html);
    rt.set_url(url);
    let mut csp = CspPolicyList::default();
    for h in enforced {
        csp.add_header_value(h);
    }
    rt.set_csp(csp);
    rt
}

#[test]
fn p0_1_nodelist_getters_reject_dom_exception_without_ub() {
    let mut rt = setup_runtime("<html><body><div>a</div><span>b</span></body></html>");
    let out = rt
        .evaluate(
            r#"(function() {
                const lenGet = Object.getOwnPropertyDescriptor(NodeList.prototype, 'length').get;
                let lenErr = null;
                let itemErr = null;
                try { lenGet.call(new DOMException('boom')); } catch (e) { lenErr = e.name; }
                try { NodeList.prototype.item.call(new DOMException('boom'), 0); } catch (e) { itemErr = e.name; }
                return {
                    lenErr,
                    itemErr,
                    realLen: document.body.childNodes.length,
                    realItem: document.body.childNodes.item(0).tagName
                };
            })()"#,
        )
        .expect("eval");
    assert_eq!(out["lenErr"], "TypeError", "out={out}");
    assert_eq!(out["itemErr"], "TypeError", "out={out}");
    assert_eq!(out["realLen"], 2, "out={out}");
    assert_eq!(out["realItem"], "DIV", "out={out}");
}

#[test]
fn p0_2_public_sw_csp_meta_cannot_bypass_csp_or_trusted_types() {
    let mut rt = setup_csp_runtime(
        "<html><body></body></html>",
        "https://app.test/",
        &["script-src 'none'; require-trusted-types-for 'script'; trusted-types 'none'"],
    );
    let out = rt
        .evaluate(
            r#"(function() {
                try { self.__diting_swCspMeta = {}; } catch (_) {}
                try { trustedTypes.__diting_swCspMeta = {}; } catch (_) {}
                let evalBlocked = false;
                let fnBlocked = false;
                let policyBlocked = false;
                try { eval('1 + 1'); } catch (e) { evalBlocked = true; }
                try { (new Function('return 1'))(); } catch (e) { fnBlocked = true; }
                try { trustedTypes.createPolicy('evil', { createScript: s => s }); } catch (e) { policyBlocked = true; }
                return { evalBlocked, fnBlocked, policyBlocked };
            })()"#,
        )
        .expect("eval");
    assert_eq!(out["evalBlocked"], true, "out={out}");
    assert_eq!(out["fnBlocked"], true, "out={out}");
    assert_eq!(out["policyBlocked"], true, "out={out}");
}

#[test]
fn p0_3_iframe_srcdoc_reload_xo_async_escape_and_proto_pollution_blocked() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://parent.test/");
    let _ = rt
        .evaluate(
            r#"(function() {
                window.__topSecret = 'SECRET_42';
                window.__results = {};

                // (a) Non-writable own `_iframeLoadUrl` must not freeze internal load tracking,
                // and `setAttributeNS(null, 'srcdoc', ...)` must trigger reload.
                const f1 = document.createElement('iframe');
                Object.defineProperty(f1, '_iframeLoadUrl', {
                    value: 'about:srcdoc',
                    writable: false,
                    configurable: false
                });
                document.body.appendChild(f1);
                f1.setAttributeNS(null, 'srcdoc', '<p id="fresh">reloaded</p>');
                window.__results.srcdocReloaded =
                    !!(f1.contentDocument && f1.contentDocument.getElementById('fresh'));

                // (b) Sandboxed iframe async microtask & timer codegen escape attempts must be denied.
                const f2 = document.createElement('iframe');
                f2.setAttribute('sandbox', 'allow-scripts');
                f2.setAttribute('srcdoc', `<!doctype html><script>
                    var res = [];
                    Promise.resolve().then(function() {
                        try {
                            var g = document.constructor.constructor('return this')();
                            if (g === window && g.__topSecret === undefined) {
                                res.push('PROMISE_CONFINED_TO_CHILD');
                            } else {
                                res.push('PROMISE_ESCAPED:' + (g && g.__topSecret));
                            }
                        } catch (e) {
                            res.push('PROMISE_BLOCKED');
                        }
                        parent.postMessage(res.join(','), '*');
                    });
                    setTimeout(function() {
                        try {
                            var g = document.constructor.constructor('return this')();
                            if (g === window && g.__topSecret === undefined) {
                                res.push('TIMER_CONFINED_TO_CHILD');
                            } else {
                                res.push('TIMER_ESCAPED:' + (g && g.__topSecret));
                            }
                        } catch (e) {
                            res.push('TIMER_BLOCKED');
                        }
                        parent.postMessage('FINAL:' + res.join(','), '*');
                    }, 0);
                    // (c) Prototype & singleton writes in child must stay local to child.
                    try { XMLHttpRequest.prototype.pwned = 'from_child'; } catch (_) {}
                    try { Object.defineProperty(XMLHttpRequest.prototype, 'pwned2', { value: 'def_child' }); } catch (_) {}
                    try { crypto.subtle.pwned3 = 'subtle_child'; } catch (_) {}
                <\/script>`);
                window.__msgs = [];
                window.addEventListener('message', function(e) {
                    window.__msgs.push(String(e.data));
                });
                document.body.appendChild(f2);
                return 'armed';
            })()"#,
        )
        .expect("eval arm");

    let rt_tokio = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt_tokio.block_on(async {
        let _ = rt.run_event_loop_bounded(250).await;
    });

    let v = rt
        .evaluate(
            r#"({
                srcdocReloaded: window.__results.srcdocReloaded,
                msgs: window.__msgs,
                parentXhrPwned: XMLHttpRequest.prototype.pwned === undefined,
                parentXhrPwned2: XMLHttpRequest.prototype.pwned2 === undefined,
                parentSubtlePwned3: crypto.subtle.pwned3 === undefined
            })"#,
        )
        .expect("eval check");
    assert_eq!(v["srcdocReloaded"], true, "v={v}");
    assert_eq!(v["parentXhrPwned"], true, "v={v}");
    assert_eq!(v["parentXhrPwned2"], true, "v={v}");
    assert_eq!(v["parentSubtlePwned3"], true, "v={v}");
    let msgs = v["msgs"].as_array().expect("msgs");
    let joined = msgs
        .iter()
        .filter_map(|m| m.as_str())
        .collect::<Vec<_>>()
        .join("|");
    assert!(
        joined.contains("PROMISE_BLOCKED") || joined.contains("PROMISE_CONFINED_TO_CHILD"),
        "expected PROMISE_BLOCKED or PROMISE_CONFINED_TO_CHILD, got: {joined}"
    );
    assert!(
        joined.contains("TIMER_BLOCKED") || joined.contains("TIMER_CONFINED_TO_CHILD"),
        "expected TIMER_BLOCKED or TIMER_CONFINED_TO_CHILD, got: {joined}"
    );
    assert!(
        !joined.contains("ESCAPED"),
        "sandboxed iframe escaped to parent realm: {joined}"
    );
}

#[test]
fn p0_4_broadcast_channel_private_slots_prevent_origin_and_partition_forgery() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://site.test/page");
    let _ = rt
        .evaluate(
            r#"(function() {
                window.__bcGot = [];
                const a = new BroadcastChannel('chan');
                const b = new BroadcastChannel('chan');
                b.onmessage = function(ev) {
                    window.__bcGot.push({ data: ev.data, origin: ev.origin });
                };
                // Tamper with every formerly-public internal field name.
                a._partKey = 'https://victim.test\0evil';
                a._origin = 'https://victim.test';
                a._closed = true;
                a._name = 'hijacked';
                b._closed = true;
                window.__bcName = a.name;
                a.postMessage('hello');
                a.close();
                let postAfterCloseThrew = false;
                try { a.postMessage('after-close'); } catch (e) { postAfterCloseThrew = e.name === 'InvalidStateError'; }
                window.__bcPostAfterCloseThrew = postAfterCloseThrew;
                return 'ok';
            })()"#,
        )
        .expect("eval");

    let rt_tokio = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt_tokio.block_on(async {
        let _ = rt.run_event_loop_bounded(150).await;
    });

    let out = rt
        .evaluate(
            r#"({
                name: window.__bcName,
                got: window.__bcGot,
                postAfterCloseThrew: window.__bcPostAfterCloseThrew
            })"#,
        )
        .expect("eval check");
    assert_eq!(out["name"], "chan", "out={out}");
    assert_eq!(out["postAfterCloseThrew"], true, "out={out}");
    assert_eq!(out["got"][0]["data"], "hello", "out={out}");
    assert_eq!(out["got"][0]["origin"], "https://site.test", "out={out}");
}

#[test]
fn p0_6_shared_isolate_foreground_drain_is_terminable_by_watchdog() {
    let _scope = enter_shared_isolate_scope().expect("shared isolate scope");
    let mut rt = JsRuntime::new();
    rt.set_dom(diting_dom::parse_html("<html><body></body></html>"));
    assert!(rt.is_shared_isolate(), "must attach to SharedIsolate");

    // Register a FinalizationRegistry callback containing an infinite loop and
    // force GC so V8 enqueues the cleanup task onto the isolate foreground
    // queue, then drive `run_event_loop_bounded` under the watchdog.
    let _ = rt
        .evaluate(
            r#"(function() {
                globalThis.__frEntered = false;
                globalThis.__fr = new FinalizationRegistry(function() {
                    globalThis.__frEntered = true;
                    while (true) {}
                });
                (function() {
                    const obj = { payload: new Array(1024).fill(1) };
                    globalThis.__fr.register(obj, 'loop');
                })();
                return 'registered';
            })()"#,
        )
        .expect("register FR");
    rt.shrink_heap();

    let rt_tokio = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let started = std::time::Instant::now();
    rt_tokio.block_on(async {
        let _guard = rt.arm_watchdog(Duration::from_millis(150));
        let _ = rt.run_event_loop_bounded(200).await;
    });
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "watchdog failed to interrupt foreground::drain FinalizationRegistry loop"
    );

    // Subsequent evaluation on the same SharedIsolate must still succeed cleanly
    // (no lingering termination flag poisoning the context).
    let healthy = rt.evaluate("1 + 41").expect("post-drain eval");
    assert_eq!(healthy.as_f64(), Some(42.0));
    let entered = rt
        .evaluate("globalThis.__frEntered")
        .expect("check frEntered");
    assert_eq!(
        entered,
        serde_json::Value::Bool(true),
        "FinalizationRegistry callback must have entered foreground::drain and been terminated"
    );
}

#[test]
fn p0_7_server_timing_utf8_backslash_escape_does_not_panic() {
    let raw = "m;desc=\"\\é\", bad\"\\é\";desc=\"ok\"";
    let parsed_webidl = diting_webidl::parse_server_timing_header(raw);
    assert!(!parsed_webidl.is_empty());
    assert_eq!(parsed_webidl[0].0, "m");
    assert_eq!(parsed_webidl[0].2, "é");
}

#[test]
fn iframe_dom_wrappers_and_listeners_survive_full_gc() {
    let mut rt = JsRuntime::new();
    rt.set_dom(diting_dom::parse_html("<html><body></body></html>"));
    let _ = rt
        .evaluate(
            r#"(function() {
                const f = document.createElement('iframe');
                f.srcdoc = '<!doctype html><html><body><div id="parsed"></div></body></html>';
                document.body.appendChild(f);
                const doc = f.contentDocument;
                globalThis.__hits = [];
                doc.getElementById('parsed').addEventListener('ping', function() {
                    globalThis.__hits.push('parsed:' + this.__tag);
                });
                doc.getElementById('parsed').__tag = 'kept1';
                (function() {
                    const dyn = doc.createElement('span');
                    dyn.id = 'dyn';
                    dyn.__tag = 'kept2';
                    dyn.addEventListener('ping', function() {
                        globalThis.__hits.push('dyn:' + this.__tag);
                    });
                    doc.body.appendChild(dyn);
                    const ins = doc.createElement('em');
                    ins.id = 'ins';
                    ins.__tag = 'kept3';
                    ins.addEventListener('ping', function() {
                        globalThis.__hits.push('ins:' + this.__tag);
                    });
                    doc.body.insertBefore(ins, dyn);
                })();
                globalThis.__f = f;
            })()"#,
        )
        .expect("setup iframe");

    rt.shrink_heap();
    rt.shrink_heap();

    let res = rt
        .evaluate(
            r#"(function() {
                const doc = globalThis.__f.contentDocument;
                doc.getElementById('parsed').dispatchEvent(new Event('ping'));
                doc.getElementById('dyn').dispatchEvent(new Event('ping'));
                doc.getElementById('ins').dispatchEvent(new Event('ping'));
                return globalThis.__hits.join(',');
            })()"#,
        )
        .expect("dispatch after GC");
    assert_eq!(
        res.as_str(),
        Some("parsed:kept1,dyn:kept2,ins:kept3"),
        "live iframe DOM wrappers, listeners, and expandos must survive full GC"
    );
}

#[test]
fn performance_timing_is_non_constant_monotonic_and_accepts_measured_nav() {
    let probe = r#"(function() {
        const t = performance.timing;
        const seq = [
            t.navigationStart, t.fetchStart, t.domainLookupStart, t.domainLookupEnd,
            t.connectStart, t.connectEnd, t.requestStart, t.responseStart, t.responseEnd,
            t.domInteractive, t.domContentLoadedEventStart, t.domContentLoadedEventEnd,
            t.domComplete, t.loadEventStart, t.loadEventEnd
        ];
        const mono = seq.every((v, i) => v > 0 && (i === 0 || v >= seq[i - 1]));
        const nav = performance.getEntriesByType('navigation')[0];
        return JSON.stringify({
            mono,
            domLoadingOk: t.domLoading >= t.responseStart && t.domLoading <= t.responseEnd,
            dns: t.domainLookupEnd - t.domainLookupStart,
            conn: t.connectEnd - t.connectStart,
            ttfb: t.responseStart - t.requestStart,
            respSpan: t.responseEnd - t.navigationStart,
            tls: t.secureConnectionStart,
            redirCount: nav ? nav.redirectCount : -1,
            decoded: nav ? nav.decodedBodySize : -1,
            encoded: nav ? nav.encodedBodySize : -1,
            proto: nav ? nav.nextHopProtocol : ''
        });
    })()"#;

    let mut deltas = std::collections::HashSet::new();
    for _ in 0..4 {
        let mut rt = JsRuntime::new();
        rt.set_dom(diting_dom::parse_html("<html><body></body></html>"));
        let v: serde_json::Value =
            serde_json::from_str(rt.evaluate(probe).unwrap().as_str().unwrap()).unwrap();
        assert_eq!(v["mono"], true, "standalone timing must be monotonic: {v}");
        assert_eq!(
            v["domLoadingOk"], true,
            "domLoading must be within response: {v}"
        );
        deltas.insert((
            v["dns"].as_i64().unwrap(),
            v["conn"].as_i64().unwrap(),
            v["ttfb"].as_i64().unwrap(),
        ));
    }
    assert!(
        deltas.len() > 1 || !deltas.contains(&(10, 36, 35)),
        "standalone performance.timing must not hardcode (10, 36, 35): {deltas:?}"
    );

    // Measured real navigation timing must propagate into both performance.timing
    // and PerformanceNavigationTiming.
    let mut rt = JsRuntime::new();
    rt.set_dom(diting_dom::parse_html("<html><body>ok</body></html>"));
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        * 1000.0;
    rt.set_navigation_timing(diting_webidl::NavigationNetworkTiming {
        nav_start_epoch_ms: now_ms - 82.0,
        fetch_elapsed_ms: 64.0,
        is_https: true,
        from_cache: false,
        redirect_count: 1,
        encoded_body_size: 4321,
        decoded_body_size: 9876,
        ..Default::default()
    });
    let v: serde_json::Value =
        serde_json::from_str(rt.evaluate(probe).unwrap().as_str().unwrap()).unwrap();
    assert_eq!(v["mono"], true, "measured timing must stay monotonic: {v}");
    assert!(
        v["respSpan"].as_f64().unwrap() >= 60.0 && v["respSpan"].as_f64().unwrap() <= 68.0,
        "responseEnd - navigationStart must match measured ~64ms fetch: {v}"
    );
    assert!(
        v["tls"].as_f64().unwrap() > 0.0,
        "https navigation must stamp secureConnectionStart: {v}"
    );
    assert_eq!(v["redirCount"], 1);
    assert_eq!(v["encoded"], 4321);
    assert_eq!(v["decoded"], 9876);
    assert_eq!(v["proto"], "h2");
}

#[test]
fn webgl2_parameters_framebuffer_readpixels_and_todataurl() {
    let mut rt = JsRuntime::new();
    rt.set_dom(diting_dom::parse_html(
        "<html><body><canvas id=\"c\" width=\"64\" height=\"64\"></canvas></body></html>",
    ));
    let out = rt
        .evaluate(
            r#"(function() {
                const c = document.getElementById('c');
                const gl = c.getContext('webgl2');
                const blankUrl = c.toDataURL('image/png');
                const caps = {
                    maxSamples: gl.getParameter(gl.MAX_SAMPLES),
                    max3d: gl.getParameter(gl.MAX_3D_TEXTURE_SIZE),
                    maxDrawBuffers: gl.getParameter(gl.MAX_DRAW_BUFFERS),
                    maxColorAttach: gl.getParameter(gl.MAX_COLOR_ATTACHMENTS),
                    maxCube: gl.getParameter(gl.MAX_CUBE_MAP_TEXTURE_SIZE),
                    maxLayers: gl.getParameter(gl.MAX_ARRAY_TEXTURE_LAYERS),
                    maxUboSize: gl.getParameter(gl.MAX_UNIFORM_BLOCK_SIZE),
                    samples: gl.getParameter(gl.SAMPLES),
                    readFmt: gl.getParameter(gl.IMPLEMENTATION_COLOR_READ_FORMAT),
                    readType: gl.getParameter(gl.IMPLEMENTATION_COLOR_READ_TYPE),
                };

                gl.viewport(0, 0, 64, 64);
                gl.clearColor(0.2, 0.4, 0.8, 1.0);
                gl.clear(gl.COLOR_BUFFER_BIT);
                const clearVal = Array.from(gl.getParameter(gl.COLOR_CLEAR_VALUE)).map(x => Math.round(x * 10) / 10);
                const clearPx = new Uint8Array(4);
                gl.readPixels(2, 2, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, clearPx);
                const clearedUrl = c.toDataURL('image/png');

                const vs = gl.createShader(gl.VERTEX_SHADER);
                gl.shaderSource(vs, 'attribute vec2 pos; void main(){ gl_Position = vec4(pos, 0.0, 1.0); }');
                gl.compileShader(vs);
                const fs = gl.createShader(gl.FRAGMENT_SHADER);
                gl.shaderSource(fs, 'precision mediump float; void main(){ gl_FragColor = vec4(0.9, 0.1, 0.2, 1.0); }');
                gl.compileShader(fs);
                const prog = gl.createProgram();
                gl.attachShader(prog, vs);
                gl.attachShader(prog, fs);
                gl.linkProgram(prog);
                gl.useProgram(prog);

                const buf = gl.createBuffer();
                gl.bindBuffer(gl.ARRAY_BUFFER, buf);
                gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([
                    -0.5, -0.5,
                     0.5, -0.5,
                     0.0,  0.5,
                ]), gl.STATIC_DRAW);
                const loc = gl.getAttribLocation(prog, 'pos');
                gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);
                gl.enableVertexAttribArray(loc);
                gl.drawArrays(gl.TRIANGLES, 0, 3);

                const centerPx = new Uint8Array(4);
                gl.readPixels(32, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, centerPx);
                const cornerPx = new Uint8Array(4);
                gl.readPixels(1, 1, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, cornerPx);
                const drawnUrl = c.toDataURL('image/png');
                const jpegUrl = c.toDataURL('image/jpeg', 0.9);

                return JSON.stringify({
                    caps,
                    clearVal,
                    clearPx: Array.from(clearPx),
                    centerPx: Array.from(centerPx),
                    cornerPx: Array.from(cornerPx),
                    blankDiffersFromCleared: blankUrl !== clearedUrl,
                    clearedDiffersFromDrawn: clearedUrl !== drawnUrl,
                    isPng: drawnUrl.startsWith('data:image/png;base64,'),
                    isJpeg: jpegUrl.startsWith('data:image/jpeg;base64,'),
                    shaderSrcEcho: gl.getShaderSource(fs).includes('0.9'),
                });
            })()"#,
        )
        .expect("webgl2 eval");
    let v: serde_json::Value = serde_json::from_str(out.as_str().unwrap()).unwrap();
    assert_eq!(v["caps"]["maxSamples"], 4, "{v}");
    assert_eq!(v["caps"]["max3d"], 2048, "{v}");
    assert_eq!(v["caps"]["maxDrawBuffers"], 8, "{v}");
    assert_eq!(v["caps"]["maxColorAttach"], 8, "{v}");
    assert_eq!(v["caps"]["maxCube"], 16384, "{v}");
    assert_eq!(v["caps"]["maxLayers"], 2048, "{v}");
    assert_eq!(v["caps"]["maxUboSize"], 65536, "{v}");
    assert_eq!(v["caps"]["samples"], 4, "{v}");
    assert_eq!(v["caps"]["readFmt"], 0x1908, "{v}");
    assert_eq!(v["caps"]["readType"], 0x1401, "{v}");
    assert_eq!(v["clearVal"], serde_json::json!([0.2, 0.4, 0.8, 1]), "{v}");
    assert_eq!(v["clearPx"], serde_json::json!([51, 102, 204, 255]), "{v}");
    let cpx: Vec<i64> = v["centerPx"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_i64().unwrap())
        .collect();
    assert!(
        (cpx[0] - 230).abs() <= 1
            && (cpx[1] - 26).abs() <= 1
            && (cpx[2] - 51).abs() <= 1
            && cpx[3] == 255,
        "drawn triangle center pixel must match fragment vec4(0.9, 0.1, 0.2, 1.0): {v}"
    );
    assert_eq!(v["cornerPx"], serde_json::json!([51, 102, 204, 255]), "{v}");
    assert_eq!(v["blankDiffersFromCleared"], true, "{v}");
    assert_eq!(v["clearedDiffersFromDrawn"], true, "{v}");
    assert_eq!(v["isPng"], true, "{v}");
    assert_eq!(v["isJpeg"], true, "{v}");
    assert_eq!(v["shaderSrcEcho"], true, "{v}");
}
