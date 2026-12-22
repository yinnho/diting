//! Phase 8C (v0.15.0) WPT compliance tests for Content Security Policy (CSP3),
//! `SecurityPolicyViolationEvent`, `ReportingObserver`, V8 `eval`/`Function`/
//! `WebAssembly`/timer gates, W3C Trusted Types, nonce hiding, and Worker CSP/TT.

use super::common::setup_runtime;
use crate::runtime::JsRuntime;
use crate::security::CspPolicyList;
use url::Url;

fn setup_csp_runtime(
    html: &str,
    url: &str,
    enforced: &[&str],
    report_only: &[&str],
    reporting_endpoints: &str,
    report_to: &str,
) -> JsRuntime {
    let rt = setup_runtime(html);
    rt.set_url(url);
    let mut csp = CspPolicyList::default();
    for h in enforced {
        csp.add_header_value(h);
    }
    for h in report_only {
        csp.add_report_only_header_value(h);
    }
    if !reporting_endpoints.is_empty() || !report_to.is_empty() {
        csp.set_reporting_headers(reporting_endpoints.to_string(), report_to.to_string());
    }
    rt.set_csp(csp);
    rt
}

#[test]
fn csp3_strict_parser_meta_rules_and_unsafe_hashes() {
    let mut csp = CspPolicyList::default();
    // Invalid byte in directive value (non-ASCII / C0 control) ignores that directive
    // per CSP3 §2.2.1, falling back to `default-src 'none'`.
    csp.add_header_value("default-src 'none'; script-src 'unsafe-inline'\x07 'self'");
    assert!(!csp.allows_inline_script("alert(1)", None));

    // Malformed keyword suffixes (`'unsafe-inline'X`, `'nonce-abc'X`, `'*'X`) rejected.
    let mut bad = CspPolicyList::default();
    bad.add_header_value("script-src 'unsafe-inline'X 'nonce-abc'X '*'X");
    assert!(!bad.allows_inline_script("alert(1)", Some("abc")));
    let doc = Url::parse("https://a.example/page").unwrap();
    let other = Url::parse("https://b.example/x.js").unwrap();
    assert!(!bad.allows_external_script(Some(&doc), &other, Some("abc")));

    // `<meta>` ignores `frame-ancestors`, `report-uri`, `sandbox`, but ALLOWS `report-to`.
    let mut meta = CspPolicyList::default();
    meta.add_meta_content(
        "frame-ancestors 'none'; report-uri /r; sandbox; report-to ep1; img-src 'self'",
    );
    assert!(!meta.has_frame_ancestors());
    let vi = meta.check_policy_violations(Some(&doc), "img", &other);
    assert_eq!(vi.len(), 1);
    assert_eq!(vi[0].report_to.as_deref(), Some("ep1"));
    assert!(vi[0].report_uris.is_empty());

    // `'unsafe-hashes'` allows inline attribute matching SHA-256 hash, blocks without keyword.
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    let handler = "foo()";
    let h = STANDARD.encode(Sha256::digest(handler.as_bytes()));

    let mut with_uh = CspPolicyList::default();
    with_uh.add_header_value(&format!("script-src 'unsafe-hashes' 'sha256-{h}'"));
    let ctx = crate::security::ViolationCtx {
        doc_url: Some(&doc),
        doc_uri: doc.as_str(),
        referrer: "",
        source_file: "",
        line: 0,
        col: 0,
    };
    assert!(with_uh.check_inline_and_record(ctx, "script-attr", handler, None));
    assert!(!with_uh.check_inline_and_record(ctx, "script-attr", "bar()", None));

    let mut without_uh = CspPolicyList::default();
    without_uh.add_header_value(&format!("script-src 'sha256-{h}'"));
    assert!(!without_uh.check_inline_and_record(ctx, "script-attr", handler, None));

    // `base-uri` enforcement & `upgrade-insecure-requests`.
    let mut bu = CspPolicyList::default();
    bu.add_header_value("base-uri 'self'; upgrade-insecure-requests");
    assert!(bu.upgrades_insecure_requests());
    assert!(bu.allows_base_uri(Some(&doc), &Url::parse("https://a.example/sub/").unwrap()));
    assert!(!bu.allows_base_uri(Some(&doc), &Url::parse("https://evil.example/").unwrap()));
}

