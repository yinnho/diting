//! stealth 指纹/persona/intl/下划线全局卫生/function toString
use super::common::setup_runtime;

/// The hardware persona (screen/dpr/GPU/canvas) is drawn from a seed the
/// host owns: the realm is rebuilt per navigation and __diting_init
/// self-deletes after drawing, so a Page re-pins the same seed via
/// set_fingerprint_seed on every fresh realm — a real machine does not
/// change its screen or GPU between pages of one visit (the identity
/// flipping per page is its own automation tell).
#[test]
fn fingerprint_seed_pins_hardware_identity_across_realms() {
    let probe = "JSON.stringify([screen.width, screen.height, devicePixelRatio, \
                     navigator.hardwareConcurrency])";
    let id_a = {
        let mut a = setup_runtime("<html><body></body></html>");
        a.set_fingerprint_seed(0x5EED_0001);
        a.evaluate(probe).unwrap()
    };
    let id_b = {
        let mut b = setup_runtime("<html><body></body></html>");
        b.set_fingerprint_seed(0x5EED_0001);
        let v = b.evaluate(probe).unwrap();
        assert_eq!(
            b.evaluate("_fpSeed").unwrap(),
            serde_json::json!(0x5EED_0001u64 as f64),
            "the pinned seed lands verbatim and drives the persona draws"
        );
        v
    };
    assert_eq!(
        id_a, id_b,
        "same seed must reproduce the same machine persona in a fresh realm"
    );
}

/// obscura#734 lineage: Intl's default locale must follow the configured
/// language source, not the process locale. Two layers keep them agreed:
/// set_language pins ICU's default (fresh isolates), and bootstrap.js
/// binds undefined locale args to `__diting_lang` per call (V8 caches the
/// resolved default per-isolate after first Intl use, so a re-pin alone
/// can't refresh an existing isolate). A three-way (Intl / navigator /
/// Accept-Language) mismatch is a hard headless tell.
#[test]
fn set_language_keeps_intl_and_navigator_locale_agreed() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_language("zh-CN,zh;q=0.9,en;q=0.8");
    let locale = rt
        .evaluate("Intl.DateTimeFormat().resolvedOptions().locale")
        .unwrap();
    assert_eq!(
        locale,
        serde_json::json!("zh-CN"),
        "Intl follows the configured language"
    );
    let nav = rt.evaluate("navigator.language").unwrap();
    assert_eq!(
        nav,
        serde_json::json!("zh-CN"),
        "navigator.language agrees with Intl"
    );
    let num = rt
        .evaluate("Intl.NumberFormat().resolvedOptions().locale")
        .unwrap();
    assert_eq!(
        num,
        serde_json::json!("zh-CN"),
        "generic Intl wrappers bind too"
    );
    // And back the other way on the SAME isolate: the bootstrap binding
    // reads `__diting_lang` per call, so this flips even though V8 has
    // already cached an ICU default for the isolate.
    rt.set_language("en-US,en;q=0.9");
    let locale = rt
        .evaluate("Intl.DateTimeFormat().resolvedOptions().locale")
        .unwrap();
    assert_eq!(locale, serde_json::json!("en-US"));
    let nav = rt.evaluate("navigator.language").unwrap();
    assert_eq!(nav, serde_json::json!("en-US"));
}

/// obscura#777 class: the CDP acceptLanguage override seeds the persona
/// on a LIVE isolate (set_navigator_language), which must move navigator
/// and Intl's undefined-locale binding while leaving the process-global
/// ICU pin alone — set_default_locale is not per-isolate, so re-pinning
/// mid-session would contaminate sibling isolates (obscura #778 hazard).
#[test]
fn set_navigator_language_moves_persona_without_repinning_icu() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_language("zh-CN,zh;q=0.9,en;q=0.8");
    assert_eq!(
        rt.evaluate("navigator.language").unwrap(),
        serde_json::json!("zh-CN")
    );
    // Mid-session persona move via the CDP acceptLanguage path.
    rt.set_navigator_language("fr-FR,fr;q=0.9");
    assert_eq!(
        rt.evaluate("navigator.language").unwrap(),
        serde_json::json!("fr-FR")
    );
    assert_eq!(
        rt.evaluate("navigator.languages.join('|')").unwrap(),
        serde_json::json!("fr-FR|fr")
    );
    // Intl follows through the bootstrap binding (reads __diting_lang per
    // call), so the persona stays coherent — same contract as set_language
    // minus the process-global ICU re-pin.
    let locale = rt
        .evaluate("Intl.DateTimeFormat().resolvedOptions().locale")
        .unwrap();
    assert_eq!(locale, serde_json::json!("fr-FR"));
}

/// Chrome 158 measured: `Emulation.setLocaleOverride` and
/// `setUserAgentOverride.acceptLanguage` are two faces. The locale pin
/// moves Intl's default locale and nothing else; acceptLanguage moves
/// navigator.language(s) and nothing else. Neither outranks the other —
/// the bootstrap used to read the pin inside `__ditingLangList`, so one
/// setLocaleOverride call moved navigator.language and shadowed every
/// acceptLanguage sent after it.
#[test]
fn locale_pin_and_accept_language_are_two_faces() {
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_language("zh-CN,zh;q=0.9,en;q=0.8");
    assert_eq!(
        rt.evaluate("'ö'.localeCompare('p')").unwrap(),
        serde_json::json!(-1.0),
        "zh-CN sorts ö with o, before p"
    );
    rt.set_locale(Some("de-DE"));
    // The pin moves Intl's default locale: the constructors, and the
    // natives that resolve one behind the caller's back (they build their
    // formatter from the intrinsic Intl constructors, not the proxied
    // globals — so the bootstrap hands them the resolved locale).
    for (expression, expected) in [
        ("Intl.DateTimeFormat().resolvedOptions().locale", "de-DE"),
        ("(1234.5).toLocaleString()", "1.234,5"),
        ("(1234.5).toLocaleString([])", "1.234,5"),
        ("(1234567n).toLocaleString()", "1.234.567"),
        (
            "new Date(0).toLocaleDateString(undefined, { timeZone: 'UTC' })",
            "1.1.1970",
        ),
    ] {
        assert_eq!(
            rt.evaluate(expression).unwrap(),
            serde_json::json!(expected),
            "{expression}"
        );
    }
    // Collation follows the pin: Swedish sorts ö after z.
    rt.set_locale(Some("sv-SE"));
    assert_eq!(
        rt.evaluate("'ö'.localeCompare('p')").unwrap(),
        serde_json::json!(1.0),
        "collation follows the pin: Swedish sorts ö after z"
    );
    // …while navigator.language stays with the language, as in Chrome.
    rt.set_locale(Some("de-DE"));
    assert_eq!(
        rt.evaluate("navigator.language").unwrap(),
        serde_json::json!("zh-CN")
    );
    // An explicit locale is the caller's; the pin never overrides it.
    for (expression, expected) in [
        ("(1234.5).toLocaleString('en-US')", "1,234.5"),
        (
            "new Date(0).toLocaleDateString('ja-JP', { timeZone: 'UTC' })",
            "1970/1/1",
        ),
    ] {
        assert_eq!(
            rt.evaluate(expression).unwrap(),
            serde_json::json!(expected),
            "{expression}"
        );
    }
    rt.set_navigator_language("ja-JP");
    assert_eq!(
        rt.evaluate("navigator.languages.join('|')").unwrap(),
        serde_json::json!("ja-JP|ja")
    );
    assert_eq!(
        rt.evaluate("Intl.DateTimeFormat().resolvedOptions().locale")
            .unwrap(),
        serde_json::json!("de-DE"),
        "a later acceptLanguage does not unseat a standing locale pin"
    );
    // Pin cleared: Intl derives from the language again — live, on an
    // isolate whose ICU default was cached as zh-CN at the first Intl use.
    rt.set_locale(None);
    rt.set_navigator_language("de-DE");
    assert_eq!(
        rt.evaluate("Intl.DateTimeFormat().resolvedOptions().locale")
            .unwrap(),
        serde_json::json!("de-DE")
    );
    assert_eq!(
        rt.evaluate("(1234.5).toLocaleString()").unwrap(),
        serde_json::json!("1.234,5"),
        "a live acceptLanguage move reaches the natives too"
    );
}

/// Issue #30: engine-internal `_`-prefixed state must be invisible to
/// enumerability. Chrome keeps DOM state in native slots —
/// `Object.keys(div)` is `[]` there — and `for..in` walkers like zone.js's
/// patchClass see only the interface operations. Our JS-implemented DOM
/// stores internals as own props; they used to enumerate on every
/// element, observer, and prototype (a one-line engine tell).
#[cfg(feature = "screenshot")]
#[test]
fn internal_underscore_state_is_not_enumerable() {
    let mut rt = setup_runtime(
        "<html><body><div id='d' class='x'>t</div><a id='l' rel='nofollow'>l</a></body></html>",
    );
    let out = rt
        .evaluate(
            r#"
            var el = document.getElementById('d');
            el.classList.add('y');                 // lazy _classList
            var link = document.getElementById('l');
            void link.relList;                     // lazy _relList
            var mo = new MutationObserver(function(){});
            var ro = new ResizeObserver(function(){});
            var io = new IntersectionObserver(function(){});
            var forIn = [];
            for (var k in mo) forIn.push(k);       // zone.js patchClass walk
            return JSON.stringify([
                Object.keys(el),
                Object.keys(document.body),
                Object.keys(document.documentElement),
                Object.keys(mo), Object.keys(ro), Object.keys(io),
                Object.keys(new FileReader())
                    .filter(function(k){ return k[0] === '_'; }),
                Object.keys(new URL('http://x.test/a?b=c')),
                Object.keys(new Headers()),
                Object.keys(new URLSearchParams('a=b')),
                Object.keys(MutationObserver.prototype),
                Object.keys(ResizeObserver.prototype),
                Object.keys(IntersectionObserver.prototype),
                Object.keys(FileReader.prototype).filter(function(k){ return k[0] === '_'; }),
                forIn,
            ]);
        "#,
        )
        .unwrap();
    let faces: Vec<Vec<String>> = serde_json::from_str(out.as_str().unwrap()).unwrap();
    // All instance faces (0-9) hold no own ENUMERABLE props: that is the
    // Chrome face — for-in walkers (zone.js patchClass, Object.keys
    // fingerprints) see nothing. Chrome's `[]` comes from native slots;
    // our `_` internals still exist as non-enumerable own props (v1
    // boundary, issue #30), which only getOwnPropertyNames reveals.
    for (i, face) in faces.iter().take(10).enumerate() {
        assert!(face.is_empty(), "face {i} leaked internals: {face:?}");
    }
    // Prototypes expose the public operations only — no `_notify`,
    // `_fireFor`, `_read`, `_fire`, `_pull`, `_push`.
    for (i, face) in faces.iter().enumerate().skip(10).take(4) {
        let bad: Vec<&String> = face.iter().filter(|k| k.starts_with('_')).collect();
        assert!(
            bad.is_empty(),
            "prototype face {i} leaked internals: {bad:?}"
        );
    }
    // The zone.js walk still finds the interface operations (that's the
    // #27 face — ops must stay enumerable) and nothing else. Order is
    // Chrome's own-key truth (shape-audit-truth-157; re-probed on 156):
    // Blink installs the legacy observer ops disconnect-first, not the
    // IDL source order.
    assert_eq!(
        faces[14],
        vec!["disconnect", "observe", "takeRecords"],
        "for-in over a MutationObserver must see exactly the operations"
    );
}

