//! Regression tests for Phase 8A CSS Core (7 clusters + cross-coder hooks):
//! 1. `:focus-visible`, `:active`, and `dialog:modal` engine half
//! 2. CSS custom properties / `var()`, `revert` / `revert-layer`, `getComputedStyle` fallback
//! 3. `CSSStyleDeclaration` serialization, MutationRecords, `!important`, shorthands, proxy OOB
//! 4. Constructable `CSSStyleSheet`, `<link disabled>`, `CSSKeyframesRule`, `CSSGroupingRule`,
//!    `CSSImportRule`, `selectorText`, `MediaList`, `shadowRoot.styleSheets`, `CSS.supports`
//! 5. `getComputedStyle` pseudo-elements, detached subtrees, unitless `line-height`
//! 6. `scrollend`/`scroll` `bubbles`, `scrollTo` dict validation, `currentCSSZoom`
//! 7. `elementFromPoint`/`elementsFromPoint`, `:defined` invalidation, `:is()`/`:where()`,
//!    `:host:has(...)`, and `__diting_flushCspViolations` cross-coder hook

#[cfg(feature = "screenshot")]
use super::common::setup_runtime;

#[cfg(feature = "screenshot")]
#[test]
fn phase8a_cluster1_focus_visible_active_and_modal_dialog() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><head><style>
            html, body { margin: 0; padding: 0; height: 200px; }
            .hidden { display: none; }
            button:focus-visible { outline-color: rgb(1, 2, 3); }
            button:active { color: rgb(4, 5, 6); }
            dialog { width: 100px; height: 800px; }
        </style></head><body>
            <button id="btn">Click</button>
            <input id="inp" type="text">
            <dialog id="dlg">Modal body</dialog>
        </body></html>"#,
    );
    let out = rt
        .evaluate(
            r#"(function() {
                const btn = document.getElementById('btn');
                const inp = document.getElementById('inp');
                const dlg = document.getElementById('dlg');
                const out = {};

                // 1. Initial load keyboard heuristic: programmatic focus matches :focus-visible
                btn.focus();
                out.initFocus = btn.matches(':focus');
                out.initFocusVisible = btn.matches(':focus-visible');

                // 2. Pointerdown flips modality to non-keyboard & sets :active synchronously
                let activeDuringPointerDown = false;
                btn.addEventListener('pointerdown', () => {
                    activeDuringPointerDown = btn.matches(':active');
                });
                btn.dispatchEvent(new Event('pointerdown', { bubbles: true }));
                out.activeDuringPointerDown = activeDuringPointerDown;
                out.activeAfterPointerDown = btn.matches(':active');
                btn.dispatchEvent(new Event('pointerup', { bubbles: true }));
                out.activeAfterPointerUp = btn.matches(':active');

                // Focus after pointerdown on non-text button -> NOT :focus-visible
                btn.blur();
                btn.focus();
                out.btnFocusAfterPointer = btn.matches(':focus');
                out.btnFocusVisibleAfterPointer = btn.matches(':focus-visible');

                // Pure modifier keydown does NOT restore :focus-visible
                const shiftEv = new KeyboardEvent('keydown', { key: 'Shift', bubbles: true });
                btn.dispatchEvent(shiftEv);
                out.btnStillNotVisibleAfterShift = !btn.matches(':focus-visible');

                // Non-modifier keydown restores :focus-visible
                const enterEv = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true });
                btn.dispatchEvent(enterEv);
                out.btnVisibleAfterEnter = btn.matches(':focus-visible');

                // Text input ALWAYS matches :focus-visible even after pointerdown
                inp.dispatchEvent(new Event('pointerdown', { bubbles: true }));
                inp.dispatchEvent(new Event('pointerup', { bubbles: true }));
                inp.focus();
                out.inputVisibleAfterPointer = inp.matches(':focus-visible');

                // display:none clears focus & :focus-visible during rendering/style update (HTML §6.6.3)
                inp.style.display = 'none';
                getComputedStyle(inp).display;
                out.hiddenClearsFocusVisible = !inp.matches(':focus-visible');
                inp.style.display = '';

                // Cascaded display:none clears focus
                btn.focus();
                btn.classList.add('hidden');
                getComputedStyle(btn).display;
                out.cascadedHiddenClearsFocus = !btn.matches(':focus') && !btn.matches(':focus-visible');
                btn.classList.remove('hidden');

                // 3. dialog:modal UA fixed positioning & scrollHeight stability
                const shBefore = document.documentElement.scrollHeight;
                out.modalBefore = dlg.matches(':modal');
                dlg.showModal();
                out.modalAfterShow = dlg.matches(':modal');
                out.modalPosition = getComputedStyle(dlg).position;
                const shAfter = document.documentElement.scrollHeight;
                out.scrollHeightUnchanged = shAfter === shBefore;
                dlg.close();
                out.modalAfterClose = dlg.matches(':modal');
                return JSON.stringify(out);
            })()"#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(out.as_str().unwrap()).unwrap();
    assert_eq!(v["initFocus"], true, "{v}");
    assert_eq!(v["initFocusVisible"], true, "{v}");
    assert_eq!(v["activeDuringPointerDown"], true, "{v}");
    assert_eq!(v["activeAfterPointerDown"], true, "{v}");
    assert_eq!(v["activeAfterPointerUp"], false, "{v}");
    assert_eq!(v["btnFocusAfterPointer"], true, "{v}");
    assert_eq!(v["btnFocusVisibleAfterPointer"], false, "{v}");
    assert_eq!(v["btnStillNotVisibleAfterShift"], true, "{v}");
    assert_eq!(v["btnVisibleAfterEnter"], true, "{v}");
    assert_eq!(v["inputVisibleAfterPointer"], true, "{v}");
    assert_eq!(v["hiddenClearsFocusVisible"], true, "{v}");
    assert_eq!(v["cascadedHiddenClearsFocus"], true, "{v}");
    assert_eq!(v["modalBefore"], false, "{v}");
    assert_eq!(v["modalAfterShow"], true, "{v}");
    assert_eq!(v["modalPosition"], "fixed", "{v}");
    assert_eq!(v["scrollHeightUnchanged"], true, "{v}");
    assert_eq!(v["modalAfterClose"], false, "{v}");
}