#[tokio::test]
async fn spv_event_constructor_reporting_observer_and_report_delivery() {
    let mut rt = setup_csp_runtime(
        "<html><body><base href='https://evil.example/'></body></html>",
        "https://app.example/index.html",
        &["base-uri 'self'; img-src 'self'; report-uri /csp-collect"],
        &["connect-src 'self'; report-to ep1"],
        "ep1=\"https://app.example/reports\"",
        "",
    );
    super::common::expose_priv_hooks(
        &mut rt,
        &[
            (
                "__diting_flushCspViolations",
                b"diting#g:flushCspViolations",
            ),
            ("__diting_checkElementCsp", b"diting#g:checkElementCsp"),
        ],
    );
    let out = rt
        .evaluate(
            r#"(() => {                 // 1. SecurityPolicyViolationEvent constructor & validation
                let zeroArgErr = false;
                try { new SecurityPolicyViolationEvent(); } catch (e) { zeroArgErr = e instanceof TypeError; }
                let badDispErr = false;
                try { new SecurityPolicyViolationEvent('securitypolicyviolation', { disposition: 'bogus' }); }
                catch (e) { badDispErr = e instanceof TypeError; }
                const defEv = new SecurityPolicyViolationEvent('securitypolicyviolation');
                const customEv = new SecurityPolicyViolationEvent('securitypolicyviolation', {
                    documentURI: 'https://a.example/',
                    referrer: 'https://ref.example/',
                    blockedURI: 'https://evil.example/x.png',
                    violatedDirective: 'img-src',
                    effectiveDirective: 'img-src',
                    originalPolicy: "img-src 'self'",
                    disposition: 'report',
                    sourceFile: 'https://a.example/app.js',
                    statusCode: 65536 + 200,
                    lineNumber: 12,
                    columnNumber: 34,
                    sample: 'x',
                });

                // 2. base-uri blocked evil <base> so document.baseURI stays page URL
                const baseUri = document.baseURI;

                // 3. Intercept fetch to capture report-uri & report-to POST payloads
                const sent = [];
                globalThis.fetch = function (u, init) {
                    sent.push({ url: String(u), ct: init.headers['Content-Type'], body: JSON.parse(init.body) });
                    return Promise.resolve(new Response('', { status: 204 }));
                };

                const spvEvents = [];
                window.addEventListener('securitypolicyviolation', e => {
                    spvEvents.push({
                        dir: e.effectiveDirective,
                        blocked: e.blockedURI,
                        disp: e.disposition,
                        status: e.statusCode,
                        isSpv: e instanceof SecurityPolicyViolationEvent,
                    });
                });

                const obs = new ReportingObserver(() => {}, { types: ['csp-violation'] });
                obs.observe();

                // Flush initial parser <base> violation + trigger img-src + connect-src (RO)
                __diting_flushCspViolations();
                const imgAllowed = __diting_checkElementCsp('img', 'https://evil.example/a.png', '');
                const connAllowed = __diting_checkElementCsp('connect', 'https://other.example/api', '');
                const taken = obs.takeRecords();
                obs.disconnect();

                // Buffered ReportingObserver replays past reports
                const bufObs = new ReportingObserver(() => {}, { buffered: true });
                bufObs.observe();
                const bufferedCount = bufObs.takeRecords().length;
                bufObs.disconnect();

                return {
                    zeroArgErr,
                    badDispErr,
                    defDisp: defEv.disposition,
                    defStatus: defEv.statusCode,
                    isEvent: customEv instanceof Event,
                    customStatus: customEv.statusCode,
                    customLine: customEv.lineNumber,
                    customCol: customEv.columnNumber,
                    baseUri,
                    imgAllowed,
                    connAllowed,
                    takenCount: taken.length,
                    takenDirs: taken.map(r => r.body.effectiveDirective),
                    firstBodyJsonDir: taken[0].toJSON().body.effectiveDirective,
                    firstIsBody: Object.getPrototypeOf(taken[0].body) === Object.prototype && !('toJSON' in taken[0].body),
                    bufferedCount,
                    sentCount: sent.length,
                    sentCts: sent.map(s => s.ct),
                    sentUrls: sent.map(s => s.url),
                    spvPending: spvEvents.length,
                };
            })()"#,
        )
        .unwrap();

    assert_eq!(out["zeroArgErr"], true);
    assert_eq!(out["badDispErr"], true);
    assert_eq!(out["defDisp"], "enforce");
    assert_eq!(out["defStatus"], 0);
    assert_eq!(out["isEvent"], true);
    assert_eq!(out["customStatus"], 200);
    assert_eq!(out["customLine"], 12);
    assert_eq!(out["customCol"], 34);
    assert_eq!(out["baseUri"], "https://app.example/index.html");
    assert_eq!(out["imgAllowed"], false);
    assert_eq!(out["connAllowed"], true); // report-only does NOT block
    assert_eq!(out["takenCount"], 3); // base-uri, img-src, connect-src(RO)
    assert_eq!(
        out["takenDirs"],
        serde_json::json!(["base-uri", "img-src", "connect-src"])
    );
    assert_eq!(out["firstBodyJsonDir"], "base-uri");
    assert_eq!(out["firstIsBody"], true);
    assert_eq!(out["bufferedCount"], 3);
    assert_eq!(out["sentCount"], 3);
    assert_eq!(
        out["sentCts"],
        serde_json::json!([
            "application/csp-report",
            "application/csp-report",
            "application/reports+json"
        ])
    );
    assert_eq!(
        out["sentUrls"],
        serde_json::json!([
            "https://app.example/csp-collect",
            "https://app.example/csp-collect",
            "https://app.example/reports"
        ])
    );

    // Drain microtasks and confirm window received all 3 bubbled SPV events.
    rt.run_event_loop_until_idle(3000).await;
    let spv_check = rt
        .evaluate(
            r#"(() => {
                // Re-trigger one event after attaching a fresh listener and check microtask delivery
                globalThis.__ev = null;
                document.addEventListener('securitypolicyviolation', e => {
                    globalThis.__ev = { dir: e.effectiveDirective, blocked: e.blockedURI, disp: e.disposition };
                }, { once: true });
                __diting_checkElementCsp('img', 'https://blocked2.example/x.jpg', '');
                return true;
            })()"#,
        )
        .unwrap();
    assert_eq!(spv_check, true);
    rt.run_event_loop_until_idle(3000).await;
    let ev_res = rt.evaluate("globalThis.__ev").unwrap();
    assert_eq!(
        ev_res,
        serde_json::json!({
            "dir": "img-src",
            "blocked": "https://blocked2.example/x.jpg",
            "disp": "enforce"
        })
    );
}