/// Issue #31: public interface members must live on the PROTOTYPE as
/// enumerable accessor pairs — instances carry nothing. In Chrome
/// `Object.keys(new WebSocket(...))` is `[]` and
/// `Object.keys(WebSocket.prototype)` holds the 16 interface members
/// (attributes + four state constants + the two operations);
/// our shims used to put publics (url, readyState, onopen, ...) on the
/// instance as plain data props, so both faces fingerprinted wrong.
/// The constructors keep their `this.x = ...` writes — those now route
/// through the prototype setters into hidden `_x` fields.
#[cfg(feature = "screenshot")]
#[test]
fn public_members_live_on_the_prototype() {
    let mut rt = setup_runtime("<html><body><div id='t'>x</div></body></html>");
    let out = rt
        .evaluate(
            r#"
            var ws = new WebSocket('ws://127.0.0.1:1/unreachable');
            var rs = new ReadableStream({ start: function(c){ c.enqueue('a'); } });
            var wst = new WritableStream();
            var rLock = [];
            rLock.push(rs.locked);
            var rd = rs.getReader(); rLock.push(rs.locked);
            rd.releaseLock(); rLock.push(rs.locked);
            var wLock = [];
            wLock.push(wst.locked);
            var wr = wst.getWriter(); wLock.push(wst.locked);
            wr.releaseLock(); wLock.push(wst.locked);
            var fired = 0;
            ws.addEventListener('error', function(){ fired++; });
            // Chrome's dispatchEvent validates parameter 1 (plain objects
            // throw "parameter 1 is not of type 'Event'"); a synthetic
            // Event is the Chrome-legal way to fire the listener.
            ws.dispatchEvent(new Event('error'));
            return JSON.stringify({
                inst: [
                    Object.keys(new FileReader()),
                    Object.keys(ws),
                    Object.keys(new EventSource('/x')),
                    Object.keys(new BroadcastChannel('t')),
                    Object.keys(new ReadableStream()),
                    Object.keys(wst),
                ],
                wsProto: Object.keys(WebSocket.prototype),
                rLock: rLock, wLock: wLock,
                wsWrite: (function(){ ws.readyState = 3; return ws.readyState; })(),
                fired: fired,
                desc: (function(){
                    var d = Object.getOwnPropertyDescriptor(
                        WebSocket.prototype, 'readyState');
                    // [hasGet, hasSet, enumerable] — Chrome pins a readonly
                    // IDL attribute as a getter-only enumerable pair, and
                    // assignment is silently ignored (wsWrite stays 0).
                    return [!!(d && d.get), !!(d && d.set), !!d && d.enumerable];
                })(),
            });
        "#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(out.as_str().unwrap()).unwrap();
    // All six instance faces are empty — the Chrome face.
    for (i, face) in v["inst"].as_array().unwrap().iter().enumerate() {
        assert_eq!(
            face,
            &serde_json::json!([]),
            "instance face {i} must be [] (publics belong on the prototype)"
        );
    }
    // WebSocket.prototype carries exactly Chrome's 16 members (probed:
    // attributes in IDL order, the four state constants, then the two
    // operations; the EventTarget trio lives on EventTarget.prototype).
    assert_eq!(
        v["wsProto"],
        serde_json::json!([
            "url",
            "readyState",
            "bufferedAmount",
            "onopen",
            "onerror",
            "onclose",
            "extensions",
            "protocol",
            "onmessage",
            "binaryType",
            "CONNECTING",
            "OPEN",
            "CLOSING",
            "CLOSED",
            "close",
            "send",
        ]),
        "WebSocket.prototype member set must match Chrome"
    );
    // Lock semantics survive the prototype-getter conversion.
    assert_eq!(v["rLock"], serde_json::json!([false, true, false]));
    assert_eq!(v["wLock"], serde_json::json!([false, true, false]));
    // readyState is readonly (Chrome): the public write is ignored.
    assert_eq!(v["wsWrite"], serde_json::json!(0));
    // Prototype listener methods actually fire.
    assert_eq!(v["fired"], serde_json::json!(1));
    // Getter-only enumerable accessor pair on the prototype (Chrome).
    assert_eq!(v["desc"], serde_json::json!([true, false, true]));
}

/// obscura#734 follow-up: replacing a native Intl constructor with a
/// plain JS function is itself a fingerprint — Function.prototype.toString
/// stops returning [native code], name/length drift, and
/// prototype.constructor stops closing on Intl.X. The wrappers are
/// proxies with only a construct trap, plus a toString disguise for the
/// one gap V8's proxy source-text resolution leaves (the anonymous
/// "function () { [native code] }" form, without the name).
#[test]
fn intl_wrappers_render_native_identity() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let native_str = rt
        .evaluate(
            "(function(){\
                 \nreturn [Function.prototype.toString.call(Intl.NumberFormat),\
                 \nString(Intl.DateTimeFormat),\
                 \nFunction.prototype.toString.call(Intl.DateTimeFormat.prototype.resolvedOptions)]\
                 \n.join('|')})()",
        )
        .unwrap();
    let s = native_str.as_str().unwrap();
    for part in s.split('|') {
        assert!(
            part.contains("[native code]"),
            "expected native code form, got: {}",
            part
        );
    }
    assert!(
        s.contains("NumberFormat"),
        "toString should carry the constructor name"
    );
    assert!(
        s.contains("resolvedOptions"),
        "resolvedOptions toString should carry its name"
    );
    assert!(!s.contains("Wrapped"), "wrapper function name leaked");

    let ident = rt
        .evaluate(
            "[Intl.NumberFormat.name, Intl.DateTimeFormat.name,\
                 \nIntl.NumberFormat.length, Intl.DateTimeFormat.length,\
                 \nIntl.NumberFormat.prototype.constructor === Intl.NumberFormat,\
                 \nIntl.DateTimeFormat.prototype.constructor === Intl.DateTimeFormat,\
                 \n(new Intl.NumberFormat()) instanceof Intl.NumberFormat].join('|')",
        )
        .unwrap();
    assert_eq!(
        ident,
        serde_json::json!("NumberFormat|DateTimeFormat|0|0|true|true|true"),
        "name/length/constructor identity must match stock"
    );

    // The toString disguise must not eat real source: plain functions
    // still render their own text, and the disguise itself renders
    // native (spec resolves a callable proxy's source from its target).
    let passthrough = rt
            .evaluate(
                "(function(){var f=function foo(a){return a+1};\
                 \nreturn [f.toString().indexOf('return a+1')>=0,\
                 \nFunction.prototype.toString.toString().indexOf('[native code]')>=0].join('|')})()",
            )
            .unwrap();
    assert_eq!(passthrough, serde_json::json!("true|true"));
}

/// obscura#734 (WorkOS differ follow-up): previously the JS proxy trap
/// inserted an extra `Object.construct` frame into error stacks that stock
/// Chrome does not have (only relabelable in JS to `NumberFormat.construct`).
/// With the Phase D1m-2 native Rust callback traps in `intl_date_d1m.rs`,
/// V8 elides the proxy trap frame completely so the stack matches real Chrome:
/// `at new NumberFormat (<anonymous>)` with no `.construct` frame at all.
#[test]
fn intl_wrapper_trap_frames_carry_the_wrapped_name() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let stack = rt
        .evaluate(
            "(function(){\
                 \ntry { new Intl.NumberFormat('en-US', {localeMatcher: 'bogus'}); }\
                 \ncatch (e) { return e.stack; }\
                 \nreturn 'no-throw';\
                 \n})()",
        )
        .unwrap();
    let s = stack.as_str().expect("stack string");
    assert!(
        s.contains("at new NumberFormat"),
        "stack should attribute the throw to `new NumberFormat`, got:\n{}",
        s
    );
    assert!(
        !s.contains(".construct"),
        "native proxy trap must not leak any JS `.construct` trap frame, stack:\n{}",
        s
    );
}

