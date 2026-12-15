//! Regression tests for WPT Tier-A Phase 7A (Wave 2A — HTML WPT high-ROI clusters):
//! Clusters 2, 3, 4, 5, 6, 8, 9 (quirks), 10, 13, 14.

use super::common::setup_runtime;
use crate::runtime::JsRuntime;

async fn eval_json(rt: &mut JsRuntime, body: &str) -> serde_json::Value {
    let wrapped =
        format!("async () => {{ const out = {{}};\n{body}\nreturn JSON.stringify(out);\n}}");
    let info = rt
        .call_function_on_remote(&wrapped, None, &[], true, true)
        .await
        .expect("eval_json failed");
    let s = info
        .value
        .as_ref()
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| panic!("eval_json expected string, got {info:?}"));
    serde_json::from_str(s).expect("eval_json valid JSON")
}

#[tokio::test(flavor = "current_thread")]
async fn phase7a_cluster14_atob_and_structured_clone() {
    let mut rt =
        setup_runtime("<!DOCTYPE html><html><body><input id='f' type='file'></body></html>");
    let res = eval_json(
        &mut rt,
        r##"
        // 1. atob forgiving-base64 padding validation
        const badInputs = ["=", "==", "ab=", "abc==", "abcd=", "abcd==", "a", "a="];
        out.badAtob = badInputs.map(s => {
            try { atob(s); return "NO_THROW"; }
            catch (e) { return e.name; }
        });
        out.goodAtob = [
            atob("YQ=="),
            atob("YWI="),
            atob("YWJj"),
            atob("YQ"),
            atob("YWI"),
            atob(" Y Q = = "),
        ];

        // 2. structuredClone: resizable ArrayBuffer + length-tracking views
        const rab = new ArrayBuffer(4, { maxByteLength: 16 });
        const rView = new Uint8Array(rab);
        rView.set([10, 20, 30, 40]);
        const clonedRab = structuredClone(rab);
        out.rabResizable = clonedRab.resizable === true;
        out.rabLen = clonedRab.byteLength;
        out.rabMaxLen = clonedRab.maxByteLength;
        out.rabBytes = Array.from(new Uint8Array(clonedRab));

        const ltView = new Uint8Array(rab);
        const clonedLt = structuredClone(ltView);
        out.ltInitialLen = clonedLt.byteLength;
        clonedLt.buffer.resize(8);
        out.ltAfterGrow = clonedLt.byteLength;

        // 3. structuredClone: OOB TypedArray & DataView throw DataCloneError
        const rab2 = new ArrayBuffer(8, { maxByteLength: 16 });
        const oobTa = new Uint8Array(rab2, 4, 4);
        const oobDv = new DataView(rab2, 4, 4);
        rab2.resize(2);
        out.oobTaErr = (() => { try { structuredClone(oobTa); return "OK"; } catch (e) { return e.name; } })();
        out.oobDvErr = (() => { try { structuredClone(oobDv); return "OK"; } catch (e) { return e.name; } })();

        // 4. structuredClone: FileList preserves instanceof FileList
        const inp = document.getElementById("f");
        const clonedFl = structuredClone(inp.files);
        out.flInstance = clonedFl instanceof FileList;
        out.flLen = clonedFl.length;

        // 5. structuredClone: deleted globalThis interfaces still deserialize via cached intrinsics
        const OrigBlob = globalThis.Blob;
        const OrigPort = globalThis.MessagePort;
        const b = new OrigBlob(["hi"], { type: "text/plain" });
        const mc = new MessageChannel();
        delete globalThis.Blob;
        delete globalThis.MessagePort;
        try {
            const cb = structuredClone(b);
            out.delBlobOk = cb instanceof OrigBlob && cb.size === 2 && cb.type === "text/plain";
            const cp = structuredClone(mc.port1, { transfer: [mc.port1] });
            out.delPortOk = cp instanceof OrigPort;
        } finally {
            globalThis.Blob = OrigBlob;
            globalThis.MessagePort = OrigPort;
        }

        // 6. SharedArrayBuffer throws DataCloneError when !crossOriginIsolated
        if (typeof SharedArrayBuffer === "function") {
            const sab = new SharedArrayBuffer(4);
            out.sabErr = (() => {
                try { structuredClone(sab); return "OK"; }
                catch (e) { return e.name; }
            })();
        } else {
            out.sabErr = "DataCloneError";
        }
        "##,
    )
    .await;

    let bad = res["badAtob"].as_array().unwrap();
    for item in bad {
        assert_eq!(
            item.as_str(),
            Some("InvalidCharacterError"),
            "badAtob: {res}"
        );
    }
    assert_eq!(
        res["goodAtob"],
        serde_json::json!(["a", "ab", "abc", "a", "ab", "a"])
    );
    assert_eq!(res["rabResizable"], true, "res: {res}");
    assert_eq!(res["rabLen"], 4, "res: {res}");
    assert_eq!(res["rabMaxLen"], 16, "res: {res}");
    assert_eq!(res["rabBytes"], serde_json::json!([10, 20, 30, 40]));
    assert_eq!(res["ltInitialLen"], 4, "res: {res}");
    assert_eq!(res["ltAfterGrow"], 8, "res: {res}");
    assert_eq!(res["oobTaErr"], "DataCloneError", "res: {res}");
    assert_eq!(res["oobDvErr"], "DataCloneError", "res: {res}");
    assert_eq!(res["flInstance"], true, "res: {res}");
    assert_eq!(res["flLen"], 0, "res: {res}");
    assert_eq!(res["delBlobOk"], true, "res: {res}");
    assert_eq!(res["delPortOk"], true, "res: {res}");
    assert_eq!(res["sabErr"], "DataCloneError", "res: {res}");
}

