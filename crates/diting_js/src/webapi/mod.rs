//! Native Rust WebIDL platform layer (Layer 2 of `docs/WEBIDL-NATIVE-REFACTOR.md`).
//!
//! `tables_gen.rs` is generated directly from Chrome 157 truth + WebIDL by
//! `tools/webplatform/gen/gen_webidl_rust.py` and verified by
//! `tools/webplatform/check_fresh.sh`.

pub mod extras_gen;
pub mod finalize_gen;
pub mod reflect;
pub mod reflect_gen;
pub mod tables_gen;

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
                    out.internalCount = globalThis.__diting_internal_names ? globalThis.__diting_internal_names.size : -1;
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
}