#[test]
fn test_stealth_fingerprint_apis_pluginarray_and_webgl() {
    // authk.smithery.ai (WorkOS+Cloudflare) crashed after hydration:
    // `ReferenceError: PluginArray is not defined` (bot-detector references
    // the constructor) and `e.uniform2f is not a function` (missing WebGL
    // methods). These must exist and behave like real browsers.
    let mut rt = setup_runtime("<html><body><canvas id='c'></canvas></body></html>");
    let res = rt.evaluate(r#"
            const out = {};
            out.pluginArrayDefined = typeof PluginArray !== 'undefined';
            out.pluginsIsInstance = navigator.plugins instanceof PluginArray;
            out.pluginsLength = navigator.plugins.length;
            out.pluginsIdentity = navigator.plugins === navigator.plugins;
            out.mimeIdentity = navigator.mimeTypes === navigator.mimeTypes;
            out.pluginLength = navigator.plugins[0] && navigator.plugins[0].length;
            out.mimeIsInstance = navigator.mimeTypes instanceof MimeTypeArray;
            // (#125) Chrome's PDF persona is a linked graph, verified against
            // a real headless Chrome 145 dump: each plugin carries both mime
            // types as members (length 2), item()/namedItem() resolve them,
            // every mime's enabledPlugin IS navigator.plugins[0] by identity,
            // and the member MimeType objects are the SAME instances
            // navigator.mimeTypes exposes.
            out.p00 = navigator.plugins[0][0] && navigator.plugins[0][0].type;
            out.p01 = navigator.plugins[0][1] && navigator.plugins[0][1].type;
            out.p4len = navigator.plugins[4] && navigator.plugins[4].length;
            out.pItem = navigator.plugins[0].item(0) && navigator.plugins[0].item(0).type;
            out.pNamed = navigator.plugins[0].namedItem("text/pdf") && navigator.plugins[0].namedItem("text/pdf").type;
            out.mt0Owner = navigator.mimeTypes[0].enabledPlugin && navigator.mimeTypes[0].enabledPlugin.name;
            out.mt1Owner = navigator.mimeTypes[1] && navigator.mimeTypes[1].enabledPlugin && navigator.mimeTypes[1].enabledPlugin.name;
            out.mt0OwnerIsP0 = navigator.mimeTypes[0].enabledPlugin === navigator.plugins[0];
            out.p00IsMt0 = navigator.plugins[0][0] === navigator.mimeTypes[0];
            out.p0keys = Object.keys(navigator.plugins[0]);
            const c = document.getElementById('c');
            const gl = c.getContext('webgl');
            out.gl = !!gl;
            out.glIdentity = c.getContext('webgl') === gl;
            out.glInstanceof = gl instanceof WebGLRenderingContext;
            out.gl2Instanceof = document.createElement('canvas').getContext('webgl2') instanceof WebGL2RenderingContext;
            out.glNotThenable = gl.then === undefined;
            out.glSymbolUndefined = gl[Symbol.iterator] === undefined;
            out.uniform2f = typeof gl.uniform2f === 'function';
            out.getContextAttributes = typeof gl.getContextAttributes === 'function' && !!gl.getContextAttributes();
            out.getError = gl.getError() === 0;
            out.unknownMethod = (function(){ try { return typeof gl.someUnknownMethod === 'undefined' && (function(){ try { gl.someUnknownMethod(1,2); return false; } catch(e) { return e instanceof TypeError; } })(); } catch(e) { return 'threw:' + e.message; } })();
            return JSON.stringify(out);
        "#).unwrap();
    let v = serde_json::from_str::<serde_json::Value>(res.as_str().unwrap()).unwrap();
    assert_eq!(
        v["pluginArrayDefined"], true,
        "PluginArray global must exist"
    );
    assert_eq!(
        v["pluginsIsInstance"], true,
        "navigator.plugins must be a PluginArray"
    );
    assert_eq!(v["pluginsLength"].as_i64().unwrap(), 5);
    assert_eq!(
        v["pluginsIdentity"], true,
        "plugins must be a cached singleton (identity is fingerprintable)"
    );
    assert_eq!(
        v["mimeIdentity"], true,
        "mimeTypes must be a cached singleton"
    );
    assert_eq!(
        v["pluginLength"].as_i64().unwrap(),
        2,
        "Chrome PDF plugins carry both mime types"
    );
    assert_eq!(v["mimeIsInstance"], true);
    assert_eq!(
        v["p00"], "application/pdf",
        "plugins[0][0] must expose the member MimeType"
    );
    assert_eq!(
        v["p01"], "text/pdf",
        "plugins[0][1] must expose the second member MimeType"
    );
    assert_eq!(
        v["p4len"].as_i64().unwrap(),
        2,
        "every PDF plugin carries both members"
    );
    assert_eq!(
        v["pItem"], "application/pdf",
        "Plugin.item(0) must resolve the member"
    );
    assert_eq!(
        v["pNamed"], "text/pdf",
        "Plugin.namedItem must resolve by mime type"
    );
    assert_eq!(
        v["mt0Owner"], "PDF Viewer",
        "mimeTypes[0].enabledPlugin must name the owning plugin"
    );
    assert_eq!(
        v["mt1Owner"], "PDF Viewer",
        "text/pdf is also owned by the first plugin"
    );
    assert_eq!(
        v["mt0OwnerIsP0"], true,
        "enabledPlugin must be navigator.plugins[0] by identity"
    );
    assert_eq!(
        v["p00IsMt0"], true,
        "plugin members and navigator.mimeTypes share MimeType instances"
    );
    assert_eq!(
        v["p0keys"],
        serde_json::json!(["0", "1"]),
        "Object.keys(plugin) shows member indices only (Chrome puts name/length on the prototype)"
    );
    assert_eq!(v["gl"], true);
    assert_eq!(
        v["glIdentity"], true,
        "getContext must return the same context on repeat calls"
    );
    assert_eq!(
        v["glInstanceof"], true,
        "gl must be instanceof WebGLRenderingContext"
    );
    assert_eq!(
        v["gl2Instanceof"], true,
        "webgl2 context must be instanceof WebGL2RenderingContext"
    );
    assert_eq!(
        v["glNotThenable"], true,
        "gl.then must stay undefined or the context becomes thenable"
    );
    assert_eq!(
        v["glSymbolUndefined"], true,
        "symbol props must not hit the numNoop fallback"
    );
    assert_eq!(v["uniform2f"], true, "uniform2f must exist");
    assert_eq!(v["getContextAttributes"], true);
    assert_eq!(v["getError"], true);
    assert_eq!(
        v["unknownMethod"], true,
        "(刀69) a name Chrome lacks is undefined and calling it is a TypeError — the number-ish Proxy fallback is gone"
    );
}

#[test]
fn test_stealth_webgl_chrome_truth_interface_shape() {
    // (P8 #300015) The WebGL interface must match Chrome at the reflection
    // level: the INSTANCE carries zero own properties, the PROTOTYPE carries
    // the constant table plus methods plus 6 accessors, constants are
    // enumerable/non-writable/non-configurable, and extension objects keep
    // their constants on the carrier prototype. The old shape leaked ~80 own
    // props on the instance and a 29-entry constant table — a counting
    // detector's one-liner. Chrome 155 added makeXRCompatible. Chrome 157
    // added texElementSubImage2D, which is why the counts sit one above the
    // 155 pin (444 / 793 own names).
    let mut rt = setup_runtime(
        "<html><body><canvas id='c' width='320' height='200'></canvas></body></html>",
    );
    let res = rt.evaluate(r#"
            const out = {};
            const c = document.getElementById('c');
            const gl = c.getContext('webgl');
            const gl2 = document.createElement('canvas').getContext('webgl2');
            const P1 = WebGLRenderingContext.prototype;
            const P2 = WebGL2RenderingContext.prototype;
            out.instKeys1 = Object.keys(gl).length;
            out.instKeys2 = Object.keys(gl2).length;
            out.instNames1 = Object.getOwnPropertyNames(gl).length;
            out.protoNames1 = Object.getOwnPropertyNames(P1).length;
            out.protoNames2 = Object.getOwnPropertyNames(P2).length;
            out.protoKeys1 = Object.keys(P1).length;
            out.protoKeys2 = Object.keys(P2).length;
            const d = Object.getOwnPropertyDescriptor(P1, 'VERTEX_SHADER');
            out.constDesc = [d.value, d.writable, d.enumerable, d.configurable];
            const md = Object.getOwnPropertyDescriptor(P1, 'getParameter');
            out.methodDesc = [md.writable, md.enumerable, md.configurable, typeof md.get];
            out.ctorEnum = Object.getOwnPropertyDescriptor(P1, 'constructor').enumerable;
            out.acc = Object.getOwnPropertyDescriptor(P1, 'canvas');
            out.accIsGetter = typeof out.acc.get === 'function' && out.acc.set === undefined && !('value' in out.acc);
            out.canvasIsC = gl.canvas === c;
            out.dbw = gl.drawingBufferWidth;
            out.dbh = gl.drawingBufferHeight;
            out.dbcs = gl.drawingBufferColorSpace;
            out.ucs = gl.unpackColorSpace;
            out.dbf = gl.drawingBufferFormat;
            out.dbf2 = gl2.drawingBufferFormat;
            const ext = gl.getExtension('WEBGL_debug_renderer_info');
            out.extKeys = Object.keys(ext).length;
            out.extNames = Object.getOwnPropertyNames(ext).length;
            out.extConstIn = 'UNMASKED_VENDOR_WEBGL' in ext;
            out.extConstVal = ext.UNMASKED_VENDOR_WEBGL;
            out.extCtorName = ext.constructor && ext.constructor.name;
            out.extProtoProtoObject = Object.getPrototypeOf(Object.getPrototypeOf(ext)) === Object.prototype;
            const lose = gl.getExtension('WEBGL_lose_context');
            out.loseMethods = typeof lose.loseContext === 'function' && typeof lose.restoreContext === 'function';
            out.loseOwn = Object.keys(lose).length;
            out.gl2Methods = typeof gl2.createVertexArray === 'function' && typeof gl2.transformFeedbackVaryings === 'function';
            out.gl2Const = gl2.TEXTURE_BINDING_3D === 32874 && gl2.MAX_ELEMENT_INDEX === 36203;
            out.memPow2 = [8, 16, 32].includes(navigator.deviceMemory);
            out.memGt8Possible = navigator.deviceMemory >= 8;
            return JSON.stringify(out);
        "#).unwrap();
    let v = serde_json::from_str::<serde_json::Value>(res.as_str().unwrap()).unwrap();
    assert_eq!(
        v["instKeys1"], 0,
        "GL1 instance must carry ZERO own enumerable props (Chrome: [])"
    );
    assert_eq!(
        v["instKeys2"], 0,
        "GL2 instance must carry ZERO own enumerable props"
    );
    assert_eq!(
        v["instNames1"], 0,
        "GL1 instance must carry ZERO own props of any kind (only hidden _canvas)"
    );
    assert_eq!(
        v["protoNames1"].as_i64().unwrap(),
        444,
        "GL1 prototype own-name count must be 444 (298 consts + 138 methods + 6 accessors + makeXRCompatible + texElementSubImage2D)"
    );
    assert_eq!(
        v["protoNames2"].as_i64().unwrap(),
        793,
        "GL2 prototype own-name count must be 793 (559 + 226 + 6 + makeXRCompatible + texElementSubImage2D)"
    );
    assert_eq!(
        v["protoKeys1"].as_i64().unwrap(),
        443,
        "GL1 enumerable proto keys = 443 (constructor is non-enumerable)"
    );
    assert_eq!(
        v["protoKeys2"].as_i64().unwrap(),
        792,
        "GL2 enumerable proto keys = 792"
    );
    assert_eq!(
        v["constDesc"],
        serde_json::json!([35633, false, true, false]),
        "constants: value-carrying, enumerable, NON-writable, NON-configurable"
    );
    assert_eq!(
        v["methodDesc"],
        serde_json::json!([true, true, true, "undefined"]),
        "methods: writable+enumerable+configurable, not accessors"
    );
    assert_eq!(
        v["ctorEnum"], false,
        "constructor stays non-enumerable (the class default)"
    );
    assert_eq!(
        v["accIsGetter"], true,
        "canvas must be a getter-only accessor (no value, no set)"
    );
    assert_eq!(v["acc"]["enumerable"], true);
    assert_eq!(v["acc"]["configurable"], true);
    assert_eq!(
        v["canvasIsC"], true,
        "gl.canvas must be the creating canvas by identity"
    );
    assert_eq!(
        v["dbw"].as_i64().unwrap(),
        320,
        "drawingBufferWidth tracks the canvas width"
    );
    assert_eq!(
        v["dbh"].as_i64().unwrap(),
        200,
        "drawingBufferHeight tracks the canvas height"
    );
    assert_eq!(v["dbcs"], "srgb");
    assert_eq!(v["ucs"], "srgb");
    assert_eq!(
        v["dbf"].as_i64().unwrap(),
        32856,
        "drawingBufferFormat is the GLenum GL_RGBA8 (0x8058)"
    );
    assert_eq!(v["dbf2"].as_i64().unwrap(), 32856);
    assert_eq!(
        v["extKeys"], 0,
        "extension objects carry ZERO own enumerable props"
    );
    assert_eq!(
        v["extNames"], 0,
        "extension objects carry ZERO own props, period"
    );
    assert_eq!(
        v["extConstIn"], true,
        "the ext constant resolves through the carrier prototype"
    );
    assert_eq!(v["extConstVal"].as_i64().unwrap(), 0x9245);
    assert_eq!(
        v["extCtorName"], "Object",
        "Chrome ext objects report constructor name \"Object\""
    );
    assert_eq!(
        v["extProtoProtoObject"], true,
        "carrier chain ends at Object.prototype"
    );
    assert_eq!(
        v["loseMethods"], true,
        "WEBGL_lose_context carries loseContext/restoreContext"
    );
    assert_eq!(v["loseOwn"], 0);
    assert_eq!(
        v["gl2Methods"], true,
        "GL2-only methods must exist (createVertexArray, transformFeedbackVaryings)"
    );
    assert_eq!(
        v["gl2Const"], true,
        "GL2-only constants must resolve (TEXTURE_BINDING_3D)"
    );
    assert_eq!(
        v["memPow2"], true,
        "deviceMemory must be a power-of-two GiB value from the persona table"
    );
    assert_eq!(
        v["memGt8Possible"], true,
        "Chrome 155 dropped the 8 GiB cap — persona mem can exceed 8"
    );
}

#[test]
fn test_issue_78_jsvmp_env_scan_face() {
    // The XHS jsvmp environment scan reads these four faces directly; all
    // must match Chrome (issue #78): listener registries invisible
    // (WeakMap storage — a Symbol key would still be enumerable),
    // webdriver defined-and-false, sub-ms floats from a 100µs-quantized
    // clock, and interface toStringTags on navigator/window.
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
        .evaluate(
            r#"
            document.addEventListener('x', function () {});
            navigator.connection.addEventListener('change', function () {});
            const xhr = new XMLHttpRequest();
            xhr.addEventListener('load', function () {});
            const fr = new FileReader();
            fr.addEventListener('load', function () {});
            // A ~3ms busy-wait window spans >=30 100µs ticks, so a sub-ms
            // fraction must show up. Sampling a fixed count instead can land
            // every read on one integral tick and flake ~10% of runs.
            const start = performance.now();
            let sawFraction = false, guard = 0;
            while (performance.now() - start < 3 && guard < 2000000) {
                if (performance.now() % 1 !== 0) { sawFraction = true; break; }
                guard++;
            }
            const to = performance.timeOrigin;
            const ns = performance.timing.navigationStart;
            const originSane = to >= ns && to < ns + 1;
            return [
                typeof document._listeners,
                typeof navigator.connection._listeners,
                typeof xhr._listeners,
                typeof fr._listeners,
                typeof navigator.webdriver,
                Object.prototype.toString.call(navigator),
                Object.prototype.toString.call(window),
                sawFraction,
                originSane,
                Number.isInteger(ns),
            ];
        "#,
        )
        .unwrap();
    assert_eq!(
        result,
        serde_json::json!([
            "undefined",
            "undefined",
            "undefined",
            "undefined",
            "boolean",
            "[object Navigator]",
            "[object Window]",
            true,
            true,
            true,
        ])
    );
}

/// Upstream 846ed7d: the Function.prototype.toString override must have a
/// native function's shape — name, length, non-constructible, no own
/// `prototype` property.
#[test]
fn function_to_string_has_native_function_shape() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let v = rt
            .evaluate(
                r#"(() => {
                    const fn = Function.prototype.toString;
                    let constructible = true;
                    try { Reflect.construct(function () {}, [], fn); } catch (e) { constructible = false; }
                    return [fn.toString(), fn.name, fn.length,
                            Object.prototype.hasOwnProperty.call(fn, "prototype"),
                            constructible].join("|");
                })()"#,
            )
            .unwrap();
    assert_eq!(
        v,
        serde_json::json!("function toString() { [native code] }|toString|0|false|false")
    );
}