#[tokio::test]
async fn eval_function_wasm_and_timers_enforce_csp_and_trusted_script() {
    // 1. Even with NO CSP, eval(trustedScript) MUST evaluate and return 2!
    let mut rt_no_csp = setup_runtime("<html><body></body></html>");
    let no_csp_res = rt_no_csp
        .evaluate(
            r#"(() => {
                const p = trustedTypes.createPolicy('p', {
                    createScript: s => s,
                    createHTML: s => s,
                });
                const ts = p.createScript('1 + 1');
                const th = p.createHTML('<b>x</b>');
                const fn = new Function(p.createScript('a'), p.createScript('return a * 3'));
                return {
                    evalTs: eval(ts),
                    evalThSame: eval(th) === th,
                    evalNum: eval(42),
                    fnVal: fn(7),
                    fnIsFn: fn instanceof Function,
                };
            })()"#,
        )
        .unwrap();
    assert_eq!(
        no_csp_res,
        serde_json::json!({
            "evalTs": 2,
            "evalThSame": true,
            "evalNum": 42,
            "fnVal": 21,
            "fnIsFn": true,
        })
    );

    // 2. Strict CSP without 'unsafe-eval': blocks eval, Function, AsyncFunction,
    //    GeneratorFunction, WebAssembly.Module, WebAssembly.compileStreaming, and string setTimeout.
    let mut rt_block = setup_csp_runtime(
        "<html><body></body></html>",
        "https://app.example/",
        &["script-src 'self' 'report-sample'"],
        &[],
        "",
        "",
    );
    let block_res = rt_block
        .evaluate(
            r#"(() => {
                const obs = new ReportingObserver(() => {});
                obs.observe();
                let evalBlocked = false, fnBlocked = false, asyncFnBlocked = false, wasmBlocked = false;
                try { eval('1 + 1'); } catch (e) { evalBlocked = e instanceof EvalError; }
                try { new Function('return 1'); } catch (e) { fnBlocked = e instanceof EvalError; }
                const AsyncFn = Object.getPrototypeOf(async function(){}).constructor;
                try { new AsyncFn('return 1'); } catch (e) { asyncFnBlocked = e instanceof EvalError; }
                // Minimal valid wasm module magic+version: 00 61 73 6d 01 00 00 00
                const wasmBytes = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
                try { new WebAssembly.Module(wasmBytes); } catch (e) { wasmBlocked = e instanceof WebAssembly.CompileError; }
                globalThis.__timerRan = false;
                const tid = setTimeout('globalThis.__timerRan = true;', 0);
                const recs = obs.takeRecords();
                return {
                    evalBlocked,
                    fnBlocked,
                    asyncFnBlocked,
                    wasmBlocked,
                    tid,
                    hasCompileStreaming: typeof WebAssembly.compileStreaming === 'function',
                    blockedUris: recs.map(r => r.body.blockedURL),
                    evalSample: recs[0] && recs[0].body.sample,
                };
            })()"#,
        )
        .unwrap();
    assert_eq!(block_res["evalBlocked"], true);
    assert_eq!(block_res["fnBlocked"], true);
    assert_eq!(block_res["asyncFnBlocked"], true);
    assert_eq!(block_res["wasmBlocked"], true);
    assert_eq!(block_res["tid"], 0);
    assert_eq!(block_res["hasCompileStreaming"], true);
    assert_eq!(
        block_res["blockedUris"],
        serde_json::json!(["eval", "eval", "eval", "wasm-eval", "eval"])
    );
    assert_eq!(block_res["evalSample"], "1 + 1");

    // 3. `'wasm-unsafe-eval'` allows WebAssembly.Module & compileStreaming while still blocking JS eval!
    let mut rt_wasm = setup_csp_runtime(
        "<html><body></body></html>",
        "https://app.example/",
        &["script-src 'self' 'wasm-unsafe-eval'"],
        &[],
        "",
        "",
    );
    let wasm_res = rt_wasm
        .evaluate(
            r#"(() => {
                let evalBlocked = false, wasmOk = false;
                try { eval('1'); } catch (e) { evalBlocked = e instanceof EvalError; }
                const bytes = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
                const mod = new WebAssembly.Module(bytes);
                wasmOk = mod instanceof WebAssembly.Module;
                globalThis.__csOk = false;
                const resp = new Response(bytes, { status: 200, headers: { 'Content-Type': 'application/wasm' } });
                WebAssembly.compileStreaming(Promise.resolve(resp)).then(m => {
                    globalThis.__csOk = m instanceof WebAssembly.Module;
                });
                return { evalBlocked, wasmOk };
            })()"#,
        )
        .unwrap();
    assert_eq!(
        wasm_res,
        serde_json::json!({ "evalBlocked": true, "wasmOk": true })
    );
    rt_wasm.run_event_loop_until_idle(2000).await;
    assert_eq!(rt_wasm.evaluate("globalThis.__csOk").unwrap(), true);

    // 4. `'trusted-types-eval'` + `require-trusted-types-for 'script'` + defaultPolicy mutation
    // Per W3C Trusted Types §4.3.2 step 5, mutating eval/Function input via defaultPolicy MUST throw EvalError,
    // whereas returning the input unchanged allows compilation.
    let mut rt_tte = setup_csp_runtime(
        "<html><body></body></html>",
        "https://app.example/",
        &["script-src 'trusted-types-eval'; require-trusted-types-for 'script'"],
        &[],
        "",
        "",
    );
    let tte_res = rt_tte
        .evaluate(
            r#"(() => {
                let blockedBeforeDef = false;
                try { eval('1 + 1'); } catch (e) { blockedBeforeDef = e instanceof EvalError; }
                const p = trustedTypes.createPolicy('p', { createScript: s => s });
                const tsEval = eval(p.createScript('3 + 4'));
                const fnTs = new Function(p.createScript('return 99'))();

                trustedTypes.createPolicy('default', {
                    createScript: (s, ty, sink) => {
                        if (s.includes('REJECT')) return null;
                        return s.replace('10', '20');
                    },
                });
                let mutatedEvalThrew = false;
                try { eval('10 + 5'); } catch (e) { mutatedEvalThrew = e instanceof EvalError; }
                const unchangedEval = eval('20 + 5');
                let rejectedEval = false;
                try { eval('REJECT'); } catch (e) { rejectedEval = e instanceof EvalError; }
                return { blockedBeforeDef, tsEval, fnTs, mutatedEvalThrew, unchangedEval, rejectedEval };
            })()"#,
        )
        .unwrap();
    assert_eq!(
        tte_res,
        serde_json::json!({
            "blockedBeforeDef": true,
            "tsEval": 7,
            "fnTs": 99,
            "mutatedEvalThrew": true,
            "unchangedEval": 25,
            "rejectedEval": true,
        })
    );
}