#[cfg(feature = "screenshot")]
#[test]
fn phase8a_cluster2_css_variables_revert_and_computed_fallback() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><head><style>
            #parent { --a: green; --b: blue; --ws: ; --att: fixed; --po: 10px 20px; }
            #child {
                --a: var(--b, fallback);
                --b: var(--a, fallback);
                --c: var(--a, outer-fallback);
                --commented: /* hi */ red /* bye */;
                --bad-block: var(--att {}, red);
                --good-fb: var(--missing, [a] {b});
                background-attachment: var(--att);
                perspective-origin: var(--po);
                color: var(--a);
            }
            h1 { display: inline; display: revert; }
            @layer base { #lay { color: rgb(10, 20, 30); } }
            @layer theme { #lay { color: rgb(40, 50, 60); color: revert-layer; } }
        </style><style>#eof { --eof: var(--att</style></head><body>
            <div id="parent">
                <div id="child" style="--inline-cyc: var(--inline-cyc); border-color: var(--inline-cyc);"></div>
                <div id="eof"></div>
            </div>
            <h1 id="h">Title</h1>
            <div id="lay">Layered</div>
        </body></html>"#,
    );
    let out = rt
        .evaluate(
            r#"(function() {
                const parent = document.getElementById('parent');
                const child = document.getElementById('child');
                const pcs = getComputedStyle(parent);
                const ccs = getComputedStyle(child);
                const ecs = getComputedStyle(document.getElementById('eof'));
                const hcs = getComputedStyle(document.getElementById('h'));
                const lcs = getComputedStyle(document.getElementById('lay'));
                return JSON.stringify({
                    ws: pcs.getPropertyValue('--ws'),
                    cycA: ccs.getPropertyValue('--a'),
                    cycB: ccs.getPropertyValue('--b'),
                    cycC: ccs.getPropertyValue('--c').trim(),
                    eofVal: ecs.getPropertyValue('--eof').trim(),
                    inlineCyc: ccs.getPropertyValue('--inline-cyc'),
                    commented: ccs.getPropertyValue('--commented').trim(),
                    badBlock: ccs.getPropertyValue('--bad-block'),
                    goodFb: ccs.getPropertyValue('--good-fb').trim(),
                    bgAtt: ccs.getPropertyValue('background-attachment'),
                    perspOrig: ccs.getPropertyValue('perspective-origin'),
                    noVarLeakColor: !ccs.getPropertyValue('color').includes('var('),
                    noVarLeakBorder: !ccs.getPropertyValue('border-top-color').includes('var('),
                    revertDisplay: hcs.display,
                    revertLayerColor: lcs.color,
                });
            })()"#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(out.as_str().unwrap()).unwrap();
    assert_eq!(v["ws"], " ", "{v}");
    assert_eq!(
        v["cycA"], "",
        "cyclic custom prop must NOT inherit parent or use cycle fallback: {v}"
    );
    assert_eq!(v["cycB"], "", "{v}");
    assert_eq!(
        v["cycC"], "outer-fallback",
        "non-cyclic ref to cyclic prop uses its own fallback: {v}"
    );
    assert_eq!(
        v["eofVal"], "fixed",
        "auto-closed var(--att at EOF resolves: {v}"
    );
    assert_eq!(
        v["inlineCyc"], "",
        "connected node must not fall back to raw inline cyclic custom prop: {v}"
    );
    assert_eq!(v["commented"], "red", "{v}");
    assert_eq!(v["badBlock"], "", "{v}");
    assert_eq!(v["goodFb"], "[a] {b}", "{v}");
    assert_eq!(v["bgAtt"], "fixed", "{v}");
    assert_eq!(v["perspOrig"], "10px 20px", "{v}");
    assert_eq!(v["noVarLeakColor"], true, "{v}");
    assert_eq!(v["noVarLeakBorder"], true, "{v}");
    assert_eq!(v["revertDisplay"], "block", "{v}");
    assert_eq!(v["revertLayerColor"], "rgb(10, 20, 30)", "{v}");
}