/// Upstream 4c33f6d (tamperedFunctions): JS-backed builtins — constructors,
/// prototype methods, and accessors — must all report [native code].
#[test]
fn builtin_members_report_native_code() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let v = rt
            .evaluate(
                r#"(() => {
                    const nodeTypeGet = Object.getOwnPropertyDescriptor(Node.prototype, "nodeType").get;
                    return [String(Element), String(Node),
                            String(Element.prototype.getAttribute),
                            String(nodeTypeGet)].join("|");
                })()"#,
            )
            .unwrap();
    assert_eq!(
        v,
        serde_json::json!(
            "function Element() { [native code] }|function Node() { [native code] }|function getAttribute() { [native code] }|function get nodeType() { [native code] }"
        )
    );
}

/// Upstream 4c33f6d (unusualWindowProperties): internal globals must not
/// surface through any reflection API on the global object.
/// Engine helpers (`_wrap`, `__diting*`, …) stay hidden; page-installed
/// single-underscore names are covered by
/// `page_underscore_globals_remain_visible_to_gopn` (Chrome face).
#[test]
fn internal_globals_are_hidden_from_all_reflection_apis() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let v = rt
            .evaluate(
                r#"(() => {
                    const bad = (a) => a.filter(n => typeof n === "string" &&
                        (n[0] === "_" || n.includes("obscura") || n.includes("Obscura") || n.includes("diting") || n.includes("Diting"))).length;
                    const descs = Object.getOwnPropertyDescriptors(window);
                    return [bad(Object.getOwnPropertyNames(window)),
                            bad(Reflect.ownKeys(window)),
                            bad(Object.keys(window)),
                            bad(Object.keys(descs))].join("|");
                })()"#,
            )
            .unwrap();
    assert_eq!(v, serde_json::json!("0|0|0|0"));
}

/// Chrome exposes page-installed single-underscore window props (xhs
/// `_webmsxyw`) via getOwnPropertyNames; double-underscore bookkeeping
/// and engine hide-list names stay filtered. Blanket `startsWith('_')`
/// used to hide `_webmsxyw` and skew the winKeys face ark's 300015
/// probes hash.
#[test]
fn page_underscore_globals_remain_visible_to_gopn() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let v = rt
            .evaluate(
                r#"(() => {
                    window._webmsxyw = function xy() { return 1; };
                    window.__shouldStayHidden = 1;
                    const names = Object.getOwnPropertyNames(window);
                    const ownKeys = Reflect.ownKeys(window);
                    const descs = Object.getOwnPropertyDescriptors(window);
                    return [
                      names.includes('_webmsxyw'),
                      ownKeys.includes('_webmsxyw'),
                      Object.prototype.hasOwnProperty.call(descs, '_webmsxyw'),
                      names.includes('__shouldStayHidden'),
                      names.some(n => typeof n === 'string' && (n.includes('diting') || n.includes('Diting'))),
                      typeof window._webmsxyw
                    ].join('|');
                })()"#,
            )
            .unwrap();
    assert_eq!(v, serde_json::json!("true|true|true|false|false|function"));
}

