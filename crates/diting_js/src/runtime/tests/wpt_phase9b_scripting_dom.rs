//! Phase 9B regression tests: Scripting-1 (`moving-between-documents`, iframe
//! uncaught error routing, iframe module import attributes), dynamic `import()`
//! (`blob:` sync snapshot, JSON `SyntaxError`, active-script `{base_url, nonce}`),
//! `showPicker()`/`userActivation`/`content-visibility`, `window.event`,
//! XML `cloneNode` base URL & `createProcessingInstruction`, Forms/`<select>`,
//! `<dialog>` modal inertness, and `<details>` activation/fragment auto-expand.

use super::common::setup_runtime;
use crate::runtime::JsRuntime;

fn eval_json(rt: &mut JsRuntime, body: &str) -> serde_json::Value {
    let wrapped =
        format!("(() => {{ const out = {{}};\n{body}\nreturn JSON.stringify(out);\n}})()");
    let v = rt.evaluate_privileged(&wrapped).expect("eval_json failed");
    let s = v
        .as_str()
        .unwrap_or_else(|| panic!("eval_json expected string, got {v:?}"));
    serde_json::from_str(s).expect("eval_json valid JSON")
}

async fn eval_json_async(rt: &mut JsRuntime, body: &str) -> serde_json::Value {
    let wrapped =
        format!("async () => {{ const out = {{}};\n{body}\nreturn JSON.stringify(out);\n}}");
    let info = rt
        .call_function_on_remote(&wrapped, None, &[], true, true)
        .await
        .expect("eval_json_async failed");
    let s = info
        .value
        .as_ref()
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| panic!("eval_json_async expected string, got {info:?}"));
    serde_json::from_str(s).expect("eval_json_async valid JSON")
}

#[tokio::test(flavor = "current_thread")]
async fn wpt_phase9b_moving_between_documents_and_iframe_uncaught_errors() {
    let mut rt = setup_runtime("<!DOCTYPE html><html><body></body></html>");
    rt.set_url("https://example.test/page.html");

    rt.execute_script(
        "<setup>",
        r#"
        window.__topErrors = [];
        window.__topOnError = 0;
        window.addEventListener("error", (e) => { window.__topErrors.push(String(e.message || e.error)); });
        window.onerror = () => { window.__topOnError++; };

        // 1. Iframe inline parse error (SyntaxError) must report ONLY on iframe window, never top window.
        window.__iframeErrCount = 0;
        window.__iframeErrIsSyntax = false;
        window.__iframeOnErrorCalled = 0;
        const f1 = document.createElement("iframe");
        f1.srcdoc = `<!DOCTYPE html><script>
            window.addEventListener("error", (e) => {
                parent.__iframeErrCount++;
                parent.__iframeErrIsSyntax = e.error instanceof SyntaxError || String(e.message).includes("SyntaxError");
            });
            window.onerror = () => { parent.__iframeOnErrorCalled++; };
        </script><script>function (</script>`;
        document.body.appendChild(f1);

        // 2. Iframe module error must also stay inside iframe window.
        window.__iframeModErrCount = 0;
        const f2 = document.createElement("iframe");
        f2.srcdoc = `<!DOCTYPE html><script>
            window.addEventListener("error", () => { parent.__iframeModErrCount++; });
        </script><script type="module">throw new RangeError("mod boom");</script>`;
        document.body.appendChild(f2);

        // 3. Cross-document move stamps _ditingMovedDoc on prepared scripts (and stays aborted if moved back).
        const f3 = document.createElement("iframe");
        f3.srcdoc = `<!DOCTYPE html><body></body>`;
        document.body.appendChild(f3);
        const sMove = document.createElement("script");
        sMove._ditingPrepDoc = document;
        document.body.appendChild(sMove);
        f3.contentDocument.body.appendChild(sMove);
        window.__movedFlagAfterAdopt = !!sMove._ditingMovedDoc;
        document.body.appendChild(sMove);
        window.__movedFlagAfterMoveBack = !!sMove._ditingMovedDoc;
        "#,
    )
    .expect("setup ok");

    rt.run_event_loop_until_idle(500).await;

    let res = eval_json(
        &mut rt,
        r#"
        out.topErrors = window.__topErrors.length;
        out.topOnError = window.__topOnError;
        out.iframeErrCount = window.__iframeErrCount;
        out.iframeErrIsSyntax = window.__iframeErrIsSyntax;
        out.iframeOnErrorCalled = window.__iframeOnErrorCalled;
        out.iframeModErrCount = window.__iframeModErrCount;
        out.movedFlagAfterAdopt = window.__movedFlagAfterAdopt;
        out.movedFlagAfterMoveBack = window.__movedFlagAfterMoveBack;
        "#,
    );
    assert_eq!(
        res["topErrors"], 0,
        "top window must not receive iframe errors: {res}"
    );
    assert_eq!(
        res["topOnError"], 0,
        "top window.onerror must not fire: {res}"
    );
    assert!(
        res["iframeErrCount"].as_u64().unwrap_or(0) >= 1,
        "iframe error event must fire: {res}"
    );
    assert_eq!(
        res["iframeErrIsSyntax"], true,
        "SyntaxError expected: {res}"
    );
    assert!(
        res["iframeOnErrorCalled"].as_u64().unwrap_or(0) >= 1,
        "iframe window.onerror must fire: {res}"
    );
    assert!(
        res["iframeModErrCount"].as_u64().unwrap_or(0) >= 1,
        "iframe module error must fire on iframe window: {res}"
    );
    assert_eq!(res["movedFlagAfterAdopt"], true);
    assert_eq!(res["movedFlagAfterMoveBack"], true);
}