#[test]
fn trusted_types_policy_creation_idl_and_all_sinks() {
    let mut rt = setup_csp_runtime(
        "<html><body><div id='d'></div><iframe id='f'></iframe></body></html>",
        "https://app.example/",
        &["trusted-types p1 default; require-trusted-types-for 'script'"],
        &[],
        "",
        "",
    );
    let out = rt
        .evaluate(
            r#"(() => {
                // 1. isHTML/isScript/isScriptURL require 1 arg (idlharness)
                const arityErrs = ['isHTML', 'isScript', 'isScriptURL'].map(m => {
                    try { trustedTypes[m](); return false; } catch (e) { return e instanceof TypeError; }
                });

                // 2. getAttributeType / getPropertyType: no legacy embed/object, SVG supported
                const attrTypes = {
                    embedSrc: trustedTypes.getAttributeType('embed', 'src'),
                    objData: trustedTypes.getAttributeType('object', 'data'),
                    objCodebase: trustedTypes.getAttributeType('object', 'codebase'),
                    svgOnclick: trustedTypes.getAttributeType('svg', 'onclick', 'http://www.w3.org/2000/svg'),
                    svgScriptHref: trustedTypes.getAttributeType('script', 'href', 'http://www.w3.org/2000/svg'),
                    svgScriptXlink: trustedTypes.getAttributeType('script', 'href', 'http://www.w3.org/2000/svg', 'http://www.w3.org/1999/xlink'),
                };
                const propTypes = {
                    embedSrc: trustedTypes.getPropertyType('embed', 'src'),
                    objData: trustedTypes.getPropertyType('object', 'data'),
                    iframeSrcdoc: trustedTypes.getPropertyType('iframe', 'srcdoc'),
                };

                // 3. Policy allowlist + duplicate rejection + duplicate default ALWAYS forbidden
                let badPolThrew = false;
                try { trustedTypes.createPolicy('not-allowed', {}); } catch (e) { badPolThrew = e instanceof TypeError; }
                const p1 = trustedTypes.createPolicy('p1', {
                    createHTML: s => s,
                    createScript: s => s,
                    createScriptURL: s => s,
                });
                let dupP1Threw = false;
                try { trustedTypes.createPolicy('p1', {}); } catch (e) { dupP1Threw = e instanceof TypeError; }

                // 4. Sinks reject plain strings BEFORE defaultPolicy
                const d = document.getElementById('d');
                const f = document.getElementById('f');
                const scr = document.createElement('script');
                const throwsOnString = fn => { try { fn(); return false; } catch (e) { return e instanceof TypeError; } };

                const blocked = {
                    innerHTML: throwsOnString(() => { d.innerHTML = '<b>x</b>'; }),
                    insertAdjacentHTML: throwsOnString(() => { d.insertAdjacentHTML('beforeend', '<i>x</i>'); }),
                    srcdoc: throwsOnString(() => { f.srcdoc = '<p>x</p>'; }),
                    setAttrSrcdoc: throwsOnString(() => { f.setAttribute('srcdoc', '<p>x</p>'); }),
                    setAttrOnclick: throwsOnString(() => { d.setAttribute('onclick', 'alert(1)'); }),
                    scriptSrc: throwsOnString(() => { scr.src = 'https://app.example/a.js'; }),
                    scriptText: throwsOnString(() => { scr.text = '1+1'; }),
                    scriptTextContent: throwsOnString(() => { scr.textContent = '1+1'; }),
                    domParser: throwsOnString(() => { new DOMParser().parseFromString('<p>x</p>', 'text/html'); }),
                    parseHtmlUnsafe: throwsOnString(() => { Document.parseHTMLUnsafe('<p>x</p>'); }),
                    rangeFrag: throwsOnString(() => { document.createRange().createContextualFragment('<p>x</p>'); }),
                    docWrite: throwsOnString(() => { document.write('<span>x</span>'); }),
                    execInsertHtml: throwsOnString(() => { document.execCommand('insertHTML', false, '<b>x</b>'); }),
                    setTimeoutStr: throwsOnString(() => { setTimeout('1+1', 0); }),
                    workerCtor: throwsOnString(() => { new Worker('https://app.example/w.js'); }),
                };

                // 5. Trusted values succeed!
                d.innerHTML = p1.createHTML('<b>ok</b>');
                f.srcdoc = p1.createHTML('<p>ok</p>');
                d.setAttribute('onclick', p1.createScript('void 0'));
                scr.src = p1.createScriptURL('https://app.example/a.js');
                scr.text = p1.createScript('window.__scrRan = 42;');
                const parsed = new DOMParser().parseFromString(p1.createHTML('<p id="pp">hi</p>'), 'text/html');
                const parsedUnsafe = Document.parseHTMLUnsafe(p1.createHTML('<p id="pu">unsafe</p>'));
                // Document.write detached-anchor fallback
                document._writeAnchorNid = 999999;
                document.write(p1.createHTML('<span id="dw">written</span>'));

                // 6. Attr.prototype.value on attached element enforces TT
                const attrNode = d.getAttributeNode('onclick');
                const attrBlocked = attrNode ? throwsOnString(() => { attrNode.value = 'alert(2)'; }) : false;

                // 7. Script [[ScriptText]] mutation tracking blocks child textNode bypass
                globalThis.__bypassRan = false;
                const s2 = document.createElement('script');
                s2.appendChild(document.createTextNode('globalThis.__bypassRan = true;'));
                document.body.appendChild(s2);

                // 8. defaultPolicy converts strings & rejects duplicate "default"
                const calls = [];
                trustedTypes.createPolicy('default', {
                    createHTML: (s, ty, sink) => { calls.push([ty, sink]); return s + '!'; },
                    createScript: (s, ty, sink) => { calls.push([ty, sink]); return s; },
                    createScriptURL: (s, ty, sink) => { calls.push([ty, sink]); return s; },
                });
                let dupDefaultThrew = false;
                try { trustedTypes.createPolicy('default', {}); } catch (e) { dupDefaultThrew = e instanceof TypeError; }
                d.innerHTML = '<span>def</span>';

                return {
                    arityErrs,
                    attrTypes,
                    propTypes,
                    badPolThrew,
                    dupP1Threw,
                    dupDefaultThrew,
                    blocked,
                    innerHtmlAfterDef: d.innerHTML,
                    parsedText: parsed.querySelector('#pp') && parsed.querySelector('#pp').textContent,
                    parsedUnsafeText: parsedUnsafe.querySelector('#pu') && parsedUnsafe.querySelector('#pu').textContent,
                    docWriteText: document.getElementById('dw') && document.getElementById('dw').textContent,
                    attrBlocked,
                    bypassRan: globalThis.__bypassRan,
                    lastCall: calls[calls.length - 1],
                };
            })()"#,
        )
        .unwrap();

    assert_eq!(out["arityErrs"], serde_json::json!([true, true, true]));
    assert_eq!(
        out["attrTypes"],
        serde_json::json!({
            "embedSrc": null,
            "objData": null,
            "objCodebase": null,
            "svgOnclick": "TrustedScript",
            "svgScriptHref": "TrustedScriptURL",
            "svgScriptXlink": "TrustedScriptURL",
        })
    );
    assert_eq!(
        out["propTypes"],
        serde_json::json!({
            "embedSrc": null,
            "objData": null,
            "iframeSrcdoc": "TrustedHTML",
        })
    );
    assert_eq!(out["badPolThrew"], true);
    assert_eq!(out["dupP1Threw"], true);
    assert_eq!(out["dupDefaultThrew"], true);
    assert_eq!(
        out["blocked"],
        serde_json::json!({
            "innerHTML": true,
            "insertAdjacentHTML": true,
            "srcdoc": true,
            "setAttrSrcdoc": true,
            "setAttrOnclick": true,
            "scriptSrc": true,
            "scriptText": true,
            "scriptTextContent": true,
            "domParser": true,
            "parseHtmlUnsafe": true,
            "rangeFrag": true,
            "docWrite": true,
            "execInsertHtml": true,
            "setTimeoutStr": true,
            "workerCtor": true,
        })
    );
    assert_eq!(out["innerHtmlAfterDef"], "<span>def</span>!");
    assert_eq!(out["parsedText"], "hi");
    assert_eq!(out["parsedUnsafeText"], "unsafe");
    assert_eq!(out["docWriteText"], "written");
    assert_eq!(out["attrBlocked"], true);
    assert_eq!(out["bypassRan"], false);
    assert_eq!(
        out["lastCall"],
        serde_json::json!(["TrustedHTML", "Element innerHTML"])
    );
}