/// Upstream c7e7c70: WebIDL interface globals are non-enumerable in a real
/// browser (and stay callable).
#[test]
fn webidl_interface_globals_are_non_enumerable() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let v = rt
        .evaluate(
            r#"(() => {
                    const names = ["Node", "Element", "Document", "Window",
                                   "CSSStyleDeclaration", "DOMStringMap"];
                    const enumerable = names.filter(n => {
                        const d = Object.getOwnPropertyDescriptor(window, n);
                        return !d || d.enumerable !== false;
                    });
                    return [enumerable.length, Object.keys(window).includes("Node"),
                            typeof Node, document.body instanceof Element].join("|");
                })()"#,
        )
        .unwrap();
    assert_eq!(v, serde_json::json!("0|false|function|true"));
}

/// #184: pages may legally replace the interface globals — the
/// webcomponents-era HTMLElement "native shim"
/// (`function(){return Reflect.construct(orig,[],this.constructor)}`, which
/// forwards NO constructor arguments) is the canonical shape, and github.com
/// installs one. Once the global was swapped, internal wrapping that routed
/// through the live global (`_elementClassFor`'s fallback → `new C(nid)`)
/// constructed the authorization gate with `undefined`, and every wrapper
/// mint for a custom/unknown tag threw "Illegal constructor" — github's
/// hydration retried it hundreds of times per page load. Real Chrome never
/// consults the global for its internal C++ wrappers; internal wrapping now
/// binds the bootstrap-time classes, and the page-mutable globals serve
/// page code only.
#[test]
fn native_shim_on_interface_globals_does_not_break_internal_wrapping() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let js = r##"
        const NativeHTMLElement = HTMLElement;
        const NativeForm = HTMLFormElement;
        // The canonical native-shim shape github installs (verified live on
        // the 86quan engine: window.HTMLElement.src was exactly this).
        window.HTMLElement = function HTMLElement() {
          return Reflect.construct(NativeHTMLElement, [], this.constructor);
        };
        window.HTMLElement.prototype = NativeHTMLElement.prototype;
        window.HTMLFormElement = function HTMLFormElement() {
          return Reflect.construct(NativeForm, [], this.constructor);
        };
        window.HTMLFormElement.prototype = NativeForm.prototype;
        // innerHTML builds raw nids; the first querySelectorAll/getElementById
        // mints the wrappers, exercising _elementClassFor's fallback path.
        document.body.innerHTML = '<x-issue184 id="x"></x-issue184>' +
            '<form id="f" action="#"><input name="q" value="v"></form>';
        const all = document.querySelectorAll('x-issue184');
        const byId = document.getElementById('x');
        const form = document.querySelector('#f');
        ({
          found: all.length === 1,
          tagName: all[0].tagName,
          identity: all[0] === byId,
          formTag: form.tagName,
          namedAccess: form.q !== undefined && form.q.value === 'v'
        })
    "##;
    let v = rt.evaluate(js).unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "found": true,
            "tagName": "X-ISSUE184",
            "identity": true,
            "formTag": "FORM",
            "namedAccess": true
        })
    );
}

/// Key enumeration must not hide underscore names on document/performance.
/// 1f6ede4 stripped every `_name` there (Chrome-parity for the engine's own
/// slots) and also hid PAGE-defined keys; 抖店's React/Garfish mount path then
/// failed hydration (publish page stayed a skeleton, no product requests).
/// The XHS gate does not need the strip (xhs-merchant-publish is green without
/// it), so page-defined keys stay visible.
#[test]
fn key_enumeration_keeps_page_underscore_keys_on_document_and_performance() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let js = r##"
        document._reactRootContainer = { page: true };
        document.__pageMarker = 1;
        performance.__pageNote = 2;
        const has = (o, n) => [Object.keys(o), Object.getOwnPropertyNames(o), Reflect.ownKeys(o),
            Object.keys(Object.getOwnPropertyDescriptors(o))].map((a) => a.includes(n));
        ({
            docMarker: has(document, '_reactRootContainer'),
            docMarker2: has(document, '__pageMarker'),
            perfNote: has(performance, '__pageNote')
        })
    "##;
    let v = rt.evaluate(js).unwrap();
    let t = serde_json::json!([true, true, true, true]);
    assert_eq!(
        v,
        serde_json::json!({ "docMarker": t, "docMarker2": t, "perfNote": t })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_date_to_string_pads_day_of_month() {
    // Date.prototype.toString zero-pads the day (spec TimeString step 9).
    // The unpadded 'Oct 4' broke doudian's SSR text-node comparison — the
    // server rendered 'Oct 04', React threw #418 and discarded the server
    // DOM. Pin the padding shape in a host-TZ-independent way: build the
    // instant from Date.UTC shifted by the engine's own (persona) offset,
    // so a host in UTC and a host in Asia/Shanghai must render the same
    // civil date. Local-field coherence lives next door in
    // test_date_local_fields_follow_persona_tz (#221).
    let mut rt = setup_runtime("<html><body></body></html>");
    let script = r#"() => {
            const off = -new Date(Date.UTC(2026, 9, 4)).getTimezoneOffset();
            const d = new Date(Date.UTC(2026, 9, 4, 5, 6, 7) - off * 60000);
            const ds = d.toDateString();
            const ts = d.toString();
            return [ds,
                    /^[A-Za-z]{3} [A-Za-z]{3} \d{2} \d{4}$/.test(ds) && ds.endsWith('04 2026'),
                    ts.startsWith(ds + ' 05:06:07 ')];
        }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = result.value.unwrap();
    assert_eq!(
        v[1],
        serde_json::json!(true),
        "toDateString pads the day: {:?}",
        v[0]
    );
    assert_eq!(
        v[2],
        serde_json::json!(true),
        "toString pads the day: {:?}",
        v[0]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_date_local_fields_follow_persona_tz() {
    // #221: constructor local-args, the get/set field families, and the
    // formatter family must all resolve in the persona zone. Before the
    // fix, a TZ=UTC host printed toString() "13:06:07 GMT+0800" while
    // getHours() returned 5 on the same instant. Both pins below are
    // host-independent: 'America/New_York' forces the wrap on Shanghai
    // and UTC hosts alike, 'Asia/Shanghai' exercises the common persona
    // (fast path on a Shanghai host, wrapped on CI's UTC).
    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_timezone(Some("Asia/Shanghai"));
    let script_shanghai = r#"() => {
            const out = [];
            // getters + formatters agree on a fixed instant (the #221 repro)
            const d = new Date(Date.UTC(2026, 9, 4, 5, 6, 7)); // wall 13:06:07 +08
            out.push(d.getHours() === 13, d.getMinutes() === 6, d.getSeconds() === 7);
            out.push(d.getFullYear() === 2026, d.getMonth() === 9, d.getDate() === 4);
            out.push(d.getDay() === 0); // 2026-10-04 is a Sunday
            out.push(d.toString().includes('13:06:07'));
            // setter: wall 20:30 +08 = 12:30Z
            d.setHours(20, 30, 0, 0);
            out.push(d.getTime() === Date.UTC(2026, 9, 4, 12, 30, 0));
            // setter keeps unspecified fields at their persona values
            const p = new Date(Date.UTC(2026, 9, 4, 5, 6, 7));
            p.setMonth(11);
            out.push(p.getTime() === Date.UTC(2026, 11, 4, 5, 6, 7));
            // local-args constructor reads fields in the persona zone
            const c = new Date(2026, 9, 4, 5, 6, 7);
            out.push(c.getTime() === Date.UTC(2026, 9, 4, 5, 6, 7) - 8 * 3600000);
            // two-digit years still land in 19xx
            out.push(new Date(98, 9, 4).getTime() === Date.UTC(1998, 9, 4) - 8 * 3600000);
            return out;
        }"#;
    let res1 = rt
        .call_function_on_remote(script_shanghai, None, &[], true, true)
        .await
        .unwrap();
    rt.set_timezone(Some("America/New_York"));
    let script_ny = r#"() => {
            const out = [];
            // DST zone: offset must come from the instant, not a fixed value
            const jul = new Date(Date.UTC(2026, 6, 4, 12, 0, 0)); // EDT -4
            const jan = new Date(Date.UTC(2026, 0, 4, 12, 0, 0)); // EST -5
            out.push(jul.getHours() === 8, jan.getHours() === 7);
            out.push(jul.getTimezoneOffset() === 240, jan.getTimezoneOffset() === 300);
            out.push(new Date(2026, 6, 4, 9, 0, 0).getTime() === Date.UTC(2026, 6, 4, 13, 0, 0));
            return out;
        }"#;
    let res2 = rt
        .call_function_on_remote(script_ny, None, &[], true, true)
        .await
        .unwrap();
    rt.set_timezone(None);
    let mut all = res1.value.unwrap().as_array().unwrap().clone();
    all.extend(res2.value.unwrap().as_array().unwrap().iter().cloned());
    let v = serde_json::Value::Array(all);
    for (i, item) in v.as_array().unwrap().iter().enumerate() {
        assert_eq!(
            item,
            &serde_json::json!(true),
            "#221 clause {i} failed: {v:?}"
        );
    }
}

/// Phase C retired `platform/core.js` (`__platform`) and `platform_bundle.js`
/// into native Rust `diting_runtime::webidl`. Verify `__platform` is gone and
/// that representative migrated native interfaces keep Chrome-exact descriptor
/// shapes (arity, `@@toStringTag`, non-enumerable `constructor`, native look).
#[test]
fn platform_generated_descriptors_conform() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let out = rt
        .evaluate(
            r#"(function () {
                const errs = [];
                if (typeof __platform !== 'undefined') errs.push('__platform still present');
                const checks = [
                    ['Storage', 0], ['StorageEvent', 1], ['Headers', 0], ['Request', 1],
                    ['Response', 0], ['Animation', 0], ['KeyframeEffect', 1],
                    ['StylePropertyMapReadOnly', 0], ['StylePropertyMap', 0],
                    ['VideoPlaybackQuality', 0], ['SubmitEvent', 1], ['RTCSessionDescription', 0],
                ];
                for (const [name, len] of checks) {
                    const C = globalThis[name];
                    if (typeof C !== 'function') { errs.push(name + ':missing'); continue; }
                    if (C.length !== len) errs.push(name + ':len=' + C.length);
                    if (!/\[native code\]/.test(Function.prototype.toString.call(C))) errs.push(name + ':non-native');
                    const P = C.prototype;
                    if (P[Symbol.toStringTag] !== name) errs.push(name + ':tag=' + P[Symbol.toStringTag]);
                    const cd = Object.getOwnPropertyDescriptor(P, 'constructor');
                    if (!cd || cd.value !== C || cd.enumerable) errs.push(name + ':ctor-desc');
                }
                return JSON.stringify(errs);
            })()"#,
        )
        .unwrap();
    assert_eq!(out.as_str().unwrap(), "[]", "descriptor violations: {out}");
}