#[cfg(feature = "screenshot")]
#[test]
fn phase8a_cluster3_css_style_declaration_and_proxy() {
    let mut rt = setup_runtime("<!doctype html><html><body><div id='d'></div></body></html>");
    let out = rt
        .evaluate(
            r#"(function() {
                const d = document.getElementById('d');
                // Case-insensitive standard prop, case-sensitive custom prop, !important preservation
                d.style.cssText = 'COLOR: red !important; color: blue; --Main: 1px; --main: 2px;';
                const colorAfter = d.style.getPropertyValue('color');
                const prioAfter = d.style.getPropertyPriority('color');
                const customUpper = d.style.getPropertyValue('--Main');
                const customLower = d.style.getPropertyValue('--main');

                // MutationRecord suppression on no-op/invalid writes and style="" preservation
                let records = [];
                const mo = new MutationObserver(rs => records.push(...rs));
                mo.observe(d, { attributes: true, attributeFilter: ['style'] });
                d.style.setProperty('color', 'not-a-color-zzz');
                d.style.removeProperty('margin-top');
                d.style.setProperty('color', undefined); // invalid for standard prop -> no-op
                const recsAfterNoops = mo.takeRecords().length;

                d.style.setProperty('color', null); // null -> "" -> removes property!
                const recsAfterNullRemove = mo.takeRecords().length;
                const colorAfterNull = d.style.getPropertyValue('color');

                // Clearing all properties keeps style="" attribute (does not removeAttribute)
                d.style.removeProperty('--Main');
                d.style.removeProperty('--main');
                const hasStyleAttr = d.hasAttribute('style');
                const styleAttrVal = d.getAttribute('style');

                // Shorthands: all, overflow, flex, background-position, background-repeat
                d.style.cssText = 'overflow: hidden scroll; flex: 2 3 10px; background-repeat: no-repeat; background-position: 10px 20px;';
                const ov = d.style.overflow;
                const fl = d.style.flex;
                const br = d.style.backgroundRepeat;
                const bp = d.style.backgroundPosition;
                d.style.cssText = 'all: unset;';
                const allVal = d.style.getPropertyValue('all');

                // getComputedStyle OOB integer index vs item()
                const cs = getComputedStyle(d);
                const oobIndex = cs[99999];
                const oobItem = cs.item(99999);

                return JSON.stringify({
                    colorAfter, prioAfter, customUpper, customLower,
                    recsAfterNoops, recsAfterNullRemove, colorAfterNull,
                    hasStyleAttr, styleAttrVal, ov, fl, br, bp, allVal,
                    oobIndexIsUndef: oobIndex === undefined,
                    oobItem,
                });
            })()"#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(out.as_str().unwrap()).unwrap();
    assert_eq!(v["colorAfter"], "red", "{v}");
    assert_eq!(v["prioAfter"], "important", "{v}");
    assert_eq!(v["customUpper"], "1px", "{v}");
    assert_eq!(v["customLower"], "2px", "{v}");
    assert_eq!(v["recsAfterNoops"], 0, "{v}");
    assert_eq!(v["recsAfterNullRemove"], 1, "{v}");
    assert_eq!(v["colorAfterNull"], "", "{v}");
    assert_eq!(v["hasStyleAttr"], true, "{v}");
    assert_eq!(v["styleAttrVal"], "", "{v}");
    assert_eq!(v["ov"], "hidden scroll", "{v}");
    assert_eq!(v["fl"], "2 3 10px", "{v}");
    assert_eq!(v["br"], "no-repeat", "{v}");
    assert_eq!(v["bp"], "10px 20px", "{v}");
    assert_eq!(v["allVal"], "unset", "{v}");
    assert_eq!(v["oobIndexIsUndef"], true, "{v}");
    assert_eq!(v["oobItem"], "", "{v}");
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn phase8a_cluster4_constructable_sheets_keyframes_rules_and_supports() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><head>
            <style id="s1">
                @import url("a.css") supports(layer(foo)) SCREEN;
                @namespace svg "http://www.w3.org/2000/svg";
                @media screen { div { color: red; } }
                @keyframes anim { from { opacity: 0; } to { opacity: 1; } }
                :is(  .a ,  .b  ) { color: blue; }
            </style>
        </head><body><div id="host"></div></body></html>"#,
    );
    let res = rt
        .call_function_on_remote(
            r#"async () => {
                const out = {};
                const s1 = document.getElementById('s1').sheet;

                // 1. Constructable CSSStyleSheet options + replaceSync/replace guard
                const cs = new CSSStyleSheet({ baseURL: 'https://example.test/dir/', media: 'SCREEN', disabled: true });
                out.csMedia = cs.media.mediaText;
                out.csMediaIdx0 = cs.media[0];
                out.csDisabled = cs.disabled;
                cs.replaceSync('p { color: green; }');
                const oldRule = cs.cssRules[0];
                cs.replaceSync('span { color: red; }');
                out.oldRuleDetached = oldRule.parentStyleSheet === null;
                let replaceNonConstructedErr = '';
                try { s1.replaceSync('a{}'); } catch (e) { replaceNonConstructedErr = e.name; }
                out.replaceNonConstructedErr = replaceNonConstructedErr;
                let replaceAsyncErr = '';
                try { await s1.replace('a{}'); } catch (e) { replaceAsyncErr = e.name; }
                out.replaceAsyncErr = replaceAsyncErr;

                // 2. @namespace deleteRule throws InvalidStateError when style rules exist
                let nsDelErr = '';
                try { s1.deleteRule(1); } catch (e) { nsDelErr = e.name; }
                out.nsDelErr = nsDelErr;

                // 3. @import supports(layer(...)) layerName must be null & media identity
                const imp = s1.cssRules[0];
                out.impLayerName = imp.layerName;
                out.impMediaSame = imp.media === imp.styleSheet.media;
                out.impMediaText = imp.media.mediaText;

                // 4. MediaList dedup + deleteMedium NotFoundError + indexed getter
                cs.media.appendMedium('screen');
                out.mlDedupLen = cs.media.length;
                let mlDelErr = '';
                try { cs.media.deleteMedium('print'); } catch (e) { mlDelErr = e.name; }
                out.mlDelErr = mlDelErr;

                // 5. CSSGroupingRule.insertRule rejects @import / @namespace
                const mRule = Array.from(s1.cssRules).find(r => r.type === 4);
                let grpImpErr = '';
                try { mRule.insertRule('@import url("b.css");', 0); } catch (e) { grpImpErr = e.name; }
                out.grpImpErr = grpImpErr;

                // 6. CSSKeyframesRule: appendRule validation, reverse findRule/deleteRule, keyText SyntaxError, indexed getter
                const kf = Array.from(s1.cssRules).find(r => r.type === 7);
                out.kfIndexed = kf[0] === kf.cssRules[0];
                kf.appendRule('50% { opacity: 0.4; }');
                kf.appendRule('50% { opacity: 0.9; }');
                out.kfFindLast = kf.findRule('50%').style.opacity;
                const first50 = kf.cssRules[2];
                const last50 = kf.cssRules[3];
                kf.deleteRule('50%');
                out.kfDeleteLastDetached = last50.parentRule === null && last50.parentStyleSheet === null;
                out.kfFirst50Kept = kf.findRule('50%') === first50;
                const lenBeforeBad = kf.cssRules.length;
                kf.appendRule('10% { opacity: 0.1; } 20% { opacity: 0.2; }');
                out.kfBadAppendIgnored = kf.cssRules.length === lenBeforeBad;
                let badKeyErr = '';
                try { kf.cssRules[0].keyText = 'invalid-key'; } catch (e) { badKeyErr = e.name; }
                out.badKeyErr = badKeyErr;

                // 7. selectorText validation + :is() serialization whitespace
                const isRule = s1.cssRules[s1.cssRules.length - 1];
                out.isSelectorText = isRule.selectorText;
                const beforeSel = isRule.selectorText;
                isRule.selectorText = 'div >> ???';
                out.invalidSelIgnored = isRule.selectorText === beforeSel;

                // 8. <link disabled> omitted from document.styleSheets & shadowRoot.styleSheets excludes adoptedStyleSheets
                const link = document.createElement('link');
                link.rel = 'stylesheet';
                link.href = 'data:text/css,body{}';
                link.setAttribute('disabled', '');
                document.head.appendChild(link);
                out.disabledLinkSheetIsNull = link.sheet === null;
                out.disabledLinkNotInSheets = !Array.from(document.styleSheets).some(sh => sh.ownerNode === link);

                const host = document.getElementById('host');
                const sr = host.attachShadow({ mode: 'open' });
                const st = document.createElement('style');
                st.textContent = 'div { color: teal; }';
                sr.appendChild(st);
                sr.adoptedStyleSheets = [cs];
                out.srSheetsLen = sr.styleSheets.length;
                out.srSheetsHasStyle = sr.styleSheets[0] === st.sheet;
                out.srSheetsExcludesAdopted = !Array.from(sr.styleSheets).includes(cs);

                // 9. CSS.supports 0-arg TypeError, leading/trailing space rejection, CSS[Symbol.toStringTag]
                let sup0Err = '';
                try { CSS.supports(); } catch (e) { sup0Err = e.name; }
                out.sup0Err = sup0Err;
                out.supLeadSpace = CSS.supports(' color', 'red');
                out.supTrailSpace = CSS.supports('color ', 'red');
                out.supValid = CSS.supports('color', 'red');
                out.cssTag = CSS[Symbol.toStringTag];
                return out;
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v = res.value.unwrap();
    assert_eq!(v["csMedia"], "screen", "{v}");
    assert_eq!(v["csMediaIdx0"], "screen", "{v}");
    assert_eq!(v["csDisabled"], true, "{v}");
    assert_eq!(v["oldRuleDetached"], true, "{v}");
    assert_eq!(v["replaceNonConstructedErr"], "NotAllowedError", "{v}");
    assert_eq!(v["replaceAsyncErr"], "NotAllowedError", "{v}");
    assert_eq!(v["nsDelErr"], "InvalidStateError", "{v}");
    assert!(v["impLayerName"].is_null(), "{v}");
    assert_eq!(v["impMediaSame"], true, "{v}");
    assert_eq!(v["impMediaText"], "screen", "{v}");
    assert_eq!(v["mlDedupLen"], 1, "{v}");
    assert_eq!(v["mlDelErr"], "NotFoundError", "{v}");
    assert_eq!(v["grpImpErr"], "HierarchyRequestError", "{v}");
    assert_eq!(v["kfIndexed"], true, "{v}");
    assert_eq!(v["kfFindLast"], "0.9", "{v}");
    assert_eq!(v["kfDeleteLastDetached"], true, "{v}");
    assert_eq!(v["kfFirst50Kept"], true, "{v}");
    assert_eq!(v["kfBadAppendIgnored"], true, "{v}");
    assert_eq!(v["badKeyErr"], "SyntaxError", "{v}");
    assert_eq!(v["isSelectorText"], ":is(.a, .b)", "{v}");
    assert_eq!(v["invalidSelIgnored"], true, "{v}");
    assert_eq!(v["disabledLinkSheetIsNull"], true, "{v}");
    assert_eq!(v["disabledLinkNotInSheets"], true, "{v}");
    assert_eq!(v["srSheetsLen"], 1, "{v}");
    assert_eq!(v["srSheetsHasStyle"], true, "{v}");
    assert_eq!(v["srSheetsExcludesAdopted"], true, "{v}");
    assert_eq!(v["sup0Err"], "TypeError", "{v}");
    assert_eq!(v["supLeadSpace"], false, "{v}");
    assert_eq!(v["supTrailSpace"], false, "{v}");
    assert_eq!(v["supValid"], true, "{v}");
    assert_eq!(v["cssTag"], "CSS", "{v}");
}