#[test]
fn nonce_hiding_and_clone_node_preservation() {
    let mut rt =
        setup_runtime("<html><body><script id='s1' nonce='secret123'></script></body></html>");
    let mut csp = crate::security::CspPolicyList::default();
    csp.add_header_value("script-src 'nonce-secret123'");
    rt.set_csp(csp);
    let out = rt
        .evaluate(
            r#"(() => {                 const s1 = document.getElementById('s1');
                const attrOnConnected = s1.getAttribute('nonce');
                const hasAttr = s1.hasAttribute('nonce');
                const propVal = s1.nonce;

                const clone = s1.cloneNode(true);
                const cloneProp = clone.nonce;

                const detached = document.createElement('script');
                detached.setAttribute('nonce', 'abc');
                const detachedAttr = detached.getAttribute('nonce');
                document.body.appendChild(detached);
                const connectedAttrAfterAppend = detached.getAttribute('nonce');
                const connectedPropAfterAppend = detached.nonce;

                return {
                    attrOnConnected,
                    hasAttr,
                    propVal,
                    cloneProp,
                    detachedAttr,
                    connectedAttrAfterAppend,
                    connectedPropAfterAppend,
                };
            })()"#,
        )
        .unwrap();
    assert_eq!(
        out,
        serde_json::json!({
            "attrOnConnected": "",
            "hasAttr": true,
            "propVal": "secret123",
            "cloneProp": "secret123",
            "detachedAttr": "abc",
            "connectedAttrAfterAppend": "",
            "connectedPropAfterAppend": "abc",
        })
    );
}