#[tokio::test(flavor = "current_thread")]
async fn wpt_phase9b_iframe_module_import_attributes_css_json_text() {
    let mut rt = setup_runtime("<!DOCTYPE html><html><body></body></html>");
    rt.set_url("https://example.test/page.html");

    rt.execute_script(
        "<setup>",
        r#"
        window.__attrRes = {};
        window.__topErrs = 0;
        window.addEventListener("error", () => { window.__topErrs++; });

        const f = document.createElement("iframe");
        f.srcdoc = `<!DOCTYPE html>
            <script type="module">
                import sheet from "data:text/css,body%7Bcolor%3Ared%7D" with { type: "css" };
                import data from "data:application/json,%7B%22n%22%3A42%7D" with { type: "json" };
                import txt from "data:text/plain,hello%20text" with { type: "text" };
                const dynJson = await import("data:application/json,%5B1%2C2%2C3%5D", { with: { type: "json" } });
                let badJsonName = "";
                try {
                    await import("data:application/json,%7Bbad", { with: { type: "json" } });
                } catch (e) {
                    badJsonName = e.name;
                }
                parent.__attrRes = {
                    isSheet: sheet instanceof CSSStyleSheet,
                    ruleCount: sheet.cssRules.length,
                    jsonVal: data.n,
                    textVal: txt,
                    dynLen: dynJson.default.length,
                    badJsonName,
                };
            </script>
            <script type="module" onerror="parent.__cssNoAttrError = true">
                import "data:text/css,body%7Bcolor%3Ablue%7D";
            </script>`;
        document.body.appendChild(f);
        "#,
    )
    .expect("setup ok");

    rt.run_event_loop_until_idle(500).await;

    let res = eval_json(
        &mut rt,
        r#"
        out.attr = window.__attrRes;
        out.cssNoAttrError = !!window.__cssNoAttrError;
        out.topErrs = window.__topErrs;
        "#,
    );
    assert_eq!(res["attr"]["isSheet"], true, "res={res}");
    assert!(
        res["attr"]["ruleCount"].as_u64().unwrap_or(0) >= 1,
        "CSS rules parsed: {res}"
    );
    assert_eq!(res["attr"]["jsonVal"], 42);
    assert_eq!(res["attr"]["textVal"], "hello text");
    assert_eq!(res["attr"]["dynLen"], 3);
    assert_eq!(res["attr"]["badJsonName"], "SyntaxError");
    assert_eq!(
        res["cssNoAttrError"], true,
        "missing CSS type attr fires script error: {res}"
    );
    assert_eq!(res["topErrs"], 0);
}