#[cfg(feature = "screenshot")]
#[test]
fn phase8a_cluster5_computed_style_pseudos_detached_and_line_height() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><head><style>
            #el { font-size: 16px; line-height: 1.5; color: rgb(11, 22, 33); }
        </style></head><body><div id="el">hello</div></body></html>"#,
    );
    let out = rt
        .evaluate(
            r#"(function() {
                const el = document.getElementById('el');
                const det = document.createElement('div');
                det.style.color = 'red';
                const csNonColon = getComputedStyle(el, 'fancy');
                const csInvalidColon = getComputedStyle(el, '::before(test)');
                const csPart = getComputedStyle(el, '::part(foo)');
                const csBadSingle = getComputedStyle(el, ':invalid');
                const csDet = getComputedStyle(det);
                return JSON.stringify({
                    lineHeight: getComputedStyle(el).lineHeight,
                    nonColonColor: csNonColon.color,
                    nonColonLenGt0: csNonColon.length > 0,
                    invalidColonLen: csInvalidColon.length,
                    invalidColonColor: csInvalidColon.color,
                    partLen: csPart.length,
                    badSingleLen: csBadSingle.length,
                    detLen: csDet.length,
                    detColor: csDet.color,
                    detDisplay: csDet.display,
                });
            })()"#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(out.as_str().unwrap()).unwrap();
    assert_eq!(v["lineHeight"], "24px", "{v}");
    assert_eq!(v["nonColonColor"], "rgb(11, 22, 33)", "{v}");
    assert_eq!(v["nonColonLenGt0"], true, "{v}");
    assert_eq!(v["invalidColonLen"], 0, "{v}");
    assert_eq!(v["invalidColonColor"], "", "{v}");
    assert_eq!(v["partLen"], 0, "{v}");
    assert_eq!(v["badSingleLen"], 0, "{v}");
    assert_eq!(v["detLen"], 0, "{v}");
    assert_eq!(v["detColor"], "", "{v}");
    assert_eq!(v["detDisplay"], "", "{v}");
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn phase8a_cluster6_scrollend_bubbles_scrollto_validation_and_zoom() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><head><style>
            html, body { margin: 0; padding: 0; }
            #tall { height: 2000px; }
            #box { width: 100px; height: 100px; overflow: auto; }
            #inner { height: 500px; }
            #zouter { zoom: 2; }
            #zinner { zoom: 1.5; width: 100px; height: 50px; border: 5px solid black; padding: 10px; }
        </style></head><body>
            <div id="box"><div id="inner"></div></div>
            <div id="zouter"><div id="zinner"></div></div>
            <div id="tall"></div>
        </body></html>"#,
    );
    let res = rt
        .call_function_on_remote(
            r#"async () => {
                const box = document.getElementById('box');
                const zouter = document.getElementById('zouter');
                const zinner = document.getElementById('zinner');
                const det = document.createElement('div');
                const out = {};

                // 1. Element scrollend MUST NOT bubble
                let boxSe = 0, docSe = 0, winSe = 0;
                let boxBub = null, docBub = null;
                box.addEventListener('scrollend', e => { boxSe++; boxBub = e.bubbles; });
                document.addEventListener('scrollend', e => { docSe++; docBub = e.bubbles; });
                window.addEventListener('scrollend', () => { winSe++; });
                box.scrollTo({ top: 50 });
                await new Promise(r => setTimeout(r, 30));
                out.elemScrollEnd = [boxSe, docSe, winSe, boxBub];

                // 2. Document/root scroller scrollend MUST bubble from document to window
                document.documentElement.scrollTop = 100;
                await new Promise(r => setTimeout(r, 30));
                out.rootScrollEnd = [docSe, winSe, docBub];

                // 3. scrollTo / scroll / scrollBy 1-arg dictionary & behavior validation (Scroll Promises reject)
                const errOf = async f => { try { await f(); return ''; } catch (e) { return e.name; } };
                out.scrollToNumErr = await errOf(() => box.scrollTo(123));
                out.scrollStrErr = await errOf(() => box.scroll('bad'));
                out.scrollByBoolErr = await errOf(() => box.scrollBy(true));
                out.badBehaviorErr = await errOf(() => box.scrollTo({ top: 10, behavior: 'bogus' }));
                out.scrollToNullOk = await errOf(() => box.scrollTo(null));
                out.scrollTo2ArgOk = await errOf(() => box.scrollTo(0, 20));

                // 4. currentCSSZoom & CSS zoom scaling consistency
                out.detZoom = det.currentCSSZoom;
                out.outerZoom = zouter.currentCSSZoom;
                out.innerZoom = zinner.currentCSSZoom;
                const r = zinner.getBoundingClientRect();
                out.gbcrWidth = Math.round(r.width); // (100 + 20 + 10) * 3 = 390
                out.offsetWidth = zinner.offsetWidth; // unzoomed 130
                out.clientWidth = zinner.clientWidth; // unzoomed 120
                out.csWidth = getComputedStyle(zinner).width; // unzoomed 100px
                return out;
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v = res.value.unwrap();
    assert_eq!(
        v["elemScrollEnd"],
        serde_json::json!([1, 0, 0, false]),
        "{v}"
    );
    assert_eq!(v["rootScrollEnd"], serde_json::json!([1, 1, true]), "{v}");
    assert_eq!(v["scrollToNumErr"], "TypeError", "{v}");
    assert_eq!(v["scrollStrErr"], "TypeError", "{v}");
    assert_eq!(v["scrollByBoolErr"], "TypeError", "{v}");
    assert_eq!(v["badBehaviorErr"], "TypeError", "{v}");
    assert_eq!(v["scrollToNullOk"], "", "{v}");
    assert_eq!(v["scrollTo2ArgOk"], "", "{v}");
    assert_eq!(v["detZoom"], 1.0, "{v}");
    assert_eq!(v["outerZoom"], 2.0, "{v}");
    assert_eq!(v["innerZoom"], 3.0, "{v}");
    assert_eq!(v["gbcrWidth"], 390, "{v}");
    assert_eq!(v["offsetWidth"], 130, "{v}");
    assert_eq!(v["clientWidth"], 120, "{v}");
    assert_eq!(v["csWidth"], "100px", "{v}");
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn phase8a_cluster7_hit_test_selectors_and_csp_hook() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><head><style>
            html, body { margin: 0; padding: 0; }
            #box { position: absolute; left: 10px; top: 10px; width: 100px; height: 50px; }
            #host { position: absolute; left: 150px; top: 10px; width: 100px; height: 50px; }
            x-widget:defined { color: rgb(7, 8, 9); }
            x-widget:not(:defined) { color: rgb(1, 1, 1); }
            :is(#spec-target, .other) { background-color: rgb(9, 8, 7); }
            .cls { background-color: rgb(2, 2, 2); }
        </style></head><body>
            <div id="box"></div>
            <div id="host"></div>
            <x-widget id="xw"></x-widget>
            <div id="spec" class="other cls"></div>
        </body></html>"#,
    );
    super::common::expose_priv_hooks_rw(
        &mut rt,
        &[(
            "__diting_flushCspViolations",
            b"diting#g:flushCspViolations",
        )],
    );
    let res = rt
        .call_function_on_remote(
            r#"async () => {
                const out = {};

                // 1. Out-of-viewport strict half-open bounds [0, innerWidth) x [0, innerHeight)
                out.atEdgeX = document.elementFromPoint(window.innerWidth, 10);
                out.atEdgeY = document.elementFromPoint(10, window.innerHeight);
                out.atEdgeList = document.elementsFromPoint(window.innerWidth, 10).length;

                // 2. Half-open box bounds [10, 110) x [10, 60)
                out.insideBox = document.elementFromPoint(10, 10)?.id || null;
                out.atRightEdge = document.elementFromPoint(110, 10)?.id || null;
                out.atBottomEdge = document.elementFromPoint(10, 60)?.id || null;

                // 3. Root-last documentElement in elementsFromPoint
                const stack = document.elementsFromPoint(20, 20);
                out.lastIsHtml = stack.length > 0 && stack[stack.length - 1] === document.documentElement;
                out.htmlCount = stack.filter(e => e === document.documentElement).length;

                // 4. Shadow host retargeting (document -> host, shadowRoot -> shadow inner) + :host:has(...)
                const host = document.getElementById('host');
                const sr = host.attachShadow({ mode: 'open' });
                sr.innerHTML = '<style>:host:has(.hit) { color: rgb(33, 44, 55); }</style><div id="sinner" class="hit" style="width:100px;height:50px"></div>';
                out.docRetargetsToHost = document.elementFromPoint(170, 25) === host;
                out.srHitsInner = sr.elementFromPoint(170, 25) === sr.getElementById('sinner');
                out.hostHasColor = getComputedStyle(host).color;

                // 5. :defined invalidation + :is() specificity in cascade
                const xw = document.getElementById('xw');
                out.beforeDefineColor = getComputedStyle(xw).color;
                customElements.define('x-widget', class extends HTMLElement {});
                out.afterDefineColor = getComputedStyle(xw).color;
                out.isSpecificityBg = getComputedStyle(document.getElementById('spec')).backgroundColor;

                // 6. Cross-coder CSP hook: private flushCspViolations invoked after style CSP check
                let flushed = 0;
                const origFlush = globalThis.__diting_flushCspViolations;
                globalThis.__diting_flushCspViolations = () => { flushed++; };
                const st = document.createElement('style');
                st.textContent = 'body {}';
                document.head.appendChild(st);
                await new Promise(r => setTimeout(r, 30));
                out.cspFlushed = flushed > 0;
                globalThis.__diting_flushCspViolations = origFlush;
                return out;
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    let v = res.value.unwrap();
    assert!(v["atEdgeX"].is_null(), "{v}");
    assert!(v["atEdgeY"].is_null(), "{v}");
    assert_eq!(v["atEdgeList"], 0, "{v}");
    assert_eq!(v["insideBox"], "box", "{v}");
    assert_ne!(v["atRightEdge"], "box", "{v}");
    assert_ne!(v["atBottomEdge"], "box", "{v}");
    assert_eq!(v["lastIsHtml"], true, "{v}");
    assert_eq!(v["htmlCount"], 1, "{v}");
    assert_eq!(v["docRetargetsToHost"], true, "{v}");
    assert_eq!(v["srHitsInner"], true, "{v}");
    assert_eq!(v["hostHasColor"], "rgb(33, 44, 55)", "{v}");
    assert_eq!(v["beforeDefineColor"], "rgb(1, 1, 1)", "{v}");
    assert_eq!(v["afterDefineColor"], "rgb(7, 8, 9)", "{v}");
    assert_eq!(v["isSpecificityBg"], "rgb(9, 8, 7)", "{v}");
    assert_eq!(v["cspFlushed"], true, "{v}");
}