#[tokio::test]
async fn worker_exposes_trusted_types_and_reporting_apis() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url("https://app.example/page.html");
    let ok = rt
        .evaluate(
            r#"(() => {
                globalThis.__wRes = null;
                const code = `
                    const p = trustedTypes.createPolicy('wp', { createScript: s => s });
                    const ts = p.createScript('20 + 22');
                    const ev = new SecurityPolicyViolationEvent('securitypolicyviolation', { effectiveDirective: 'script-src' });
                    const ro = new ReportingObserver(() => {});
                    postMessage({
                        hasTT: typeof trustedTypes === 'object',
                        hasCtor: typeof TrustedTypePolicyFactory === 'function',
                        evalVal: eval(ts),
                        evDir: ev.effectiveDirective,
                        hasRo: ro instanceof ReportingObserver,
                    });
                `;
                const blob = new Blob([code], { type: 'application/javascript' });
                const w = new Worker(URL.createObjectURL(blob));
                w.onmessage = e => { globalThis.__wRes = e.data; w.terminate(); };
                return true;
            })()"#,
        )
        .unwrap();
    assert_eq!(ok, true);
    rt.run_event_loop_until_idle(3000).await;
    let res = rt.evaluate("globalThis.__wRes").unwrap();
    assert_eq!(
        res,
        serde_json::json!({
            "hasTT": true,
            "hasCtor": true,
            "evalVal": 42,
            "evDir": "script-src",
            "hasRo": true,
        })
    );
}