#[tokio::test(flavor = "current_thread")]
async fn wpt_phase9b_dynamic_import_blob_revoke_json_syntax_and_csp_nonce() {
    let mut rt = setup_runtime("<!DOCTYPE html><html><body></body></html>");
    rt.set_url("https://example.test/dir/page.html");

    rt.execute_script(
        "<run>",
        r#"
        window.__dynRes = {};
        (async () => {
            // 1. Synchronous blob: snapshot survives immediate URL.revokeObjectURL on next line.
            const u1 = URL.createObjectURL(new Blob(["export const answer = 77;"], { type: "text/javascript" }));
            const p1 = import(u1);
            URL.revokeObjectURL(u1);
            const m1 = await p1;
            window.__dynRes.revokedAfterImport = m1.answer;

            // 2. Revoking BEFORE import() still rejects with TypeError.
            const u2 = URL.createObjectURL(new Blob(["export const x = 1;"], { type: "text/javascript" }));
            URL.revokeObjectURL(u2);
            try {
                await import(u2);
                window.__dynRes.revokedBeforeErr = "unexpected-ok";
            } catch (e) {
                window.__dynRes.revokedBeforeErr = e.name;
            }

            // 3. Invalid JSON module rejects with genuine SyntaxError.
            try {
                await import("data:application/json,%7Bnot-json", { with: { type: "json" } });
                window.__dynRes.badJsonErr = "unexpected-ok";
            } catch (e) {
                window.__dynRes.badJsonErr = e instanceof SyntaxError ? "SyntaxError" : e.name;
            }
        })();
        "#,
    )
    .expect("run ok");

    rt.run_event_loop_until_idle(500).await;

    let res = eval_json(&mut rt, "out.r = window.__dynRes;");
    assert_eq!(res["r"]["revokedAfterImport"], 77, "res={res}");
    assert_eq!(res["r"]["revokedBeforeErr"], "TypeError", "res={res}");
    assert_eq!(res["r"]["badJsonErr"], "SyntaxError", "res={res}");

    // 4. Active-script CSP nonce propagation in DitingModuleLoader.
    let mut rt_csp = setup_runtime("<!DOCTYPE html><html><body></body></html>");
    rt_csp.set_url("https://example.test/app/index.html");
    let mut csp = crate::security::CspPolicyList::default();
    csp.add_header_value("script-src 'nonce-secret123'");
    rt_csp.set_csp(csp);
    rt_csp
        .execute_script(
            "<csp-nonce-blocked>",
            r#"
        window.__cspRes = {};
        window.__modUrl = "data:text/javascript,export%20const%20ok%20%3D%201%3B";
        // Without active script nonce -> blocked by CSP.
        window.__pBlocked = import(window.__modUrl).then(() => "ok", () => "blocked");
        "#,
        )
        .expect("csp blocked script ok");
    // With active script nonce pushed -> allowed by CSP.
    rt_csp.push_script_ctx("https://example.test/app/index.html", "secret123");
    rt_csp
        .execute_script(
            "<csp-nonce-allowed>",
            r#"
        window.__pAllowed = import(window.__modUrl).then((m) => m.ok, (e) => "err:" + e.message);
        Promise.all([window.__pBlocked, window.__pAllowed]).then(([b, a]) => {
            window.__cspRes = { blocked: b, allowed: a };
        });
        "#,
        )
        .expect("csp allowed script ok");
    rt_csp.pop_script_ctx();

    rt_csp.run_event_loop_until_idle(500).await;
    let res_csp = eval_json(&mut rt_csp, "out.c = window.__cspRes;");
    assert_eq!(res_csp["c"]["blocked"], "blocked", "res_csp={res_csp}");
    assert_eq!(res_csp["c"]["allowed"], 1, "res_csp={res_csp}");
}

#[tokio::test(flavor = "current_thread")]
async fn wpt_phase9b_show_picker_user_activation_and_content_visibility() {
    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><body>
            <button id="btn">Click</button>
            <div id="wrap" style="content-visibility: hidden">
                <select id="sel"><option>One</option></select>
            </div>
        </body></html>"#,
    );
    rt.set_url("https://example.test/picker.html");

    let res = eval_json(
        &mut rt,
        r#"
        const btn = document.getElementById("btn");
        const wrap = document.getElementById("wrap");
        const sel = document.getElementById("sel");

        // Untrusted click does not trigger user activation.
        btn.dispatchEvent(new MouseEvent("click", { bubbles: true }));
        out.untrustedActive = navigator.userActivation.isActive;

        // Trusted Escape keydown does NOT trigger user activation.
        const esc = new KeyboardEvent("keydown", { key: "Escape", bubbles: true });
        globalThis.__diting_cdp.markTrusted(esc);
        btn.dispatchEvent(esc);
        out.escActive = navigator.userActivation.isActive;

        // Trusted click triggers user activation.
        const clk = new MouseEvent("click", { bubbles: true });
        globalThis.__diting_cdp.markTrusted(clk);
        btn.dispatchEvent(clk);
        out.trustedHasBeenActive = navigator.userActivation.hasBeenActive;
        out.trustedIsActive = navigator.userActivation.isActive;

        // content-visibility: hidden ancestor causes select.showPicker() to throw NotSupportedError.
        try {
            sel.showPicker();
            out.cvHiddenErr = "none";
        } catch (e) {
            out.cvHiddenErr = e.name;
        }

        // Changing content-visibility to visible allows showPicker() after fresh activation.
        const clk2 = new MouseEvent("click", { bubbles: true });
        globalThis.__diting_cdp.markTrusted(clk2);
        btn.dispatchEvent(clk2);
        wrap.style.contentVisibility = "visible";
        try {
            sel.showPicker();
            out.cvVisibleErr = "none";
        } catch (e) {
            out.cvVisibleErr = e.name;
        }
        "#,
    );
    assert_eq!(res["untrustedActive"], false, "res={res}");
    assert_eq!(res["escActive"], false, "res={res}");
    assert_eq!(res["trustedHasBeenActive"], true, "res={res}");
    assert_eq!(res["trustedIsActive"], true, "res={res}");
    assert_eq!(res["cvHiddenErr"], "NotSupportedError", "res={res}");
    assert_eq!(res["cvVisibleErr"], "none", "res={res}");
}