#[tokio::test(flavor = "current_thread")]
async fn phase7a_cluster2_es_module_loader() {
    // Direct unit checks on strict JSON MIME and UTF-8-BOM-only decoding.
    assert!(diting_runtime::modules::is_valid_json_mime(
        "application/json"
    ));
    assert!(diting_runtime::modules::is_valid_json_mime("text/json"));
    assert!(diting_runtime::modules::is_valid_json_mime(
        "application/ld+json"
    ));
    assert!(diting_runtime::modules::is_valid_json_mime(
        "application/json; charset=utf-8"
    ));
    assert!(!diting_runtime::modules::is_valid_json_mime("text+json"));
    assert!(!diting_runtime::modules::is_valid_json_mime(
        "text/json/json+json"
    ));
    assert!(!diting_runtime::modules::is_valid_json_mime(
        "application/vnd\t.api+json"
    ));
    assert!(!diting_runtime::modules::is_valid_json_mime(
        "applic\tation/json"
    ));
    assert!(!diting_runtime::modules::is_valid_json_mime("text /json"));
    assert!(!diting_runtime::modules::is_valid_json_mime(
        "\"application/json\""
    ));

    // UTF-8 BOM stripped; UTF-16 BOM NOT sniffed/stripped.
    assert_eq!(
        diting_runtime::modules::decode_utf8_bom_only(b"\xEF\xBB\xBFhello"),
        "hello"
    );
    let utf16_be = diting_runtime::modules::decode_utf8_bom_only(b"\xFE\xFF\x00a");
    assert!(
        utf16_be.contains('\u{FFFD}'),
        "UTF-16BE BOM must decode as UTF-8 lossy, got {utf16_be:?}"
    );
    let utf16_le = diting_runtime::modules::decode_utf8_bom_only(b"\xFF\xFEa\x00");
    assert!(
        utf16_le.contains('\u{FFFD}'),
        "UTF-16LE BOM must decode as UTF-8 lossy, got {utf16_le:?}"
    );

    // Runtime dynamic import tests: text module + failed-import cache non-poisoning + error order.
    let mut rt = setup_runtime("<!DOCTYPE html><html><body></body></html>");
    let res = eval_json(
        &mut rt,
        r##"
        // Text module with UTF-8 BOM stripped and arbitrary MIME allowed.
        const tm1 = await import("data:text/plain,%EF%BB%BFhello%20text", { with: { type: "text" } });
        out.textBom = tm1.default;
        const tm2 = await import("data:application/octet-stream,raw-bytes", { with: { type: "text" } });
        out.textAnyMime = tm2.default;

        // Failed JSON MIME import must NOT poison subsequent JS import of same URL.
        const sharedUrl = "data:text/javascript,export%20default%2042;";
        out.badJsonErr = await import(sharedUrl, { with: { type: "json" } })
            .then(() => "OK", e => e.name);
        const jsMod = await import(sharedUrl);
        out.jsAfterFailedJson = jsMod.default;

        // Unsupported import attribute key throws TypeError even with invalid type value.
        out.badAttrErr = await import(sharedUrl, { with: { foo: "bar", type: "nope" } })
            .then(() => "OK", e => String(e));

        // Bad specifier throws specifier error BEFORE unsupported attribute key error.
        out.badSpecErr = await import("bare-unmapped-specifier", { with: { foo: "bar", type: "nope" } })
            .then(() => "OK", e => String(e));
        "##,
    )
    .await;

    assert_eq!(res["textBom"], "hello text", "res: {res}");
    assert_eq!(res["textAnyMime"], "raw-bytes", "res: {res}");
    assert_eq!(res["badJsonErr"], "TypeError", "res: {res}");
    assert_eq!(res["jsAfterFailedJson"], 42, "res: {res}");
    assert!(
        res["badAttrErr"]
            .as_str()
            .unwrap_or("")
            .contains("Import attribute \"foo\" is not supported"),
        "expected unsupported attribute error first, got {res}"
    );
    assert!(
        !res["badSpecErr"]
            .as_str()
            .unwrap_or("")
            .contains("Import attribute"),
        "expected specifier error before attribute error, got {res}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn phase7a_cluster3_and_9_dom_accessors_and_quirks() {
    // Standards mode tests.
    let mut rt_std = setup_runtime(
        "<!DOCTYPE html><html><head><title>  Hello\t\n\x0C\r  World  </title></head><body>\
         <object id='objOnly'></object>\
         <img id='imgWithName' name='imgNm'>\
         <img id='imgNoName'>\
         <embed id='embIdOnly' name='embNm'>\
         <a id='lnk1' href='/x'>x</a><a id='lnkNoHref'>y</a>\
         </body></html>",
    );
    let std_res = eval_json(
        &mut rt_std,
        r##"
        out.compatMode = document.compatMode;
        out.scrollingIsRoot = document.scrollingElement === document.documentElement;
        out.headTag = document.head && document.head.tagName;

        // Named properties HTML §3.1.2
        out.objId = document.objOnly === document.getElementById("objOnly");
        out.imgIdWithName = document.imgWithName === document.getElementById("imgWithName");
        out.imgName = document.imgNm === document.getElementById("imgWithName");
        out.imgIdNoName = document.imgNoName === undefined;
        out.embIdExcluded = document.embIdOnly === undefined;
        out.embName = document.embNm === document.getElementById("embIdOnly");

        // Live document.title
        out.titleInit = document.title;
        const tEl = document.querySelector("title");
        tEl.appendChild(document.createTextNode("  More\nText "));
        out.titleMultiText = document.title;
        document.title = "  New\tTitle  ";
        out.titleAfterSet = document.title;

        // Live collections & HTML-namespace filtering
        const forms = document.forms;
        const images = document.images;
        const links = document.links;
        const scripts = document.scripts;
        const byName = document.getElementsByName("dynName");
        out.linksInit = links.length;
        out.formsInit = forms.length;
        out.byNameInit = byName.length;

        const f = document.createElement("form");
        f.setAttribute("name", "dynName");
        document.body.appendChild(f);
        const svgForm = document.createElementNS("http://www.w3.org/2000/svg", "form");
        svgForm.setAttribute("name", "dynName");
        document.body.appendChild(svgForm);
        const s = document.createElement("script");
        document.body.appendChild(s);
        const area = document.createElement("area");
        area.setAttribute("href", "#a");
        document.body.appendChild(area);
        const img = document.createElement("img");
        document.body.appendChild(img);

        out.formsLive = forms.length;
        out.imagesLive = images.length;
        out.linksLive = links.length;
        out.scriptsLive = scripts.length;
        out.byNameLive = byName.length;
        "##,
    )
    .await;

    assert_eq!(std_res["compatMode"], "CSS1Compat", "std: {std_res}");
    assert_eq!(std_res["scrollingIsRoot"], true, "std: {std_res}");
    assert_eq!(std_res["headTag"], "HEAD", "std: {std_res}");
    assert_eq!(std_res["objId"], true, "std: {std_res}");
    assert_eq!(std_res["imgIdWithName"], true, "std: {std_res}");
    assert_eq!(std_res["imgName"], true, "std: {std_res}");
    assert_eq!(std_res["imgIdNoName"], true, "std: {std_res}");
    assert_eq!(std_res["embIdExcluded"], true, "std: {std_res}");
    assert_eq!(std_res["embName"], true, "std: {std_res}");
    assert_eq!(std_res["titleInit"], "Hello World", "std: {std_res}");
    assert_eq!(
        std_res["titleMultiText"], "Hello World More Text",
        "std: {std_res}"
    );
    assert_eq!(std_res["titleAfterSet"], "New Title", "std: {std_res}");
    assert_eq!(std_res["linksInit"], 1, "std: {std_res}");
    assert_eq!(std_res["formsInit"], 0, "std: {std_res}");
    assert_eq!(std_res["byNameInit"], 0, "std: {std_res}");
    assert_eq!(std_res["formsLive"], 1, "std: {std_res}");
    assert_eq!(std_res["imagesLive"], 3, "std: {std_res}");
    assert_eq!(std_res["linksLive"], 2, "std: {std_res}");
    assert_eq!(std_res["scriptsLive"], 1, "std: {std_res}");
    assert_eq!(std_res["byNameLive"], 1, "std: {std_res}");

    // Quirks mode tests (no DOCTYPE).
    let mut rt_q = setup_runtime("<html><body><p>quirks</p></body></html>");
    let q_res = eval_json(
        &mut rt_q,
        r##"
        out.compatMode = document.compatMode;
        out.scrollingDefault = document.scrollingElement === document.body;
        document.documentElement.style.overflow = "clip";
        document.body.style.overflow = "scroll";
        out.scrollingPotentiallyScrollable = document.scrollingElement === null;
        "##,
    )
    .await;

    assert_eq!(q_res["compatMode"], "BackCompat", "quirks: {q_res}");
    assert_eq!(q_res["scrollingDefault"], true, "quirks: {q_res}");
    assert_eq!(
        q_res["scrollingPotentiallyScrollable"], true,
        "quirks: {q_res}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn phase7a_cluster4_inner_text_and_outer_text() {
    let mut rt = setup_runtime(
        "<!DOCTYPE html><html><body>\
         <div id='br'>a   <br><br>b</div>\
         <div id='pl' style='white-space: pre-line'>  foo   bar  \n  baz\tqux  </div>\
         <div id='up' style='text-transform: uppercase'><span>hello</span></div>\
         <div id='setTarget'></div>\
         <div id='outerWrap'>pre<span id='ot'>old</span>post</div>\
         </body></html>",
    );
    let res = eval_json(
        &mut rt,
        r##"
        out.brText = document.getElementById("br").innerText;
        out.preLineText = document.getElementById("pl").innerText;
        out.upperInherited = document.getElementById("up").firstElementChild.innerText;

        const st = document.getElementById("setTarget");
        st.innerText = "a\r\nb\rc\nd";
        out.setBrCount = st.querySelectorAll("br").length;
        out.setChildNames = Array.from(st.childNodes).map(n => n.nodeType === 3 ? n.data : n.tagName);

        const ot = document.getElementById("ot");
        ot.outerText = "X\nY";
        const wrap = document.getElementById("outerWrap");
        out.outerNodes = Array.from(wrap.childNodes).map(n => n.nodeType === 3 ? n.data : n.tagName);
        "##,
    )
    .await;

    assert_eq!(res["brText"], "a\n\nb", "res: {res}");
    assert_eq!(res["preLineText"], "foo bar\nbaz qux", "res: {res}");
    assert_eq!(res["upperInherited"], "HELLO", "res: {res}");
    assert_eq!(res["setBrCount"], 3, "res: {res}");
    assert_eq!(
        res["setChildNames"],
        serde_json::json!(["a", "BR", "b", "BR", "c", "BR", "d"]),
        "res: {res}"
    );
    assert_eq!(
        res["outerNodes"],
        serde_json::json!(["preX", "BR", "Ypost"]),
        "res: {res}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn phase7a_cluster5_css_lang_and_checked_historical() {
    let mut rt = setup_runtime(
        "<!DOCTYPE html><html><head><meta http-equiv='Content-Language' content='es'></head><body>\
         <div id='fallback'></div>\
         <div id='en' lang='en-US'>\
           <span id='child'></span>\
           <span id='reset' lang=''></span>\
           <div id='shHost'></div>\
         </div>\
         <div id='sing' lang='en-x-US'></div>\
         <div id='latn' lang='fr-Latn-US'></div>\
         <svg><g id='svgLang' lang='de'></g></svg>\
         <menuitem id='mi' checked></menuitem>\
         <input id='cb' type='checkbox' checked>\
         </body></html>",
    );
    let res = eval_json(
        &mut rt,
        r##"
        const fb = document.getElementById("fallback");
        const en = document.getElementById("en");
        const child = document.getElementById("child");
        const reset = document.getElementById("reset");
        const sing = document.getElementById("sing");
        const latn = document.getElementById("latn");
        const svgG = document.getElementById("svgLang");
        const shHost = document.getElementById("shHost");
        const sr = shHost.attachShadow({ mode: "open" });
        const shInner = document.createElement("span");
        sr.appendChild(shInner);

        out.metaFallback = fb.matches(":lang(es)");
        out.enMatches = en.matches(":lang(en)") && en.matches(":lang(en-us)");
        out.enNotEnglish = !en.matches(":lang(english)");
        out.childInherited = child.matches(":lang(en)");
        out.resetClears = !reset.matches(":lang(en)") && !reset.matches(":lang(es)");
        out.wildcardMatches = en.matches(':lang("*-US")') && latn.matches(':lang("*-US")');
        out.singletonBarrier = !sing.matches(':lang("*-US")');
        out.commaList = latn.matches(":lang(de, fr)") && en.matches(":lang(de, en)");
        out.svgIgnoresUnnsLang = !svgG.matches(":lang(de)");
        out.shadowInheritsLang = shInner.matches(":lang(en)");

        // :checked historical: must NOT match <menuitem checked>
        out.menuitemNotChecked = !document.getElementById("mi").matches(":checked");
        out.checkboxChecked = document.getElementById("cb").matches(":checked");
        "##,
    )
    .await;

    for key in [
        "metaFallback",
        "enMatches",
        "enNotEnglish",
        "childInherited",
        "resetClears",
        "wildcardMatches",
        "singletonBarrier",
        "commaList",
        "svgIgnoresUnnsLang",
        "shadowInheritsLang",
        "menuitemNotChecked",
        "checkboxChecked",
    ] {
        assert_eq!(res[key], true, "failed {key} in {res}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn phase7a_cluster6_reflected_attributes() {
    let mut rt = setup_runtime(
        "<!DOCTYPE html><html><body>\
         <ol id='ol' start='-0'></ol>\
         <div id='d' title='real'></div>\
         <input id='inp' maxlength='\u{000b}5'>\
         <textarea id='ta' rows='\u{000b}9'></textarea>\
         <canvas id='cv' width='\u{000b}50'></canvas>\
         <link id='lk'>\
         <data id='dt' value='42'>forty-two</data>\
         </body></html>",
    );
    let res = eval_json(
        &mut rt,
        r##"
        // -0 normalized to +0
        const ol = document.getElementById("ol");
        out.olStartPosZero = Object.is(ol.start, 0);

        // Overridden getAttribute does not hijack reflection
        const d = document.getElementById("d");
        d.getAttribute = () => "hijacked";
        out.overrideBypass = d.title === "real";

        // \v (U+000B) is NOT stripped as ASCII whitespace
        out.inpMaxLen = document.getElementById("inp").maxLength;
        out.taRows = document.getElementById("ta").rows;
        const cv = document.getElementById("cv");
        out.cvVertTabWidth = cv.width;
        cv.width = 0x80000000;
        cv.height = 0x80000000;
        out.cvOverflowW = cv.width;
        out.cvOverflowH = cv.height;

        // HTMLLinkElement.as full Fetch destinations
        const lk = document.getElementById("lk");
        const dests = ["audio", "audioworklet", "document", "embed", "fetch", "font", "json", "manifest", "report", "script", "style", "video", "webidentity", "worker", "xslt"];
        out.linkAsOk = dests.every(v => { lk.as = v; return lk.as === v; });
        lk.as = "not-a-destination";
        out.linkAsInvalid = lk.as;

        // HTMLDataElement.value
        const dt = document.getElementById("dt");
        out.dataValGet = dt.value;
        dt.value = "99";
        out.dataValSet = dt.getAttribute("value");
        "##,
    )
    .await;

    assert_eq!(res["olStartPosZero"], true, "res: {res}");
    assert_eq!(res["overrideBypass"], true, "res: {res}");
    assert_eq!(res["inpMaxLen"], -1, "res: {res}");
    assert_eq!(res["taRows"], 2, "res: {res}");
    assert_eq!(res["cvVertTabWidth"], 300, "res: {res}");
    assert_eq!(res["cvOverflowW"], 300, "res: {res}");
    assert_eq!(res["cvOverflowH"], 150, "res: {res}");
    assert_eq!(res["linkAsOk"], true, "res: {res}");
    assert_eq!(res["linkAsInvalid"], "", "res: {res}");
    assert_eq!(res["dataValGet"], "42", "res: {res}");
    assert_eq!(res["dataValSet"], "99", "res: {res}");
}

#[tokio::test(flavor = "current_thread")]
async fn phase7a_cluster8_show_picker_and_textfieldselection() {
    let mut rt = setup_runtime(
        "<!DOCTYPE html><html><body>\
         <input id='inpDis' disabled>\
         <input id='inpRo' type='text' readonly>\
         <input id='inpCbRo' type='checkbox' readonly>\
         <input id='inpOk' type='text'>\
         <select id='selDis' disabled><option>1</option></select>\
         <select id='selNone' style='display:none'><option>1</option></select>\
         <div style='content-visibility:hidden'><select id='selCv'><option>1</option></select></div>\
         <select id='selOk'><option>1</option></select>\
         <textarea id='ta'>abcdef</textarea>\
         </body></html>",
    );
    let res = eval_json(
        &mut rt,
        r##"
        const tryName = fn => { try { fn(); return "OK"; } catch (e) { return e.name; } };

        out.inpDis = tryName(() => document.getElementById("inpDis").showPicker());
        out.selDis = tryName(() => document.getElementById("selDis").showPicker());
        out.inpNoGesture = tryName(() => document.getElementById("inpOk").showPicker());
        out.selNoGesture = tryName(() => document.getElementById("selOk").showPicker());

        // Grant user activation: readonly text throws InvalidStateError and preserves activation.
        navigator.userActivation._hasBeenActive = true;
        navigator.userActivation._isActive = true;
        out.inpRo = tryName(() => document.getElementById("inpRo").showPicker());
        out.roKeptActive = navigator.userActivation.isActive;

        // Readonly checkbox succeeds and consumes activation without focusing.
        out.cbRoOk = tryName(() => document.getElementById("inpCbRo").showPicker());
        out.cbConsumed = !navigator.userActivation.isActive;
        out.cbNotFocused = document.activeElement !== document.getElementById("inpCbRo");

        // Unrendered / content-visibility:hidden select throws NotSupportedError.
        navigator.userActivation._isActive = true;
        out.selDisplayNone = tryName(() => document.getElementById("selNone").showPicker());
        navigator.userActivation._isActive = true;
        out.selCvHidden = tryName(() => document.getElementById("selCv").showPicker());

        // Visible select with gesture succeeds, consumes activation, does not focus.
        navigator.userActivation._isActive = true;
        out.selOk = tryName(() => document.getElementById("selOk").showPicker());
        out.selConsumed = !navigator.userActivation.isActive;
        out.selNotFocused = document.activeElement !== document.getElementById("selOk");

        // textfieldselection 5-type allowlist + selectionDirection guards
        const allowTypes = ["text", "search", "url", "tel", "password", "unknown-type"];
        const denyTypes = ["email", "number", "date", "week", "month", "hidden", "checkbox", "radio", "range", "color", "file", "submit", "button"];
        out.allowOk = allowTypes.every(t => {
            const i = document.createElement("input");
            i.setAttribute("type", t);
            i.value = "hello";
            return i.selectionStart === 5 && i.selectionDirection === "none";
        });
        out.denyOk = denyTypes.every(t => {
            const i = document.createElement("input");
            i.setAttribute("type", t);
            const setDirErr = tryName(() => { i.selectionDirection = "forward"; });
            return i.selectionStart === null && i.selectionEnd === null
                && i.selectionDirection === null && setDirErr === "InvalidStateError";
        });

        // Setting .value to same value preserves selection; different value resets selectionDirection to "none".
        const inp = document.getElementById("inpOk");
        inp.value = "abcdef";
        inp.setSelectionRange(1, 3, "backward");
        inp.value = "abcdef";
        out.inpSameKeep = [inp.selectionStart, inp.selectionEnd, inp.selectionDirection];
        inp.value = "abc\ndef"; // sanitizes to "abcdef"
        out.inpSanitizedKeep = [inp.selectionStart, inp.selectionEnd, inp.selectionDirection];
        inp.value = "xyz";
        out.inpDiffReset = [inp.selectionStart, inp.selectionEnd, inp.selectionDirection];

        const ta = document.getElementById("ta");
        ta.setSelectionRange(1, 4, "backward");
        ta.value = "abcdef";
        out.taSameKeep = [ta.selectionStart, ta.selectionEnd, ta.selectionDirection];
        ta.value = "new";
        out.taDiffReset = [ta.selectionStart, ta.selectionEnd, ta.selectionDirection];
        "##,
    )
    .await;

    assert_eq!(res["inpDis"], "InvalidStateError", "res: {res}");
    assert_eq!(res["selDis"], "InvalidStateError", "res: {res}");
    assert_eq!(res["inpNoGesture"], "NotAllowedError", "res: {res}");
    assert_eq!(res["selNoGesture"], "NotAllowedError", "res: {res}");
    assert_eq!(res["inpRo"], "InvalidStateError", "res: {res}");
    assert_eq!(res["roKeptActive"], true, "res: {res}");
    assert_eq!(res["cbRoOk"], "OK", "res: {res}");
    assert_eq!(res["cbConsumed"], true, "res: {res}");
    assert_eq!(res["cbNotFocused"], true, "res: {res}");
    assert_eq!(res["selDisplayNone"], "NotSupportedError", "res: {res}");
    assert_eq!(res["selCvHidden"], "NotSupportedError", "res: {res}");
    assert_eq!(res["selOk"], "OK", "res: {res}");
    assert_eq!(res["selConsumed"], true, "res: {res}");
    assert_eq!(res["selNotFocused"], true, "res: {res}");
    assert_eq!(res["allowOk"], true, "res: {res}");
    assert_eq!(res["denyOk"], true, "res: {res}");
    assert_eq!(
        res["inpSameKeep"],
        serde_json::json!([1, 3, "backward"]),
        "res: {res}"
    );
    assert_eq!(
        res["inpSanitizedKeep"],
        serde_json::json!([1, 3, "backward"]),
        "res: {res}"
    );
    assert_eq!(
        res["inpDiffReset"],
        serde_json::json!([3, 3, "none"]),
        "res: {res}"
    );
    assert_eq!(
        res["taSameKeep"],
        serde_json::json!([1, 4, "backward"]),
        "res: {res}"
    );
    assert_eq!(
        res["taDiffReset"],
        serde_json::json!([3, 3, "none"]),
        "res: {res}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn phase7a_cluster10_dialog_and_details() {
    let mut rt = setup_runtime(
        "<!DOCTYPE html><html><body>\
         <button id='outerBtn'>outer</button>\
         <dialog id='dlg'>\
           <button id='disBtn' disabled></button>\
           <button id='negBtn' tabindex='-1'></button>\
           <button id='firstBtn'></button>\
           <button id='afBtn' tabindex='-1' autofocus></button>\
         </dialog>\
         <dialog id='emptyDlg'></dialog>\
         <div id='detBox'></div>\
         </body></html>",
    );
    let res = eval_json(
        &mut rt,
        r##"
        const tick = () => new Promise(r => setTimeout(r, 0));

        // 1. Dialog inactive document showModal throws InvalidStateError
        const doc2 = document.implementation.createHTMLDocument();
        const inactDlg = doc2.createElement("dialog");
        doc2.body.appendChild(inactDlg);
        out.inactiveShowModal = (() => {
            try { inactDlg.showModal(); return "OK"; } catch (e) { return e.name; }
        })();

        // 2. Dialog focusing steps & restore + trusted events
        const outerBtn = document.getElementById("outerBtn");
        const dlg = document.getElementById("dlg");
        const afBtn = document.getElementById("afBtn");
        const firstBtn = document.getElementById("firstBtn");
        const trustedFlags = {};
        dlg.addEventListener("beforetoggle", e => { trustedFlags.beforetoggle = e.isTrusted; });
        dlg.addEventListener("toggle", e => { trustedFlags.toggle = e.isTrusted; });
        dlg.addEventListener("cancel", e => { trustedFlags.cancel = e.isTrusted; });
        dlg.addEventListener("close", e => { trustedFlags.close = e.isTrusted; });

        outerBtn.focus();
        dlg.showModal();
        out.focusAutofocus = document.activeElement === afBtn;
        dlg.requestClose("done");
        out.restoredFocus = document.activeElement === outerBtn;
        await tick();
        out.dialogTrusted = trustedFlags;

        // Removing autofocus falls back to first keyboard-focusable descendant (skips tabindex=-1 & disabled)
        afBtn.remove();
        dlg.show();
        out.focusFirstSeq = document.activeElement === firstBtn;
        dlg.close();

        // Empty dialog focuses itself
        const emptyDlg = document.getElementById("emptyDlg");
        emptyDlg.showModal();
        out.focusSelf = document.activeElement === emptyDlg;
        emptyDlg.close();

        // Coalesced toggle events on rapid show() -> close()
        const toggles = [];
        emptyDlg.addEventListener("toggle", e => toggles.push([e.oldState, e.newState]));
        await tick();
        toggles.length = 0;
        emptyDlg.show();
        emptyDlg.close();
        await tick();
        out.coalescedToggles = toggles;

        // Disconnected requestClose is no-op
        const detDlg = document.createElement("dialog");
        detDlg.setAttribute("open", "");
        let detCancel = false;
        detDlg.addEventListener("cancel", () => { detCancel = true; });
        detDlg.requestClose();
        out.detachedReqCloseNoop = detDlg.open === true && !detCancel;

        // 3. <details> trusted toggle + mutual exclusivity on setAttribute("open"), setAttribute("name"), DocumentFragment, innerHTML
        const box = document.getElementById("detBox");
        box.innerHTML = `<details id="d1" name="g" open></details><details id="d2" name="g" open></details><details id="d3" name="other" open></details>`;
        const d1 = document.getElementById("d1");
        const d2 = document.getElementById("d2");
        const d3 = document.getElementById("d3");
        out.innerHtmlExcl = [d1.open, d2.open, d3.open];

        let detTrusted = null;
        d2.addEventListener("toggle", e => { detTrusted = e.isTrusted; });
        d2.setAttribute("open", "");
        out.setAttrOpenExcl = [d1.open, d2.open];
        d3.setAttribute("name", "g");
        out.setAttrNameClosesSelf = [d2.open, d3.open];

        const frag = document.createDocumentFragment();
        const f1 = document.createElement("details");
        f1.setAttribute("name", "fg");
        f1.setAttribute("open", "");
        const f2 = document.createElement("details");
        f2.setAttribute("name", "fg");
        f2.setAttribute("open", "");
        frag.appendChild(f1);
        frag.appendChild(f2);
        box.appendChild(frag);
        out.fragExcl = [f1.open, f2.open];

        await tick();
        out.detailsTrusted = detTrusted;
        "##,
    )
    .await;

    assert_eq!(res["inactiveShowModal"], "InvalidStateError", "res: {res}");
    assert_eq!(res["focusAutofocus"], true, "res: {res}");
    assert_eq!(res["restoredFocus"], true, "res: {res}");
    assert_eq!(
        res["dialogTrusted"],
        serde_json::json!({ "beforetoggle": true, "toggle": true, "cancel": true, "close": true }),
        "res: {res}"
    );
    assert_eq!(res["focusFirstSeq"], true, "res: {res}");
    assert_eq!(res["focusSelf"], true, "res: {res}");
    assert_eq!(
        res["coalescedToggles"],
        serde_json::json!([["closed", "closed"]]),
        "res: {res}"
    );
    assert_eq!(res["detachedReqCloseNoop"], true, "res: {res}");
    assert_eq!(
        res["innerHtmlExcl"],
        serde_json::json!([true, false, true]),
        "res: {res}"
    );
    assert_eq!(
        res["setAttrOpenExcl"],
        serde_json::json!([false, true]),
        "res: {res}"
    );
    assert_eq!(
        res["setAttrNameClosesSelf"],
        serde_json::json!([true, false]),
        "res: {res}"
    );
    assert_eq!(
        res["fragExcl"],
        serde_json::json!([true, false]),
        "res: {res}"
    );
    assert_eq!(res["detailsTrusted"], true, "res: {res}");
}

#[tokio::test(flavor = "current_thread")]
async fn phase7a_cluster13_forms_submission_and_controls() {
    let mut rt = setup_runtime(
        "<!DOCTYPE html><html><body>\
         <form id='f1'>\
           <input id='reqIn'>\
           <input id='sub1' type='submit'>\
         </form>\
         <form id='f2' accept-charset='iso-8859-1'>\
           <input type='hidden' name='_charset_'>\
           <input type='text' name='u' dirname='u.dir' dir='auto' value='\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}'>\
           <div dir='rtl'><textarea name='c' dirname='c.dir'>hello</textarea></div>\
           <input type='checkbox' name='cb' dirname='cb.dir' checked>\
           <input id='f2Sub' type='submit' name='go' dirname='go.dir' value='Go'>\
         </form>\
         <form id='f3'>\
           <button id='bCmd' command='--foo'></button>\
           <button id='bCmdFor' commandfor='x'></button>\
           <button id='bExpSub' command='--foo' type='submit'></button>\
           <select id='selBtnWrap'><button id='bInSel'></button></select>\
         </form>\
         <select id='selMult' multiple>\
           <option id='oDis' disabled>dis</option>\
           <option id='oOk'>ok</option>\
         </select>\
         </body></html>",
    );
    let res = eval_json(
        &mut rt,
        r##"
        // 1. requestSubmit re-entrancy guard (_firingSubmissionEvents)
        const f1 = document.getElementById("f1");
        const reqIn = document.getElementById("reqIn");
        const sub1 = document.getElementById("sub1");
        let invalidCount = 0;
        reqIn.addEventListener("invalid", () => { invalidCount++; });
        f1.addEventListener("submit", e => {
            e.preventDefault();
            reqIn.required = true;
            f1.requestSubmit(sub1);
        });
        f1.requestSubmit(sub1);
        out.reentrantInvalidCount = invalidCount;

        // 2. form.reset() fires trusted reset event
        let resetTrusted = null;
        f1.addEventListener("reset", e => { resetTrusted = e.isTrusted; });
        f1.reset();
        out.resetTrusted = resetTrusted;

        // 3. FormData dirname + _charset_
        const f2 = document.getElementById("f2");
        const f2Sub = document.getElementById("f2Sub");
        const fd = new FormData(f2, f2Sub);
        out.fdCharset = fd.get("_charset_");
        out.fdRtlAuto = fd.get("u.dir");
        out.fdRtlInherited = fd.get("c.dir");
        out.fdSubDir = fd.get("go.dir");
        out.fdCheckboxNoDir = fd.has("cb.dir");

        // 4. button[command] / button[commandfor] / <select><button> default type "button"
        const f3 = document.getElementById("f3");
        const bCmd = document.getElementById("bCmd");
        const bCmdFor = document.getElementById("bCmdFor");
        const bExpSub = document.getElementById("bExpSub");
        const bInSel = document.getElementById("bInSel");
        out.btnTypes = [bCmd.type, bCmdFor.type, bExpSub.type, bInSel.type];

        let f3Submits = 0;
        f3.addEventListener("submit", e => { e.preventDefault(); f3Submits++; });
        bCmd.click();
        bCmdFor.click();
        out.submitsAfterCmdClicks = f3Submits;
        bExpSub.click();
        out.submitsAfterExplicitClick = f3Submits;

        // 5. select removing multiple when 0 selected picks first non-disabled option
        const selMult = document.getElementById("selMult");
        selMult.selectedIndex = -1;
        out.selBeforeRemove = selMult.selectedIndex;
        selMult.multiple = false;
        out.selAfterRemove = selMult.selectedIndex;
        "##,
    )
    .await;

    assert_eq!(res["reentrantInvalidCount"], 0, "res: {res}");
    assert_eq!(res["resetTrusted"], true, "res: {res}");
    assert_eq!(res["fdCharset"], "UTF-8", "res: {res}");
    assert_eq!(res["fdRtlAuto"], "rtl", "res: {res}");
    assert_eq!(res["fdRtlInherited"], "rtl", "res: {res}");
    assert_eq!(res["fdSubDir"], "ltr", "res: {res}");
    assert_eq!(res["fdCheckboxNoDir"], false, "res: {res}");
    assert_eq!(
        res["btnTypes"],
        serde_json::json!(["button", "button", "submit", "button"]),
        "res: {res}"
    );
    assert_eq!(res["submitsAfterCmdClicks"], 0, "res: {res}");
    assert_eq!(res["submitsAfterExplicitClick"], 1, "res: {res}");
    assert_eq!(res["selBeforeRemove"], -1, "res: {res}");
    assert_eq!(res["selAfterRemove"], 1, "res: {res}");
}