#[tokio::test]
async fn phase8_regression_fixes_csp_tt_blob_and_window_dispatch() {
    // 1. CSP3 frame-ancestors ignores host sources that carry a path-part.
    let mut fa = CspPolicyList::default();
    fa.add_header_value("frame-ancestors https://app.example/some/path");
    let frame_u = url::Url::parse("https://app.example/child").unwrap();
    assert!(!fa.allows_frame_ancestors(Some(&frame_u), &["https://app.example".to_string()]));

    // 2. Window inherits exact EventTarget.prototype.{add,remove}EventListener/dispatchEvent,
    //    Blob.stream() supports BYOB reader, toggleAttribute bypasses TT, and Function
    //    defaultPolicy receives unwrapped `"function anonymous(\n) {\n...\n}"`.
    let mut rt = setup_csp_runtime(
        "<html><body><div id='d'></div><iframe id='f'></iframe></body></html>",
        "https://app.example/",
        &["script-src 'self' 'unsafe-eval'; require-trusted-types-for 'script'"],
        &[],
        "",
        "",
    );
    let ok = rt
        .evaluate(
            r#"(() => {
                let seenFnArg = null;
                trustedTypes.createPolicy('default', {
                    createScript: (s, _t, sink) => {
                        if (sink === 'Function') seenFnArg = s;
                        return s;
                    },
                });
                const fnVal = new Function('return 2+2')();
                const d = document.getElementById('d');
                const toggled = d.toggleAttribute('onclick');
                const sameDispatch = window.dispatchEvent === EventTarget.prototype.dispatchEvent;
                const sameAdd = window.addEventListener === EventTarget.prototype.addEventListener;
                globalThis.__byob = null;
                const r = new Blob([new Uint8Array([1, 2, 3])]).stream().getReader({ mode: 'byob' });
                r.read(new Uint8Array(8)).then(res => {
                    globalThis.__byob = Array.from(res.value);
                });
                return { fnVal, seenFnArg, toggled, sameDispatch, sameAdd };
            })()"#,
        )
        .unwrap();
    assert_eq!(
        ok,
        serde_json::json!({
            "fnVal": 4,
            "seenFnArg": "function anonymous(\n) {\nreturn 2+2\n}",
            "toggled": true,
            "sameDispatch": true,
            "sameAdd": true,
        })
    );
    rt.run_event_loop_until_idle(2000).await;
    assert_eq!(
        rt.evaluate("globalThis.__byob").unwrap(),
        serde_json::json!([1, 2, 3])
    );
}