#[tokio::test(flavor = "current_thread")]
async fn wpt_phase9b_event_global_shadow_onerror_and_beforeunload_coercion() {
    let mut rt = setup_runtime("<!DOCTYPE html><html><body></body></html>");
    rt.set_url("https://example.test/ev.html");

    rt.execute_script(
        "<run>",
        r#"
        // 1. Composed bubbling ErrorEvent inside shadow tree fires window.onerror with window.event set,
        // while listener inside shadow tree sees window.event === undefined.
        const host = document.createElement("div");
        const root = host.attachShadow({ mode: "open" });
        document.body.appendChild(host);
        const span = document.createElement("span");
        root.appendChild(span);

        window.__shadowWinEv = "unset";
        span.addEventListener("error", () => { window.__shadowWinEv = typeof window.event; });
        window.__onErrCalled = false;
        window.__onErrWinEvType = null;
        window.onerror = () => {
            window.__onErrCalled = true;
            window.__onErrWinEvType = window.event ? window.event.type : null;
        };
        span.dispatchEvent(new ErrorEvent("error", { composed: true, bubbles: true }));

        // 2. beforeunload return value coercion sees window.event === beforeunload event.
        window.__beforeUnloadEvType = null;
        const ifr = document.createElement("iframe");
        ifr.srcdoc = `<!DOCTYPE html><script>
            window.onbeforeunload = () => ({
                toString() {
                    parent.__beforeUnloadEvType = window.event ? window.event.type : null;
                    return "stay";
                }
            });
        </script>`;
        document.body.appendChild(ifr);
        window.__ifr = ifr;
        "#,
    )
    .expect("run ok");

    rt.run_event_loop_until_idle(300).await;

    rt.execute_script(
        "<nav>",
        r#"window.__ifr.contentWindow.location.href = "about:blank";"#,
    )
    .expect("nav ok");

    let res = eval_json(
        &mut rt,
        r#"
        out.shadowWinEv = window.__shadowWinEv;
        out.onErrCalled = window.__onErrCalled;
        out.onErrWinEvType = window.__onErrWinEvType;
        out.beforeUnloadEvType = window.__beforeUnloadEvType;
        "#,
    );
    assert_eq!(res["shadowWinEv"], "undefined", "res={res}");
    assert_eq!(res["onErrCalled"], true, "res={res}");
    assert_eq!(res["onErrWinEvType"], "error", "res={res}");
    assert_eq!(res["beforeUnloadEvType"], "beforeunload", "res={res}");
}

#[tokio::test(flavor = "current_thread")]
async fn wpt_phase9b_document_clonenode_base_url_xml_and_pi_validation() {
    let mut rt = setup_runtime("<!DOCTYPE html><html><body></body></html>");
    rt.set_url("https://example.test/doc.html");

    let res = eval_json(
        &mut rt,
        r#"
        const BASE = "http://example.com/foo/bar";
        const dp = new DOMParser();

        // 1. XML document ignores non-HTML <base>
        const xmlDoc = dp.parseFromString(`<root><base href="${BASE}"/></root>`, "application/xml");
        out.xmlSrc = xmlDoc.baseURI === xmlDoc.URL;
        out.xmlDeep = xmlDoc.cloneNode(true).baseURI === xmlDoc.URL;
        out.xmlShallow = xmlDoc.cloneNode(false).baseURI === xmlDoc.URL;

        // 2. XHTML document honors HTML-ns <base> on source, deep clone, and shallow clone
        const xhtmlDoc = dp.parseFromString(
            `<html xmlns="http://www.w3.org/1999/xhtml"><head><base href="${BASE}"/></head><body></body></html>`,
            "application/xhtml+xml"
        );
        out.xhtmlSrc = xhtmlDoc.baseURI;
        out.xhtmlDeep = xhtmlDoc.cloneNode(true).baseURI;
        out.xhtmlShallow = xhtmlDoc.cloneNode(false).baseURI;

        // 3. createProcessingInstruction surrogate & astral XML Name validation
        const checkInvalid = (doc, t, d) => {
            try { doc.createProcessingInstruction(t, d); return false; }
            catch (e) { return e.name === "InvalidCharacterError"; }
        };
        const checkValid = (doc, t, d) => {
            const pi = doc.createProcessingInstruction(t, d);
            return pi.target === t && pi.data === d;
        };
        out.htmlInvalidSurrogate = checkInvalid(document, "\uD800", "x");
        out.htmlInvalidF0000 = checkInvalid(document, "\u{F0000}", "x");
        out.htmlInvalidData = checkInvalid(document, "A", "?>");
        out.htmlValidAstral = checkValid(document, "\u{1F600}", "x") && checkValid(document, "\u{EFFFF}", "x");
        out.xmlInvalidSurrogate = checkInvalid(xmlDoc, "\uD800", "x");
        out.xmlValidAstral = checkValid(xmlDoc, "\u{10000}", "x");
        "#,
    );
    assert_eq!(res["xmlSrc"], true, "res={res}");
    assert_eq!(res["xmlDeep"], true, "res={res}");
    assert_eq!(res["xmlShallow"], true, "res={res}");
    assert_eq!(res["xhtmlSrc"], "http://example.com/foo/bar", "res={res}");
    assert_eq!(res["xhtmlDeep"], "http://example.com/foo/bar", "res={res}");
    assert_eq!(
        res["xhtmlShallow"], "http://example.com/foo/bar",
        "res={res}"
    );
    assert_eq!(res["htmlInvalidSurrogate"], true, "res={res}");
    assert_eq!(res["htmlInvalidF0000"], true, "res={res}");
    assert_eq!(res["htmlInvalidData"], true, "res={res}");
    assert_eq!(res["htmlValidAstral"], true, "res={res}");
    assert_eq!(res["xmlInvalidSurrogate"], true, "res={res}");
    assert_eq!(res["xmlValidAstral"], true, "res={res}");
}