/// JS-PLATFORM-ARCH sec 13: errors thrown by platform-generated APIs must be
/// Chrome-shaped under reflection - stack header = the UNDECORATED message,
/// e.message = "<prefix>: <message>", ZERO shim frames above the caller, and
/// the same own-property shape ({message, stack}; stack an accessor). The same
/// probe produced chrome/chrome-error-truth.json in real Chrome 156.
#[test]
fn platform_errors_match_chrome_truth() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let probe = include_str!("../../../../../tools/webplatform/chrome/error-probe.js");
    let engine: serde_json::Value =
        serde_json::from_str(rt.evaluate(probe).unwrap().as_str().unwrap()).unwrap();
    let truth: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../tools/webplatform/chrome/chrome-error-truth.json"
    ))
    .unwrap();
    let mut bad = Vec::new();
    for (k, want) in truth["result"].as_object().unwrap() {
        let got = &engine[k];
        if got != want {
            bad.push(format!("{k}:\n   engine {got}\n   chrome {want}"));
        }
    }
    assert!(
        bad.is_empty(),
        "{} error shape(s) differ from Chrome:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// Chrome-version coherence at RUNTIME (the offline gate is tools/check_coherence.py):
/// the JS-visible identity follows crates/diting_env/chrome-target.toml - the reduced UA,
/// the Client Hints brand versions and the full version all carry the target.
#[tokio::test(flavor = "current_thread")]
async fn js_identity_follows_the_chrome_target() {
    use diting_env::chrome_target::{CHROME_FULL_VERSION, CHROME_MAJOR};
    let mut rt = setup_runtime("<html><body></body></html>");
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                var h = await navigator.userAgentData.getHighEntropyValues(['uaFullVersion', 'fullVersionList']);
                return JSON.stringify({ ua: navigator.userAgent, brands: navigator.userAgentData.brands,
                                        full: h.uaFullVersion, list: h.fullVersionList });
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    assert!(
        v["ua"]
            .as_str()
            .unwrap()
            .contains(&format!("Chrome/{CHROME_MAJOR}.0.0.0 ")),
        "navigator.userAgent must carry the target major: {}",
        v["ua"]
    );
    assert_eq!(
        v["full"], CHROME_FULL_VERSION,
        "uaFullVersion must be the target's full version"
    );
    for b in v["brands"].as_array().unwrap() {
        let name = b["brand"].as_str().unwrap();
        if name == "Chromium" || name == "Google Chrome" {
            assert_eq!(
                b["version"],
                CHROME_MAJOR.to_string(),
                "brand {name} must carry the target major"
            );
        }
    }
    for b in v["list"].as_array().unwrap() {
        let name = b["brand"].as_str().unwrap();
        if name == "Chromium" || name == "Google Chrome" {
            assert_eq!(
                b["version"], CHROME_FULL_VERSION,
                "fullVersionList {name} must be the full version"
            );
        }
    }
}

/// M4 knife 53 - the own-ENUMERABLE keys of ~200 objects (every element tag, nodes, ranges, events, XHR/WebSocket/streams, singletons,
/// canvas, observers, URL family, ...) against real Chrome 157 (chrome/enum-probe.js, enum-truth-157.json). for-in + hasOwnProperty is what
/// for-in / JSON.stringify / Object.assign / spread see. KNOWN GAPS are listed explicitly and must shrink, never grow:
///   gl        - WebGL: headless Chrome answers null, the engine a fake context
/// and keys that depend on the host page / shared state, not on the engine
/// (htmlColl: the checked-in capture saw one div, this probe inserts a second
/// before the collection is read; localStorage left by other tests).
#[tokio::test(flavor = "current_thread")]
async fn own_enumerable_keys_match_chrome_truth() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let probe = include_str!("../../../../../tools/webplatform/chrome/enum-probe.js");
    let result = rt
        .call_function_on_remote(&format!("() => ({})", probe), None, &[], true, true)
        .await
        .unwrap();
    let engine: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();
    let truth: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../tools/webplatform/chrome/enum-truth-157.json"
    ))
    .unwrap();
    // `imgd`: Wave 7F moved `ImageData.prototype.data` to a WebIDL prototype
    // getter to match WHATWG HTML / WPT `imagedata-idlharness` (Chrome 157
    // still exposes `data` as an own enumerable key).
    // `cssRule`: CSS Nesting 1 / Chrome 112+ inserts `CSSGroupingRule` between
    // `CSSStyleRule` and `CSSRule` (Track B3 WPT `css/cssom` parity).
    const SKIP: &[&str] = &[
        "gl",
        "htmlColl",
        "selfWin",
        "globalThis",
        "ls",
        "imgd",
        "cssRule",
    ];
    let mut bad = Vec::new();
    for (k, want) in truth.as_object().unwrap() {
        if k.starts_with('#') || SKIP.contains(&k.as_str()) {
            continue;
        }
        if &engine[k] != want {
            bad.push(format!("{k}:\n   engine {}\n   chrome {want}", engine[k]));
        }
    }
    let want_chain = &truth["#chains"]["newdoc"];
    let got_chain = &engine["#chains"]["newdoc"];
    if got_chain != want_chain {
        bad.push(format!(
            "#chains.newdoc:\n   engine {got_chain}\n   chrome {want_chain}"
        ));
    }
    if let (Some(want_chains), Some(got_chains)) =
        (truth["#chains"].as_object(), engine["#chains"].as_object())
    {
        for (k, want) in want_chains {
            if SKIP.contains(&k.as_str()) {
                continue;
            }
            let got = &got_chains[k];
            if got != want {
                bad.push(format!("#chains.{k}:\n   engine {got}\n   chrome {want}"));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "{} object(s) off:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

#[test]
fn snapshot_bakes_static_diting_init_before_runtime_init() {
    super::super::ensure_embedder_initialized();
    let shared = diting_runtime::vm::SharedIsolate::from_snapshot(super::super::SNAPSHOT)
        .expect("snapshot revives");
    let mut vm1 = diting_runtime::vm::Vm::new_in_shared_isolate(shared.clone());

    // BEFORE `run_diting_init` runs on the restored context, all static work
    // must ALREADY be baked into the snapshot.
    let pre = vm1
        .eval_string(
            r#"JSON.stringify({
                noDeno: typeof globalThis.Deno === 'undefined',
                noBootstrap: typeof globalThis.__bootstrap === 'undefined',
                noObjectsGlobal: typeof globalThis.__diting_objects === 'undefined' && !('__diting_objects' in globalThis),
                noOidGlobal: typeof globalThis.__diting_oid === 'undefined',
                noGopnGlobal: typeof globalThis.__diting_gopn_patched === 'undefined',
                timingInstance: performance.timing instanceof PerformanceTiming,
                timingOwnZero: Object.keys(performance.timing).length === 0,
                winConfigurableBeforeFreeze: Object.getOwnPropertyDescriptor(window, 'window').configurable === true,
                hidesInternalsPreInit: !Object.getOwnPropertyNames(globalThis).some(function(k) {
                    return k.indexOf('diting') >= 0 || k === '_OPS';
                }),
                onloadDesc: Object.getOwnPropertyDescriptor(window, 'onload').get.name,
                innerWidthDesc: Object.getOwnPropertyDescriptor(window, 'innerWidth').get.name,
                suppressedIdx: Object.getOwnPropertyNames(globalThis).indexOf('SuppressedError'),
                condBuiltinsLive: typeof SuppressedError === 'function'
                    && typeof Float16Array === 'function'
                    && typeof DisposableStack === 'function'
                    && typeof AsyncDisposableStack === 'function'
                    && typeof Temporal === 'object' && Temporal !== null
                    && typeof WebAssembly === 'object' && WebAssembly !== null,
            })"#,
        )
        .expect("pre-init probe runs");
    let pv: serde_json::Value = serde_json::from_str(&pre).unwrap();
    let gopn_patched = vm1.with_scope(|scope| {
        let g = scope.get_current_context().global(scope);
        diting_webidl::global_priv_get(scope, g, b"diting#g:gopn_patched")
            .is_some_and(|v| v.boolean_value(scope))
    });
    assert!(
        gopn_patched,
        "snapshot must pre-bake private gopn_patched flag"
    );
    assert_eq!(pv["noGopnGlobal"], true);
    assert_eq!(pv["noDeno"], true, "snapshot must pre-delete Deno");
    assert_eq!(
        pv["noBootstrap"], true,
        "snapshot must pre-delete __bootstrap"
    );
    let (obj_null_proto, obj_empty) = vm1.with_scope(|scope| {
        let g = scope.get_current_context().global(scope);
        let obj = diting_webidl::global_priv_get(scope, g, b"diting#g:objects")
            .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok());
        match obj {
            Some(o) => {
                let is_null_proto = o.get_prototype(scope).is_some_and(|p| p.is_null());
                let is_empty = o
                    .get_own_property_names(scope, Default::default())
                    .is_some_and(|a| a.length() == 0);
                (is_null_proto, is_empty)
            }
            None => (false, false),
        }
    });
    assert_eq!(
        pv["noObjectsGlobal"], true,
        "__diting_objects must not live on globalThis"
    );
    assert!(
        obj_null_proto,
        "snapshot must pre-create null-proto private objects table"
    );
    assert!(obj_empty, "private objects table starts empty");
    assert_eq!(pv["noOidGlobal"], true, "dead __diting_oid removed");
    assert_eq!(
        pv["timingInstance"], true,
        "performance.timing already has PerformanceTiming.prototype"
    );
    assert_eq!(
        pv["timingOwnZero"], true,
        "performance.timing already has zero own keys"
    );
    assert_eq!(
        pv["winConfigurableBeforeFreeze"], true,
        "window stays configurable in snapshot so Workers can delete it"
    );
    assert_eq!(
        pv["hidesInternalsPreInit"], true,
        "Object.getOwnPropertyNames already filters internal globals pre-init"
    );
    assert_eq!(pv["onloadDesc"], "get onload");
    assert_eq!(pv["innerWidthDesc"], "get innerWidth");
    assert_eq!(
        pv["suppressedIdx"], 23,
        "baked window order + anchor splice keeps SuppressedError at Chrome 157 index 23 without runtime reorder"
    );
    assert_eq!(
        pv["condBuiltinsLive"], true,
        "V8 InstallConditionalFeatures populates all 6 conditional builtins live"
    );

    // Mutate vm1's private objects table and run slim init on vm1 (Window mode: freeze = true).
    vm1.with_scope(|scope| {
        let g = scope.get_current_context().global(scope);
        let tbl = diting_webidl::global_priv_get(scope, g, b"diting#g:objects")
            .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
            .expect("private objects table");
        let k = v8::String::new(scope, "only_in_vm1").unwrap();
        let v = v8::Integer::new(scope, 1);
        let _ = tbl.set(scope, k.into(), v.into());
        diting_webidl::webidl::run_diting_init(scope, g, true);
    });

    let post = vm1
        .eval_string(
            r#"JSON.stringify({
                initDeleted: typeof globalThis.__diting_init === 'undefined',
                noSab: typeof globalThis.SharedArrayBuffer === 'undefined',
                unforgeablesFrozen: ['window', 'document', 'location', 'top'].every(function(k) {
                    return Object.getOwnPropertyDescriptor(window, k).configurable === false;
                }),
                timingInstance: performance.timing instanceof PerformanceTiming,
                timingOwnZero: Object.keys(performance.timing).length === 0,
                navStartPositive: performance.timing.navigationStart > 0,
                loadAfterStart: performance.timing.loadEventEnd >= performance.timing.navigationStart,
                memPositive: performance.memory.totalJSHeapSize > 0,
            })"#,
        )
        .expect("post-init probe runs");
    let qv: serde_json::Value = serde_json::from_str(&post).unwrap();
    assert_eq!(qv["initDeleted"], true);
    assert_eq!(qv["noSab"], true);
    assert_eq!(qv["unforgeablesFrozen"], true);
    assert_eq!(qv["timingInstance"], true);
    assert_eq!(qv["timingOwnZero"], true);
    assert_eq!(qv["navStartPositive"], true);
    assert_eq!(qv["loadAfterStart"], true);
    assert_eq!(qv["memPositive"], true);

    // Sibling context in the same SharedIsolate gets a fresh isolated object store
    // and can run worker-mode init (`freeze = false`) keeping window deletable.
    let mut vm2 = diting_runtime::vm::Vm::new_in_shared_isolate(shared);
    vm2.with_scope(|scope| {
        let g = scope.get_current_context().global(scope);
        diting_webidl::webidl::run_diting_init(scope, g, false);
    });
    let sib_isolated = vm2.with_scope(|scope| {
        let g = scope.get_current_context().global(scope);
        let tbl = diting_webidl::global_priv_get(scope, g, b"diting#g:objects")
            .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
            .expect("sibling private objects table");
        let k = v8::String::new(scope, "only_in_vm1").unwrap();
        tbl.has(scope, k.into()) == Some(false)
    });
    let sib = vm2
        .eval_string(
            r#"JSON.stringify({
                winStillConfigurable: Object.getOwnPropertyDescriptor(window, 'window').configurable === true,
            })"#,
        )
        .unwrap();
    let sv: serde_json::Value = serde_json::from_str(&sib).unwrap();
    assert!(sib_isolated);
    assert_eq!(sv["winStillConfigurable"], true);
}

