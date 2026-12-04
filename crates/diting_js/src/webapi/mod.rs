//! Native Rust WebIDL platform layer (Layer 2 of `docs/WEBIDL-NATIVE-REFACTOR.md`).
//!
//! `tables_gen.rs` is generated directly from Chrome 157 truth + WebIDL by
//! `tools/webplatform/gen/gen_webidl_rust.py` and verified by
//! `tools/webplatform/check_fresh.sh`.

pub mod tables_gen;

#[cfg(test)]
mod tests {
    use super::tables_gen::{brand, REGISTRY};
    use diting_runtime::vm::Vm;
    use diting_runtime::webidl::{install_segment, register_segment};

    #[test]
    fn generated_chrome157_tables_install_and_obey_promise_and_brand_contracts() {
        // Use reserved segment 3 so this test never interferes with embedder segment 1.
        const TEST_SEG: u8 = 3;
        register_segment(TEST_SEG, &REGISTRY);

        let mut vm = Vm::new();
        vm.with_isolate(|isolate| {
            v8::scope!(let scope, isolate);
            let ctx = v8::Context::new(scope, Default::default());
            let cs = &mut v8::ContextScope::new(scope, ctx);
            let global = ctx.global(cs);
            install_segment(cs, global, TEST_SEG, &REGISTRY);

            let src = v8::String::new(
                cs,
                r#"(() => {
                    const p1 = PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable();
                    const p2 = ImageDecoder.isTypeSupported('image/png');
                    let clipErr = '';
                    try { Clipboard.prototype.readText.call({}); } catch (e) { clipErr = e.message; }
                    let wakeErr = '';
                    try { WakeLock.prototype.request.call({}); } catch (e) { wakeErr = e.message; }
                    return JSON.stringify({
                        pkcPromise: p1 instanceof Promise,
                        imgPromise: p2 instanceof Promise,
                        clipErr,
                        wakeErr,
                        wakeInheritsEventTarget: Object.getPrototypeOf(WakeLockSentinel.prototype) === EventTarget.prototype,
                        toStr: Function.prototype.toString.call(Clipboard.prototype.readText),
                    });
                })()"#,
            )
            .unwrap();
            let script = v8::Script::compile(cs, src, None).unwrap();
            let res = script.run(cs).unwrap().to_rust_string_lossy(cs);
            let v: serde_json::Value = serde_json::from_str(&res).unwrap();
            assert_eq!(v["pkcPromise"], true);
            assert_eq!(v["imgPromise"], true);
            assert_eq!(v["clipErr"], "Illegal invocation");
            assert_eq!(v["wakeErr"], "Illegal invocation");
            assert_eq!(v["wakeInheritsEventTarget"], true);
            assert_eq!(v["toStr"], "function readText() { [native code] }");
        });

        // Verify Euler-interval invariant: EventTarget covers WakeLockSentinel and ScreenOrientation.
        assert!(brand::EVENTTARGET.0 < brand::WAKELOCKSENTINEL.0);
        assert!(brand::WAKELOCKSENTINEL.1 <= brand::EVENTTARGET.1);
        assert!(brand::SCREENORIENTATION.0 > brand::EVENTTARGET.0);
        assert!(brand::SCREENORIENTATION.1 <= brand::EVENTTARGET.1);
    }
}