#[tokio::test(flavor = "current_thread")]
async fn wpt_phase9b_forms_submitevent_valueasnumber_time_list_charset_wrap_and_select() {
    let mut rt = setup_runtime("<!DOCTYPE html><html><body></body></html>");
    rt.set_url("https://example.test/forms.html");

    let res = eval_json(
        &mut rt,
        r#"
        // 1. SubmitEvent in shadow tree has composed === true and keeps submitter.
        const host = document.createElement("div");
        document.body.appendChild(host);
        const sr = host.attachShadow({ mode: "open" });
        const sform = document.createElement("form");
        sform.id = "sf";
        const sbtn = document.createElement("button");
        sbtn.setAttribute("form", "sf");
        sr.append(sform, sbtn);
        let subEv = null;
        sform.addEventListener("submit", (e) => { e.preventDefault(); subEv = e; });
        sbtn.click();
        out.submitComposed = subEv && subEv.composed === true;
        out.submitterKept = subEv && subEv.submitter === sbtn;

        // 2. valueAsNumber = Infinity/-Infinity throws TypeError before InvalidStateError.
        const chk = document.createElement("input");
        chk.type = "checkbox";
        const num = document.createElement("input");
        num.type = "number";
        const errName = (fn) => { try { fn(); return "none"; } catch (e) { return e.name; } };
        out.chkInf = errName(() => { chk.valueAsNumber = Infinity; });
        out.chkNegInf = errName(() => { chk.valueAsNumber = -Infinity; });
        out.chkFive = errName(() => { chk.valueAsNumber = 5; });
        out.numInf = errName(() => { num.valueAsNumber = Infinity; });

        // 3. input[type=time] preserves :00 and fractional seconds (1-3 digits).
        const tm = document.createElement("input");
        tm.type = "time";
        const timeSamples = ["00:00", "00:00:00", "00:00:00.0", "00:00:00.00", "00:00:00.000", "00:00:00.0000", "24:00:00.000"];
        out.timeRes = timeSamples.map((v) => { tm.value = v; return tm.value; });

        // 4. input.list works in detached tree.
        const det = document.createElement("div");
        const dl = document.createElement("datalist");
        dl.id = "my-dl";
        const li = document.createElement("input");
        li.setAttribute("list", "my-dl");
        det.append(dl, li);
        out.detachedListMatch = li.list === dl;

        // 5. <select> multiple removal keeps FIRST selected; value="missing" -> selectedIndex -1;
        // duplicate <option selected> in single-select; DOM insert/remove ask-for-reset.
        const selMult = document.createElement("select");
        selMult.setAttribute("multiple", "");
        const mo1 = document.createElement("option"); mo1.setAttribute("selected", ""); mo1.textContent = "L";
        const mo2 = document.createElement("option"); mo2.setAttribute("selected", ""); mo2.textContent = "M";
        selMult.append(mo1, mo2);
        selMult.removeAttribute("multiple");
        out.multRemovedKeepFirst = mo1.selected === true && mo2.selected === false && selMult.value === "L";

        const selVal = document.createElement("select");
        const vo1 = document.createElement("option"); vo1.value = "a";
        const vo2 = document.createElement("option"); vo2.value = "b";
        selVal.append(vo1, vo2);
        selVal.value = "nonexistent";
        out.missingValIdx = selVal.selectedIndex;

        const selReset = document.createElement("select");
        const ro1 = document.createElement("option"); ro1.value = "1";
        const ro2 = document.createElement("option"); ro2.value = "2";
        selReset.append(ro1, ro2);
        ro2.selected = true;
        ro2.remove();
        out.afterRemoveSelectedIdx = selReset.selectedIndex;
        out.selectedOptionsLen = selReset.selectedOptions.length;
        "#,
    );
    assert_eq!(res["submitComposed"], true, "res={res}");
    assert_eq!(res["submitterKept"], true, "res={res}");
    assert_eq!(res["chkInf"], "TypeError", "res={res}");
    assert_eq!(res["chkNegInf"], "TypeError", "res={res}");
    assert_eq!(res["chkFive"], "InvalidStateError", "res={res}");
    assert_eq!(res["numInf"], "TypeError", "res={res}");
    assert_eq!(
        res["timeRes"],
        serde_json::json!([
            "00:00",
            "00:00:00",
            "00:00:00.0",
            "00:00:00.00",
            "00:00:00.000",
            "",
            ""
        ]),
        "res={res}"
    );
    assert_eq!(res["detachedListMatch"], true, "res={res}");
    assert_eq!(res["multRemovedKeepFirst"], true, "res={res}");
    assert_eq!(res["missingValIdx"], -1, "res={res}");
    assert_eq!(res["afterRemoveSelectedIdx"], 0, "res={res}");
    assert_eq!(res["selectedOptionsLen"], 1, "res={res}");

    // 6. _charset_ ASCII case-insensitivity & <textarea wrap="hard" cols="7"> submission.
    let mut rt_sub = setup_runtime(
        r#"<!DOCTYPE html><html><body>
            <form id="f" method="GET" action="https://example.test/submit">
                <input type="hidden" name="_charset_">
                <input type="hidden" name="_CHARSET_">
                <input type="hidden" name="_ChArSeT_">
                <input type="hidden" name="_charſet_">
                <textarea name="a" wrap="hard" cols="7">hello world</textarea>
                <textarea name="b" wrap="HaRd" cols="7">hello world</textarea>
                <textarea name="c" wrap="soft" cols="7">hello world</textarea>
            </form>
        </body></html>"#,
    );
    rt_sub.set_url("https://example.test/forms.html");
    rt_sub
        .execute_script("<submit>", r#"document.getElementById("f").submit();"#)
        .expect("submit ok");
    let nav_url = rt_sub
        .take_pending_navigation()
        .expect("form GET navigation queued")
        .0;
    let parsed = url::Url::parse(&nav_url).expect("valid submit url");
    let params: std::collections::HashMap<String, String> = parsed
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    assert_eq!(
        params.get("_charset_").map(String::as_str),
        Some("UTF-8"),
        "url={nav_url}"
    );
    assert_eq!(
        params.get("_CHARSET_").map(String::as_str),
        Some("UTF-8"),
        "url={nav_url}"
    );
    assert_eq!(
        params.get("_ChArSeT_").map(String::as_str),
        Some("UTF-8"),
        "url={nav_url}"
    );
    assert_eq!(
        params.get("_char\u{017F}et_").map(String::as_str),
        Some(""),
        "url={nav_url}"
    );
    assert!(
        params.get("a").is_some_and(|v| v.contains("\r\n")),
        "wrap=hard must insert CRLF: {params:?}"
    );
    assert!(
        params.get("b").is_some_and(|v| v.contains("\r\n")),
        "wrap=HaRd must insert CRLF: {params:?}"
    );
    assert!(
        params.get("c").is_some_and(|v| !v.contains("\r\n")),
        "wrap=soft must not insert CRLF: {params:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn wpt_phase9b_dialog_and_details_interactive_semantics() {
    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><body>
            <button id="outside">Outside</button>
            <dialog id="dlg"><button id="inside">Inside</button></dialog>
            <details id="detNoSum">body without summary</details>
            <details id="detFrag"><summary id="sumFrag">S</summary><div id="fragTarget">T</div></details>
        </body></html>"#,
    );
    rt.set_url("https://example.test/interactive.html");

    let res = eval_json(
        &mut rt,
        r##"
        const outside = document.getElementById("outside");
        const dlg = document.getElementById("dlg");
        const inside = document.getElementById("inside");
        const errName = (fn) => { try { fn(); return "none"; } catch (e) { return e.name; } };

        // 1. showModal() when already open as modal is a no-op; show() when modal throws InvalidStateError.
        dlg.showModal();
        out.showModalAgain = errName(() => dlg.showModal());
        out.showWhileModal = errName(() => dlg.show());

        // 2. Modal dialog blocks focus outside, allows focus inside, and removal unblocks outside.
        inside.focus();
        out.focusInside = document.activeElement === inside;
        outside.focus();
        out.blockedOutside = document.activeElement !== outside;
        dlg.remove();
        outside.focus();
        out.unblockedAfterRemove = document.activeElement === outside;

        // 3. showModal() when open non-modally throws InvalidStateError; requestClose() in inactive doc is no-op.
        const dlg2 = document.createElement("dialog");
        document.body.appendChild(dlg2);
        dlg2.show();
        out.showAgain = errName(() => dlg2.show());
        out.showModalWhileNonModal = errName(() => dlg2.showModal());
        const inactiveDoc = document.implementation.createHTMLDocument("inactive");
        const idlg = inactiveDoc.createElement("dialog");
        idlg.setAttribute("open", "");
        inactiveDoc.body.appendChild(idlg);
        idlg.requestClose();
        out.inactiveStillOpen = idlg.hasAttribute("open");

        // 4. Clicking <details> with no <summary> toggles open.
        const detNoSum = document.getElementById("detNoSum");
        out.detBefore = detNoSum.open;
        detNoSum.click();
        out.detAfterClick = detNoSum.open;

        // 5. Fragment hashchange auto-expands closed ancestor <details>.
        const detFrag = document.getElementById("detFrag");
        out.detFragBefore = detFrag.open;
        window.location.hash = "#fragTarget";
        "##,
    );
    assert_eq!(res["showModalAgain"], "none", "res={res}");
    assert_eq!(res["showWhileModal"], "InvalidStateError", "res={res}");
    assert_eq!(res["focusInside"], true, "res={res}");
    assert_eq!(res["blockedOutside"], true, "res={res}");
    assert_eq!(res["unblockedAfterRemove"], true, "res={res}");
    assert_eq!(res["showAgain"], "none", "res={res}");
    assert_eq!(
        res["showModalWhileNonModal"], "InvalidStateError",
        "res={res}"
    );
    assert_eq!(res["inactiveStillOpen"], true, "res={res}");
    assert_eq!(res["detBefore"], false, "res={res}");
    assert_eq!(res["detAfterClick"], true, "res={res}");
    assert_eq!(res["detFragBefore"], false, "res={res}");

    rt.run_event_loop_until_idle(200).await;
    let res2 = eval_json(
        &mut rt,
        r#"out.detFragAfter = document.getElementById("detFrag").open;"#,
    );
    assert_eq!(
        res2["detFragAfter"], true,
        "fragment hashchange must expand details: {res2}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn bf3a_dom_ranges_nodes_cloning_and_shadow_scripts() {
    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><body>
          <div id="host"></div>
          <iframe id="fr" srcdoc="<!DOCTYPE html><base href='sub/'><p>hi</p>"></iframe>
        </body></html>"#,
    );
    let res = eval_json(
        &mut rt,
        r##"
        // 1. Attr.cloneNode()
        const el = document.createElement("div");
        el.setAttribute("data-x", "42");
        const attr = el.getAttributeNode("data-x");
        const attrClone = attr.cloneNode(true);
        out.attrClone = attrClone.nodeType === 2 && attrClone.name === "data-x" && attrClone.value === "42" && attrClone.ownerElement === null;

        // 2. ShadowRoot unwrapping on appendChild
        const shHost = document.createElement("div");
        const sr = shHost.attachShadow({ mode: "open" });
        const p = document.createElement("p");
        sr.appendChild(p);
        const dest = document.createElement("div");
        let srAppendOk = true;
        try { dest.appendChild(sr); } catch (_) { srAppendOk = false; }
        out.srAppendUnwrap = srAppendOk && dest.firstChild === p;

        // 3. getElementsByTagName keeps creation-time HTML-ness across adoption
        const box = document.createElement("div");
        const span = document.createElement("span");
        box.appendChild(span);
        const col = box.getElementsByTagName("SPAN");
        const xmlDoc = document.implementation.createDocument(null, "root");
        xmlDoc.adoptNode(box);
        out.tagHtmlnessPreserved = col.length === 1 && col[0] === span;

        // 4. Document.cloneNode preserves allowDeclarativeShadowRoots & srcdoc baseURI
        const ifr = document.getElementById("fr");
        ifr.srcdoc = "<!DOCTYPE html><base href='sub/'><p>hi</p>";
        const idoc = ifr.contentDocument;
        const cloned = idoc.cloneNode(true);
        out.clonedBaseEndsSub = cloned.baseURI.endsWith("/sub/");

        // 5. XMLDocument.querySelector(":root > dict") + :scope > key
        const plist = new DOMParser().parseFromString(
            `<plist><dict><key id="k1">A</key><array><dict><key id="k2">B</key></dict></array></dict></plist>`,
            "application/xml"
        );
        const dict = plist.querySelector(":root > dict");
        const keys = dict ? dict.querySelectorAll(":scope > key") : [];
        out.xmlRootQuery = Boolean(dict) && keys.length === 1 && keys[0] === plist.getElementById("k1");

        // 6. Shadow-tree <script> runs on post-connection when shadow host connects
        window.__shadowScriptRan = 0;
        const sh2 = document.createElement("div");
        const sr2 = sh2.attachShadow({ mode: "open" });
        const sc = document.createElement("script");
        sc.textContent = "window.__shadowScriptRan += 1;";
        sr2.appendChild(sc);
        const beforeConnect = window.__shadowScriptRan;
        document.body.appendChild(sh2);
        out.shadowScriptPostConnect = beforeConnect === 0 && window.__shadowScriptRan === 1;

        // 7. Customized built-in custom element super() construction
        class MyDiv extends HTMLDivElement {
            constructor() { super(); this.dataset.custom = "yes"; }
        }
        customElements.define("my-custom-div", MyDiv, { extends: "div" });
        const md = new MyDiv();
        out.customBuiltin = md instanceof MyDiv && md instanceof HTMLDivElement && md.dataset.custom === "yes";
        "##,
    );
    assert_eq!(res["attrClone"], true, "res={res}");
    assert_eq!(res["srAppendUnwrap"], true, "res={res}");
    assert_eq!(res["tagHtmlnessPreserved"], true, "res={res}");
    assert_eq!(res["clonedBaseEndsSub"], true, "res={res}");
    assert_eq!(res["xmlRootQuery"], true, "res={res}");
    assert_eq!(res["shadowScriptPostConnect"], true, "res={res}");
    assert_eq!(res["customBuiltin"], true, "res={res}");
}

#[tokio::test(flavor = "current_thread")]
async fn bf3a_domparsing_positional_and_streaming_html() {
    let mut rt = setup_runtime(r#"<!DOCTYPE html><html><body><div id="box"></div></body></html>"#);
    let res = eval_json_async(
        &mut rt,
        r##"
        // 1. Safe sync methods on HTML & SVG <script> are silent no-ops preserving children
        const sc = document.createElement("script");
        sc.textContent = "/* keep */";
        document.body.appendChild(sc);
        sc.setHTML("<span>x</span>");
        sc.appendHTML("<span>y</span>");
        sc.beforeHTML("<span>z</span>");
        out.safeScriptNoop = sc.textContent === "/* keep */";

        // 2. Streaming into <script> throws NotSupportedError
        let streamScriptErr = "";
        try { sc.streamHTML("<p>x</p>"); } catch (e) { streamScriptErr = e.name; }
        let streamUnsafeScriptErr = "";
        try { sc.streamHTMLUnsafe("<p>x</p>"); } catch (e) { streamUnsafeScriptErr = e.name; }
        out.streamScriptErrs = [streamScriptErr, streamUnsafeScriptErr];

        // 3. *HTMLUnsafe with SanitizerConfig + mutual-exclusion TypeError
        const box = document.getElementById("box");
        box.setHTMLUnsafe("<div id='a' onclick='x()'><span>ok</span><script>1</script></div>", {
            sanitizer: { elements: [{ name: "div", attributes: ["id"] }], replaceWithChildrenElements: ["span"] }
        });
        out.sanitizedUnsafe = box.innerHTML;
        let badCfgErr = "";
        try {
            box.setHTMLUnsafe("<p>hi</p>", { sanitizer: { elements: ["p"], removeElements: ["b"] } });
        } catch (e) { badCfgErr = e.name; }
        out.badCfgErr = badCfgErr;

        // 4. Streaming positional HierarchyRequestError on null parent / Document / DocumentFragment
        const orphan = document.createElement("div");
        let orphanErr = "";
        try { orphan.streamBeforeHTML(); } catch (e) { orphanErr = e.name; }
        const frag = document.createDocumentFragment();
        const fchild = document.createElement("span");
        frag.appendChild(fchild);
        let fragPosErr = "";
        try { fchild.beforeHTML("<b>x</b>"); } catch (e) { fragPosErr = e.name; }
        out.posErrs = [orphanErr, fragPosErr];

        // 5. Interleaved streamHTML writes produce "ABC" + null/undefined text coalescing
        const target = document.createElement("div");
        document.body.appendChild(target);
        const w1 = target.streamHTML().getWriter();
        await w1.write("A");
        const w2 = target.streamAppendHTML().getWriter();
        await w2.write("B");
        await w1.write("C");
        await w1.close();
        await w2.close();
        out.interleaved = target.textContent;

        const target2 = document.createElement("div");
        target2.textContent = "start ";
        document.body.appendChild(target2);
        const w3 = target2.streamAppendHTML().getWriter();
        await w3.write(null);
        await w3.write(" ");
        await w3.write(undefined);
        await w3.close();
        out.nullUndefText = target2.textContent;

        // 6. Unclosed <style> keeps .sheet === null until close()
        const stHost = document.createElement("div");
        document.body.appendChild(stHost);
        const ws = stHost.streamHTMLUnsafe().getWriter();
        await ws.write("<style>body { color: red; }");
        const stEl = stHost.querySelector("style");
        const sheetOpen = stEl ? stEl.sheet : "missing";
        await ws.close();
        const sheetClosed = stEl ? Boolean(stEl.sheet) : false;
        out.styleSheetLifecycle = [sheetOpen === null, sheetClosed];

        // 7. DOMParser inactive doc streamHTMLUnsafe({ runScripts: true }) does not run scripts
        window.__dpRan = false;
        const dpDoc = new DOMParser().parseFromString("<div></div>", "text/html");
        const wd = dpDoc.body.streamHTMLUnsafe({ runScripts: true }).getWriter();
        await wd.write("<script>window.__dpRan = true;</script>");
        await wd.close();
        out.dpNoRunScripts = window.__dpRan === false;
        "##,
    )
    .await;
    assert_eq!(res["safeScriptNoop"], true, "res={res}");
    assert_eq!(
        res["streamScriptErrs"],
        serde_json::json!(["NotSupportedError", "NotSupportedError"]),
        "res={res}"
    );
    assert_eq!(
        res["sanitizedUnsafe"], "<div id=\"a\">ok</div>",
        "res={res}"
    );
    assert_eq!(res["badCfgErr"], "TypeError", "res={res}");
    assert_eq!(
        res["posErrs"],
        serde_json::json!(["HierarchyRequestError", "HierarchyRequestError"]),
        "res={res}"
    );
    assert_eq!(res["interleaved"], "ABC", "res={res}");
    assert_eq!(res["nullUndefText"], "start null undefined", "res={res}");
    assert_eq!(
        res["styleSheetLifecycle"],
        serde_json::json!([true, true]),
        "res={res}"
    );
    assert_eq!(res["dpNoRunScripts"], true, "res={res}");
}