#[test]
fn shared_isolate_webidl_microtasks_and_dispatch_stay_isolated() {
    let _scope = super::super::enter_shared_isolate_scope().expect("shared isolate scope");
    let mut rt_a = super::super::JsRuntime::with_base_url("https://a.example/");
    let mut rt_b = super::super::JsRuntime::with_base_url("https://b.example/");
    rt_a.set_dom(diting_dom::parse_html(
        "<!doctype html><html><body><div id='a'></div></body></html>",
    ));
    rt_b.set_dom(diting_dom::parse_html(
        "<!doctype html><html><body><div id='b'></div></body></html>",
    ));

    // In Context A, enqueue both `queueMicrotask` and a `MutationObserver`
    // batch (both previously targeted the isolate-wide default MicrotaskQueue
    // instead of A's per-context MicrotaskQueue) WITHOUT draining A yet.
    rt_a.execute_script(
        "<setup-a>",
        r#"
        window.__aLog = [];
        const mo = new MutationObserver((recs) => {
            window.__aLog.push('mo:' + recs.length + ':' + document.getElementById('a').id);
        });
        mo.observe(document.body, { childList: true, subtree: true });
        document.getElementById('a').appendChild(document.createElement('span'));
        queueMicrotask(() => {
            const el = document.createElement('p');
            document.body.appendChild(el);
            window.__aLog.push('qm:' + el.tagName);
        });
        "#,
    )
    .expect("setup A");

    // In Context B, dispatch a host-level event (empty JS stack -> triggers
    // event_target_dispatch's post-listener microtask checkpoint). Before the
    // fix, that checkpoint drained the isolate's default queue, executing A's
    // MutationObserver/queueMicrotask inside B's turn with B's ACTIVE_WEBIDL_REALM
    // and causing `TypeError: Illegal invocation` + cross-context console bleed.
    rt_b.execute_script(
        "<setup-b>",
        r#"
        window.__bErrors = [];
        window.addEventListener('error', (e) => window.__bErrors.push(String(e.message || e)));
        window.__bLog = [];
        window.addEventListener('ping', () => {
            queueMicrotask(() => window.__bLog.push('b-qm'));
            window.__bLog.push('b-ev');
        });
        "#,
    )
    .expect("setup B");

    // Host-level dispatchEvent (no JS frame on stack) in B.
    rt_b.runtime.with_scope(|scope| {
        let g = scope.get_current_context().global(scope);
        let ev_ctor = g
            .get(scope, v8::String::new(scope, "Event").unwrap().into())
            .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
            .unwrap();
        let ty = v8::String::new(scope, "ping").unwrap();
        let ev = ev_ctor.new_instance(scope, &[ty.into()]).unwrap();
        let disp = g
            .get(
                scope,
                v8::String::new(scope, "dispatchEvent").unwrap().into(),
            )
            .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
            .unwrap();
        let _ = disp.call(scope, g.into(), &[ev.into()]);
    });

    // B's own queueMicrotask drained cleanly inside B's host dispatch, with
    // zero errors and zero execution of A's microtasks.
    let b_state = rt_b
        .evaluate("JSON.stringify({ log: window.__bLog, errs: window.__bErrors })")
        .unwrap();
    let bv: serde_json::Value = serde_json::from_str(b_state.as_str().unwrap()).unwrap();
    assert_eq!(bv["log"], serde_json::json!(["b-ev", "b-qm"]));
    assert_eq!(bv["errs"], serde_json::json!([]));

    let a_before = rt_a.evaluate("JSON.stringify(window.__aLog)").unwrap();
    assert_eq!(
        a_before.as_str().unwrap(),
        "[]",
        "B's event dispatch must NEVER drain A's queued microtasks"
    );

    // Polling A drains A's own MutationObserver and queueMicrotask cleanly.
    rt_a.runtime.poll().expect("poll A");
    let a_after = rt_a.evaluate("JSON.stringify(window.__aLog)").unwrap();
    let av: serde_json::Value = serde_json::from_str(a_after.as_str().unwrap()).unwrap();
    let arr = av.as_array().unwrap();
    assert!(
        arr.iter()
            .any(|v| v.as_str().unwrap_or("").starts_with("mo:"))
            && arr.iter().any(|v| v == "qm:P"),
        "A's MutationObserver and queueMicrotask must run on A's own poll: {av}"
    );

    // Enqueue more microtasks in A, drop A without polling, then dispatch in B:
    // B must still see zero errors (no orphaned microtasks on default queue).
    rt_a.execute_script(
        "<before-drop>",
        "queueMicrotask(() => { document.createElement('div'); }); \
         document.body.appendChild(document.createElement('b'));",
    )
    .expect("enqueue A before drop");
    drop(rt_a);

    rt_b.runtime.poll().expect("poll B after A drop");
    let b_after_drop = rt_b.evaluate("JSON.stringify(window.__bErrors)").unwrap();
    assert_eq!(
        b_after_drop.as_str().unwrap(),
        "[]",
        "dropping A with pending microtasks must not poison sibling B"
    );
}

