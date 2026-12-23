//! Integration tests verifying Chrome 157 native WebIDL tables
//! (tables now live directly in `diting_webidl::webapi`, Phase B1).

#[cfg(test)]
mod tests {
    use crate::runtime::JsRuntime;

    #[test]
    fn native_webidl_tables_replace_stub_members_defaults_and_gpu_stubs() {
        let mut rt = JsRuntime::new();
        let dom = diting_dom::parse_html("<html><body></body></html>");
        rt.set_dom(dom);
        let v = rt
            .evaluate(
                r#"(() => {
                    const out = {};
                    // 1. Native GPU & GPUAdapter (replaced gpu_stubs.js)
                    let gpuCtorErr = '';
                    try { new GPU(); } catch (e) { gpuCtorErr = e.message; }
                    out.gpuCtorErr = gpuCtorErr;
                    out.gpuToStr = Function.prototype.toString.call(GPU.prototype.requestAdapter);
                    let gpuBrandErr = '';
                    try { GPU.prototype.getPreferredCanvasFormat.call({}); } catch (e) { gpuBrandErr = e.message; }
                    out.gpuBrandErr = gpuBrandErr;

                    // 2. Native patched Promise stubs (replaced stub_members.js)
                    const p1 = PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable();
                    const p2 = ImageDecoder.isTypeSupported('image/png');
                    const p3 = AudioDecoder.isConfigSupported({ codec: 'opus' });
                    out.promises = [p1 instanceof Promise, p2 instanceof Promise, p3 instanceof Promise];
                    out.pkcToStr = Function.prototype.toString.call(
                        PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable
                    );

                    // 3. Brand checks on legacy JS-constructed classes patched by Rust webidl
                    let wakeErr = '';
                    try { WakeLock.prototype.request.call({}); } catch (e) { wakeErr = e.message; }
                    out.wakeErr = wakeErr;
                    let usbErr = '';
                    try { USB.prototype.getDevices.call({}); } catch (e) { usbErr = e.message; }
                    out.usbErr = usbErr;

                    // 4. Chrome measured defaults (replaced stub_defaults.js)
                    const hl = new Highlight();
                    const st = new ScrollTimeline();
                    out.hlPriority = hl.priority;
                    out.hlType = hl.type;
                    out.stAxis = st.axis;

                    // 5. Phase B3b native window/ladder/slot passes
                    out.winSelf = window === self && top === window && frames === window && frameElement === null;
                    out.coi = crossOriginIsolated;
                    out.internalHidden = globalThis.__diting_internal_names === undefined;
                    const rect = document.createElementNS('http://www.w3.org/2000/svg', 'rect');
                    rect.setAttribute('class', 'a');
                    rect.attributeStyleMap.set('opacity', '0.5');
                    rect.setAttribute('transform', 'rotate(45)');
                    void rect.transform.baseVal;
                    out.rectOwnKeys = Reflect.ownKeys(rect).map(String);

                    // 6. Phase B4 direct OpState->DomTree HTML reflect (bypasses JS getAttribute & rejects SVG)
                    const a = document.createElement('a');
                    a.download = 'report.pdf';
                    a.getAttribute = () => 'SPOOFED';
                    out.directReflect = a.download;
                    const svgA = document.createElementNS('http://www.w3.org/2000/svg', 'a');
                    let svgReflectErr = '';
                    try { Object.getOwnPropertyDescriptor(HTMLAnchorElement.prototype, 'download').get.call(svgA); }
                    catch (e) { svgReflectErr = e.message; }
                    out.svgReflectErr = svgReflectErr;
                    out.noReflectPriv = globalThis.__diting_reflect_priv === undefined;

                    return out;
                })()"#,
            )
            .expect("eval runs");
        assert_eq!(v["winSelf"], true);
        assert_eq!(v["coi"], false);
        assert_eq!(v["internalHidden"], true);
        let internal_count = rt.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            diting_webidl::global_priv_get(scope, g, b"diting#g:internal_names")
                .and_then(|val| v8::Local::<v8::Set>::try_from(val).ok())
                .map(|s| s.size())
                .unwrap_or(0)
        });
        assert!(
            internal_count > 0,
            "private internal_names set must be populated"
        );
        assert_eq!(v["rectOwnKeys"], serde_json::json!([]));
        assert_eq!(v["directReflect"], "report.pdf");
        assert_eq!(v["svgReflectErr"], "Illegal invocation");
        assert_eq!(v["noReflectPriv"], true);
        assert!(
            v["gpuCtorErr"]
                .as_str()
                .unwrap_or("")
                .contains("Illegal constructor"),
            "unexpected gpuCtorErr: {}",
            v["gpuCtorErr"]
        );
        assert_eq!(v["gpuToStr"], "function requestAdapter() { [native code] }");
        assert_eq!(v["gpuBrandErr"], "Illegal invocation");
        assert_eq!(v["promises"], serde_json::json!([true, true, true]));
        assert_eq!(
            v["pkcToStr"],
            "function isUserVerifyingPlatformAuthenticatorAvailable() { [native code] }"
        );
        assert_eq!(v["wakeErr"], "Illegal invocation");
        assert_eq!(v["usbErr"], "Illegal invocation");
        assert_eq!(v["hlPriority"], 0);
        assert_eq!(v["hlType"], "highlight");
        assert_eq!(v["stAxis"], "block");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn all_method_ladders_exact_arity_shape_and_errors() {
        let mut rt = JsRuntime::new();
        let dom = diting_dom::parse_html("<html><body><div id='d'></div></body></html>");
        rt.set_dom(dom);

        let mut sync_lad: std::collections::BTreeMap<
            String,
            std::collections::BTreeMap<String, u8>,
        > = std::collections::BTreeMap::new();
        let mut prom_lad: std::collections::BTreeMap<
            String,
            std::collections::BTreeMap<String, u8>,
        > = std::collections::BTreeMap::new();
        for raw_json in [
            include_str!("../../../../tools/webplatform/chrome/ladders-truth-157.json"),
            include_str!("../../../../tools/webplatform/chrome/ladders-inst-truth-157.json"),
        ] {
            let parsed: serde_json::Value = serde_json::from_str(raw_json).unwrap();
            for (iface, methods) in parsed["sync"].as_object().unwrap() {
                let entry = sync_lad.entry(iface.clone()).or_default();
                for (m, n) in methods.as_object().unwrap() {
                    entry.insert(m.clone(), n.as_u64().unwrap() as u8);
                }
            }
            for (iface, methods) in parsed["promise"].as_object().unwrap() {
                let entry = prom_lad.entry(iface.clone()).or_default();
                for (m, n) in methods.as_object().unwrap() {
                    entry.insert(m.clone(), n.as_u64().unwrap() as u8);
                }
            }
        }
        let mut specs_json: Vec<serde_json::Value> = Vec::new();
        for (iface, methods) in &sync_lad {
            for (method, &min_args) in methods {
                specs_json.push(serde_json::json!([iface, method, min_args, false]));
            }
        }
        for (iface, methods) in &prom_lad {
            for (method, &min_args) in methods {
                specs_json.push(serde_json::json!([iface, method, min_args, true]));
            }
        }
        assert_eq!(
            specs_json.len(),
            270,
            "expected 270 Chrome 157 arity specs from ladders truth files"
        );
        let payload = serde_json::to_string(&specs_json).unwrap();
        let script = format!(
            r#"(() => {{
                const specs = {payload};
                const syncFails = [];
                const shapeFails = [];
                const promiseChecks = [];
                for (const [iface, method, minArgs, isPromise] of specs) {{
                    const obj = iface === 'Window'
                        ? globalThis
                        : iface === 'Location'
                            ? location
                            : globalThis[iface] && globalThis[iface].prototype;
                    if (!obj) {{
                        shapeFails.push(iface + '.' + method + ': missing owner');
                        continue;
                    }}
                    const desc = Object.getOwnPropertyDescriptor(obj, method);
                    if (!desc || typeof desc.value !== 'function') {{
                        shapeFails.push(iface + '.' + method + ': missing own fn');
                        continue;
                    }}
                    const fn = desc.value;
                    if (fn.name !== method) {{
                        shapeFails.push(iface + '.' + method + ': name=' + fn.name);
                    }}
                    if (!(fn instanceof Function) || typeof fn.apply !== 'function') {{
                        shapeFails.push(iface + '.' + method + ': broken Function.prototype');
                    }}
                    if ('prototype' in fn) {{
                        shapeFails.push(iface + '.' + method + ': has own prototype');
                    }}
                    if (Function.prototype.toString.call(fn).indexOf('[native code]') < 0) {{
                        shapeFails.push(iface + '.' + method + ': not native toString');
                    }}
                    // Pre-existing: install_html_insert runs after apply_method_ladders and
                    // replaces these 5 TrustedTypePolicyFactory methods with brand-first handlers.
                    if (iface === 'TrustedTypePolicyFactory' && method !== 'createPolicy') {{
                        continue;
                    }}
                    const plural = minArgs === 1 ? '' : 's';
                    const recv = iface === 'Window'
                        ? globalThis
                        : iface === 'Location'
                            ? location
                            : iface === 'FileReader'
                                ? new FileReader()
                                : {{}};
                    for (let argc = 0; argc < minArgs; argc++) {{
                        const want = "Failed to execute '" + method + "' on '" + iface + "': " + minArgs + " argument" + plural + " required, but only " + argc + " present.";
                        const callArgs = new Array(argc);
                        if (isPromise) {{
                            try {{
                                const p = fn.apply(recv, callArgs);
                                if (!(p instanceof Promise)) {{
                                    syncFails.push(iface + '.' + method + '(' + argc + '): expected Promise');
                                }} else {{
                                    promiseChecks.push(
                                        p.then(
                                            () => iface + '.' + method + '(' + argc + '): resolved instead of rejecting',
                                            (e) => (e && e.name === 'TypeError' && e.message === want)
                                                ? null
                                                : iface + '.' + method + '(' + argc + '): got ' + (e && e.name) + ':' + (e && e.message) + ' want ' + want
                                        )
                                    );
                                }}
                            }} catch (e) {{
                                syncFails.push(iface + '.' + method + '(' + argc + '): threw sync ' + e.name + ':' + e.message);
                            }}
                        }} else {{
                            try {{
                                fn.apply(recv, callArgs);
                                syncFails.push(iface + '.' + method + '(' + argc + '): did not throw');
                            }} catch (e) {{
                                if (!e || e.name !== 'TypeError' || e.message !== want) {{
                                    syncFails.push(iface + '.' + method + '(' + argc + '): got ' + (e && e.name) + ':' + (e && e.message) + ' want ' + want);
                                }}
                            }}
                        }}
                    }}
                }}
                // Verify >8 arg forwarding through cb_method_ladder & cb_ctor_ladder
                let wideOk = true;
                try {{
                    const o = new Origin('https://example.com', 2, 3, 4, 5, 6, 7, 8, 9, 10);
                    wideOk = typeof o.isSameOrigin === 'function';
                }} catch (_) {{
                    wideOk = false;
                }}
                globalThis.__ladderAudit = null;
                Promise.all(promiseChecks).then((res) => {{
                    globalThis.__ladderAudit = {{
                        total: specs.length,
                        shapeFails,
                        syncFails,
                        promiseFails: res.filter(Boolean),
                        wideOk,
                    }};
                }});
            }})()"#
        );
        rt.evaluate(&script).expect("audit script runs");
        let _ = rt.run_event_loop_bounded(200).await;
        let out = rt
            .evaluate("globalThis.__ladderAudit")
            .expect("read audit result");
        assert_eq!(
            out["shapeFails"],
            serde_json::json!([]),
            "shape failures: {}",
            out["shapeFails"]
        );
        assert_eq!(
            out["syncFails"],
            serde_json::json!([]),
            "sync arity failures: {}",
            out["syncFails"]
        );
        assert_eq!(
            out["promiseFails"],
            serde_json::json!([]),
            "promise arity failures: {}",
            out["promiseFails"]
        );
        assert_eq!(out["wideOk"], true, "wide (>8) arg forwarding failed");
    }
}