/// Regression for Bug B2: `Vm::poll` and `Vm::poll_event_loop` must drain
/// isolate-wide V8 foreground tasks (async `WebAssembly.compile`,
/// `FinalizationRegistry` cleanup, GC tasks) with NO sibling `ActiveRealmGuard`
/// on TLS. Previously, polling Context B drained a foreground task belonging to
/// Context A while B's `ACTIVE_WEBIDL_REALM` / `ACTIVE_OP_STATE` were active,
/// causing A's `MessagePort.postMessage` (and DOM/timer ops) to read B's
/// `DomWrapperTable.patch_slots` and enqueue A's callback into B's `_mtQueue`,
/// which then threw `TypeError: Illegal invocation` inside B.
#[test]
fn shared_isolate_foreground_drain_does_not_poison_sibling_realm() {
    let _scope = super::super::enter_shared_isolate_scope().expect("shared isolate scope");
    let mut rt_a = super::super::JsRuntime::with_base_url("https://a.example/");
    let mut rt_b = super::super::JsRuntime::with_base_url("https://b.example/");
    rt_a.set_dom(diting_dom::parse_html(
        "<!doctype html><html><body><div id='root-a'></div></body></html>",
    ));
    rt_b.set_dom(diting_dom::parse_html(
        "<!doctype html><html><body><div id='root-b'></div></body></html>",
    ));

    // Arm B to record any uncaught errors or unexpected MessagePort/DOM traffic.
    rt_b.execute_script(
        "<setup-b>",
        r#"
        window.__bErrors = [];
        window.addEventListener('error', (e) => window.__bErrors.push(String(e.message || e)));
        window.addEventListener('unhandledrejection', (e) => {
            window.__bErrors.push('rej:' + String(e.reason));
        });
        window.__bMsgs = [];
        const bChan = new MessageChannel();
        bChan.port1.onmessage = (e) => window.__bMsgs.push(e.data);
        window.__bPort2 = bChan.port2;
        "#,
    )
    .expect("setup B");

    // In A, register a `FinalizationRegistry` whose cleanup callback posts onto
    // A's MessageChannel, mutates A's DOM, and calls `URL.createObjectURL`.
    // When GC collects the target object, V8 posts a `FinalizationRegistry`
    // cleanup foreground task onto the shared isolate's foreground runner.
    // Unlike Promise reactions (which queue onto A's Explicit MicrotaskQueue),
    // V8 executes FinalizationRegistry cleanup JS *directly* inside
    // `foreground::drain()`. Also kick off an async `WebAssembly.compile` to
    // verify its foreground completion stays isolated to A.
    rt_a.execute_script(
        "<setup-a>",
        r#"
        window.__aErrors = [];
        window.addEventListener('error', (e) => window.__aErrors.push(String(e.message || e)));
        window.__aFgCallbackRan = false;
        window.__aWasmThenRan = false;
        window.__aMsgs = [];
        window.__aBlobUrl = '';
        const aChan = new MessageChannel();
        aChan.port1.onmessage = (e) => window.__aMsgs.push(e.data);
        window.__aFr = new FinalizationRegistry((held) => {
            window.__aFgCallbackRan = held === 'fr-from-a';
            aChan.port2.postMessage('fr-port-from-a');
            const sec = document.createElement('section');
            sec.id = 'from-fg-a';
            document.body.appendChild(sec);
            window.__aBlobUrl = URL.createObjectURL(new Blob(['fg-a'], { type: 'text/plain' }));
        });
        (() => {
            let target = { tag: 'collect-me' };
            window.__aFr.register(target, 'fr-from-a');
            target = null;
        })();
        const minWasm = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
        WebAssembly.compile(minWasm).then((mod) => {
            window.__aWasmThenRan = mod instanceof WebAssembly.Module;
        });
        "#,
    )
    .expect("setup A");

    // Trigger full GC on the shared isolate so V8 enqueues A's
    // FinalizationRegistry cleanup task onto the shared foreground queue.
    rt_b.runtime.with_isolate(|iso| {
        iso.low_memory_notification();
    });

    // Poll ONLY sibling B so B's `poll()` drains A's foreground task. Check A's
    // flag via raw global lookup (no microtask checkpoint, no foreground drain
    // on A) to prove B actually drained A's FinalizationRegistry callback.
    let mut a_fg_ran_during_b_poll = false;
    for _ in 0..20 {
        rt_b.runtime.poll().expect("poll B");
        let ran = rt_a.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let k = v8::String::new(scope, "__aFgCallbackRan").unwrap();
            g.get(scope, k.into()).is_some_and(|v| v.is_true())
        });
        if ran {
            a_fg_ran_during_b_poll = true;
            // Pump B again to ensure nothing leaked into B's _mtQueue.
            rt_b.runtime.poll().expect("poll B extra");
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        rt_b.runtime.with_isolate(|iso| {
            iso.low_memory_notification();
        });
    }
    assert!(
        a_fg_ran_during_b_poll,
        "expected B's poll() to drain A's FinalizationRegistry foreground task"
    );

    // B must have ZERO errors (no `TypeError: Illegal invocation`), ZERO leaked
    // DOM nodes from A, and its own MessageChannel must still work cleanly.
    rt_b.execute_script("<b-ping>", "window.__bPort2.postMessage('ok-b');")
        .expect("b ping");
    rt_b.runtime.poll().expect("poll B own msg");
    let b_state = rt_b
        .evaluate(
            r#"JSON.stringify({
                errs: window.__bErrors,
                msgs: window.__bMsgs,
                leakedSec: !!document.getElementById('from-fg-a'),
                ownRoot: !!document.getElementById('root-b'),
            })"#,
        )
        .unwrap();
    let bv: serde_json::Value = serde_json::from_str(b_state.as_str().unwrap()).unwrap();
    assert_eq!(
        bv,
        serde_json::json!({
            "errs": [],
            "msgs": ["ok-b"],
            "leakedSec": false,
            "ownRoot": true,
        }),
        "sibling B must stay completely isolated when draining A's foreground task"
    );

    // Now poll A: A's own MessagePort macrotask (queued during B's foreground
    // drain!) and Wasm compile `.then` must both deliver cleanly inside A with
    // zero errors, and A's DOM mutation + blob URL must belong to A.
    for _ in 0..40 {
        rt_a.runtime.poll().expect("poll A");
        let done = rt_a.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let k = v8::String::new(scope, "__aWasmThenRan").unwrap();
            g.get(scope, k.into()).is_some_and(|v| v.is_true())
        });
        if done {
            rt_a.runtime.poll().expect("poll A final");
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let a_state = rt_a
        .evaluate(
            r#"JSON.stringify({
                errs: window.__aErrors,
                msgs: window.__aMsgs,
                wasmRan: window.__aWasmThenRan,
                hasSec: !!document.getElementById('from-fg-a'),
                hasBlob: typeof window.__aBlobUrl === 'string' && window.__aBlobUrl.startsWith('blob:'),
            })"#,
        )
        .unwrap();
    let av: serde_json::Value = serde_json::from_str(a_state.as_str().unwrap()).unwrap();
    assert_eq!(
        av,
        serde_json::json!({
            "errs": [],
            "msgs": ["fr-port-from-a"],
            "wasmRan": true,
            "hasSec": true,
            "hasBlob": true,
        }),
        "context A must receive its own MessagePort delivery, Wasm resolve, and DOM mutations cleanly"
    );
}

/// Real-Chrome parity guards for strict anti-bot / WAF probes (e.g. Alibaba
/// baxia / fireyejs / securitySDK):
/// 1. `navigator.permissions.query` defaults sensitive permissions to `"prompt"`.
/// 2. `performance.memory` / `console.memory` expose `[object MemoryInfo]` with
///    prototype getters (`Object.keys(...) === []`), not plain own properties.
/// 3. `iframe.contentWindow.outerWidth/outerHeight` match `top` (CSSOM View
///    §4.1), while `innerWidth/innerHeight` reflect the iframe's own viewport.
#[tokio::test(flavor = "current_thread")]
async fn chrome_parity_permissions_memory_info_and_iframe_outer_dimensions() {
    let mut rt = super::super::JsRuntime::with_base_url("https://detail.tmall.com/item.htm");
    rt.set_dom(diting_dom::parse_html(
        "<!doctype html><html><body></body></html>",
    ));
    let out = rt
        .call_function_on_remote(
            r#"async () => {
                const pNames = ['notifications', 'geolocation', 'camera', 'microphone', 'clipboard-read', 'clipboard-write', 'background-sync'];
                const perms = {};
                for (const name of pNames) {
                    perms[name] = (await navigator.permissions.query({ name })).state;
                }
                const m = performance.memory;
                const proto = Object.getPrototypeOf(m);
                let badRecvThrew = false;
                try {
                    Object.getOwnPropertyDescriptor(proto, 'jsHeapSizeLimit').get.call({});
                } catch (e) {
                    badRecvThrew = e instanceof TypeError;
                }
                const ifr = document.createElement('iframe');
                document.body.appendChild(ifr);
                const w = ifr.contentWindow;
                const ifrInfo = {
                    outerMatch: w.outerWidth === window.outerWidth && w.outerHeight === window.outerHeight,
                    innerBox: [w.innerWidth, w.innerHeight],
                };
                ifr.remove();
                return {
                    perms,
                    memTag: Object.prototype.toString.call(m),
                    memOwnKeys: Object.getOwnPropertyNames(m),
                    memProtoKeys: Object.getOwnPropertyNames(proto).sort(),
                    memSameConsole: console.memory === m,
                    memValuesPositive: m.jsHeapSizeLimit > 0 && m.totalJSHeapSize > 0 && m.usedJSHeapSize > 0,
                    badRecvThrew,
                    ifrInfo,
                };
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v = out.value.unwrap();
    assert_eq!(
        v["perms"],
        serde_json::json!({
            "notifications": "prompt",
            "geolocation": "prompt",
            "camera": "prompt",
            "microphone": "prompt",
            "clipboard-read": "prompt",
            "clipboard-write": "granted",
            "background-sync": "granted",
        })
    );
    assert_eq!(v["memTag"], "[object MemoryInfo]");
    assert_eq!(v["memOwnKeys"], serde_json::json!([]));
    assert_eq!(
        v["memProtoKeys"],
        serde_json::json!(["jsHeapSizeLimit", "totalJSHeapSize", "usedJSHeapSize"])
    );
    assert_eq!(v["memSameConsole"], true);
    assert_eq!(v["memValuesPositive"], true);
    assert_eq!(v["badRecvThrew"], true);
    assert_eq!(v["ifrInfo"]["outerMatch"], true);
    assert_eq!(v["ifrInfo"]["innerBox"], serde_json::json!([300, 150]));
}
