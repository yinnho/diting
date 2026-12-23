//! Phase 9A WPT CSS, Properties/Values/Animations, CSSOM, CSSOM-View & IO tests.

#[cfg(feature = "screenshot")]
use super::common::setup_runtime;

#[cfg(feature = "screenshot")]
#[test]
fn phase9a_selectors_supports_focus_visible_user_valid_dir_lang_modal() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><head><style>
            button:focus-visible { outline-color: rgb(12, 34, 56); }
            input:user-valid { color: rgb(0, 128, 0); }
            input:user-invalid { color: rgb(255, 0, 0); }
            .d-rtl:dir(rtl) { color: rgb(1, 2, 3); }
        </style></head><body>
            <button id="btn">Go</button>
            <input id="chk" type="checkbox">
            <input id="rng" type="range">
            <input id="txt" type="text" required>
            <form id="frm">
                <fieldset id="fs">
                    <input id="req" type="email" required value="bad">
                </fieldset>
            </form>
            <div id="dirRtl" class="d-rtl" dir="rtl"><bdi id="bdiLtr">hello</bdi><bdi id="bdiRtl">אבג</bdi></div>
            <div id="langEl" lang="en-US"></div>
            <input id="phEmpty" placeholder="">
            <input id="phNonEmpty" placeholder="hint">
            <dialog id="dlg">hi</dialog>
        </body></html>"#,
    );
    let out = rt
        .evaluate(
            r#"(function() {
                const out = {};

                // 1. CSS.supports("selector(...)")
                out.selDesc = CSS.supports('selector(body > p)');
                out.selStar = CSS.supports('selector(*)');
                out.selId = CSS.supports('selector(#id)');
                out.selAttr = CSS.supports('selector([att])');
                out.selFV = CSS.supports('selector(a:focus-visible)');
                out.selHas = CSS.supports('selector(*:has(.a))');
                out.selState = CSS.supports('selector(:state(checked))');
                out.selDirUnknown = CSS.supports('selector(:dir(foobar))');
                out.selNestedHas = CSS.supports('selector(:has(:is(:has(*))))');
                out.selHostComplex = CSS.supports('selector(:host(:is(div .foo)))');
                out.selPartIs = CSS.supports('selector(::part(foo):is(ul))');
                out.selUserValid = CSS.supports('selector(:user-valid)');
                out.selUserInvalid = CSS.supports('selector(:user-invalid)');

                // 2. :focus-visible timing BEFORE focus event + UA rule + non-text inputs
                const btn = document.getElementById('btn');
                let fvInsideFocus = false;
                let outlineInsideFocus = '';
                btn.addEventListener('focus', () => {
                    fvInsideFocus = btn.matches(':focus-visible');
                    outlineInsideFocus = getComputedStyle(btn).outlineColor;
                });
                btn.focus();
                out.fvInsideFocus = fvInsideFocus;
                out.outlineInsideFocus = outlineInsideFocus;

                // Pointer modality: checkbox & range are NOT text-entry; text IS text-entry
                const chk = document.getElementById('chk');
                const rng = document.getElementById('rng');
                const txt = document.getElementById('txt');
                chk.dispatchEvent(new Event('pointerdown', { bubbles: true }));
                chk.dispatchEvent(new Event('pointerup', { bubbles: true }));
                chk.focus();
                out.chkFvAfterPointer = chk.matches(':focus-visible');
                rng.dispatchEvent(new Event('pointerdown', { bubbles: true }));
                rng.dispatchEvent(new Event('pointerup', { bubbles: true }));
                rng.focus();
                out.rngFvAfterPointer = rng.matches(':focus-visible');
                txt.dispatchEvent(new Event('pointerdown', { bubbles: true }));
                txt.dispatchEvent(new Event('pointerup', { bubbles: true }));
                txt.focus();
                out.txtFvAfterPointer = txt.matches(':focus-visible');

                // 3. :user-valid / :user-invalid lifecycle
                const frm = document.getElementById('frm');
                const fs = document.getElementById('fs');
                const req = document.getElementById('req');
                out.reqInitUserInvalid = req.matches(':user-invalid');
                out.frmNeverUserInvalid = !frm.matches(':user-invalid') && !frm.matches(':user-valid');
                out.fsNeverUserInvalid = !fs.matches(':user-invalid') && !fs.matches(':user-valid');
                req.dispatchEvent(new Event('input', { bubbles: true }));
                req.dispatchEvent(new Event('blur', { bubbles: true }));
                out.reqAfterBlurInvalid = req.matches(':user-invalid');
                req.value = 'a@b.com';
                out.reqAfterValidVal = req.matches(':user-valid') && !req.matches(':user-invalid');
                frm.reset();
                out.reqAfterReset = !req.matches(':user-valid') && !req.matches(':user-invalid');

                // 4. :dir(...) + <bdi> + :lang + :placeholder-shown + :modal disconnect
                const dirRtl = document.getElementById('dirRtl');
                const bdiLtr = document.getElementById('bdiLtr');
                const bdiRtl = document.getElementById('bdiRtl');
                out.dirRtlMatch = dirRtl.matches(':dir(RTL)') && !dirRtl.matches(':dir(ltr)') && !dirRtl.matches(':dir(center)');
                out.bdiLtrMatch = bdiLtr.matches(':dir(ltr)');
                out.bdiRtlMatch = bdiRtl.matches(':dir(rtl)');

                const langEl = document.getElementById('langEl');
                out.langValid = langEl.matches(':lang(en)');
                out.langTooLongSubtag = langEl.matches(':lang(en-abcdefghi)');

                const phEmpty = document.getElementById('phEmpty');
                const phNonEmpty = document.getElementById('phNonEmpty');
                // HTML §4.15.3 / WPT placeholder-shown.html: empty `placeholder=""` matches when value is empty.
                out.phEmptyShown = phEmpty.matches(':placeholder-shown');
                out.phNonEmptyShown = phNonEmpty.matches(':placeholder-shown');

                const dlg = document.getElementById('dlg');
                dlg.showModal();
                out.dlgModalBefore = dlg.matches(':modal');
                dlg.parentNode.removeChild(dlg);
                out.dlgModalAfterRemove = dlg.matches(':modal');

                return out;
            })()"#,
        )
        .unwrap();
    let v = out;
    assert_eq!(v["selDesc"], true);
    assert_eq!(v["selStar"], true);
    assert_eq!(v["selId"], true);
    assert_eq!(v["selAttr"], true);
    assert_eq!(v["selFV"], true);
    assert_eq!(v["selHas"], true);
    assert_eq!(v["selState"], true);
    assert_eq!(v["selDirUnknown"], true);
    assert_eq!(v["selNestedHas"], false);
    assert_eq!(v["selHostComplex"], false);
    assert_eq!(v["selPartIs"], false);
    assert_eq!(v["selUserValid"], true);
    assert_eq!(v["selUserInvalid"], true);
    assert_eq!(v["fvInsideFocus"], true);
    assert_eq!(v["outlineInsideFocus"], "rgb(12, 34, 56)");
    assert_eq!(v["chkFvAfterPointer"], false);
    assert_eq!(v["rngFvAfterPointer"], false);
    assert_eq!(v["txtFvAfterPointer"], true);
    assert_eq!(v["reqInitUserInvalid"], false);
    assert_eq!(v["frmNeverUserInvalid"], true);
    assert_eq!(v["fsNeverUserInvalid"], true);
    assert_eq!(v["reqAfterBlurInvalid"], true);
    assert_eq!(v["reqAfterValidVal"], true);
    assert_eq!(v["reqAfterReset"], true);
    assert_eq!(v["dirRtlMatch"], true);
    assert_eq!(v["bdiLtrMatch"], true);
    assert_eq!(v["bdiRtlMatch"], true);
    assert_eq!(v["langValid"], true);
    assert_eq!(v["langTooLongSubtag"], false);
    assert_eq!(v["phEmptyShown"], true);
    assert_eq!(v["phNonEmptyShown"], true);
    assert_eq!(v["dlgModalBefore"], true);
    assert_eq!(v["dlgModalAfterRemove"], false);
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn phase9a_properties_values_waapi_transitions_and_at_property() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><head><style>
            @property --vp-len {
                syntax: "<length>";
                inherits: false;
                initial-value: 10vw;
            }
            @property --len { syntax: "<length>"; inherits: false; initial-value: 0px; }
            @property --ang { syntax: "<angle>"; inherits: false; initial-value: 0deg; }
            @property --int { syntax: "<integer>"; inherits: false; initial-value: 0; }
            @property --lp { syntax: "<length-percentage>"; inherits: false; initial-value: 0px; }
            @property --res { syntax: "<resolution>"; inherits: false; initial-value: 1dppx; }
            @property --tm { syntax: "<time>"; inherits: false; initial-value: 0s; }
            @property --col { syntax: "<color>"; inherits: false; initial-value: rgb(0, 0, 0); }
            @property --list { syntax: "<length>#"; inherits: false; initial-value: 0px; }
            @property --tr-x { syntax: "<length>"; inherits: false; initial-value: 0px; }
            #tr { --tr-x: 10px; transition: --tr-x 1000ms linear; }
            #tr.go { --tr-x: 110px; }
        </style></head><body>
            <div id="el"></div>
            <div id="tr"></div>
        </body></html>"#,
    );
    let script = r#"async () => {
        const el = document.getElementById('el');
        const tr = document.getElementById('tr');
        const out = {};

        // 1. CSSPropertyRule prototype chain + @property viewport initial-value
        out.propRuleProto = Object.getPrototypeOf(CSSPropertyRule) === CSSRule;
        const vpStr = getComputedStyle(el).getPropertyValue('--vp-len');
        const expectedVp = window.innerWidth * 0.1;
        out.vpLenMatchesVw = vpStr.endsWith('px') && Math.abs(parseFloat(vpStr) - expectedVp) < 0.05 && expectedVp > 0;

        // 2. WAAPI typed interpolation at paused midpoint currentTime=500
        const aLen = el.animate({ '--len': ['10px', '30px'] }, { duration: 1000 });
        aLen.pause(); aLen.currentTime = 500;
        out.lenMid = getComputedStyle(el).getPropertyValue('--len');
        aLen.cancel();

        const aAng = el.animate({ '--ang': ['0deg', '1turn'] }, { duration: 1000 });
        aAng.pause(); aAng.currentTime = 250;
        out.angQuarter = getComputedStyle(el).getPropertyValue('--ang');
        aAng.cancel();

        const aInt = el.animate({ '--int': ['0', '3'] }, { duration: 1000 });
        aInt.pause(); aInt.currentTime = 500;
        out.intHalf = getComputedStyle(el).getPropertyValue('--int');
        aInt.cancel();

        const aLp = el.animate({ '--lp': ['10px', '50%'] }, { duration: 1000 });
        aLp.pause(); aLp.currentTime = 500;
        out.lpMid = getComputedStyle(el).getPropertyValue('--lp');
        aLp.cancel();

        const aRes = el.animate({ '--res': ['1dppx', '3dppx'] }, { duration: 1000 });
        aRes.pause(); aRes.currentTime = 500;
        out.resMid = getComputedStyle(el).getPropertyValue('--res');
        aRes.cancel();

        const aTm = el.animate({ '--tm': ['0s', '2000ms'] }, { duration: 1000 });
        aTm.pause(); aTm.currentTime = 500;
        out.tmMid = getComputedStyle(el).getPropertyValue('--tm');
        aTm.cancel();

        const aCol = el.animate({ '--col': ['rgb(0, 0, 0)', 'rgb(200, 100, 50)'] }, { duration: 1000 });
        aCol.pause(); aCol.currentTime = 500;
        out.colMid = getComputedStyle(el).getPropertyValue('--col');
        aCol.cancel();

        const aList = el.animate({ '--list': ['10px, 20px', '30px, 60px'] }, { duration: 1000 });
        aList.pause(); aList.currentTime = 500;
        out.listMid = getComputedStyle(el).getPropertyValue('--list');
        aList.cancel();

        // 3. composite: "add" + iterationComposite: "accumulate"
        el.style.setProperty('--len', '100px');
        const aAdd = el.animate({ '--len': ['10px', '30px'] }, { duration: 1000, composite: 'add' });
        aAdd.pause(); aAdd.currentTime = 500;
        out.lenAdd = getComputedStyle(el).getPropertyValue('--len');
        aAdd.cancel();
        el.style.removeProperty('--len');

        const aAcc = el.animate({ '--len': ['0px', '50px'] }, { duration: 1000, iterations: 3, iterationComposite: 'accumulate' });
        aAcc.pause(); aAcc.currentTime = 1500;
        out.lenAccum = getComputedStyle(el).getPropertyValue('--len');
        aAcc.cancel();

        // 4. Synchronous CSSTransition generation on registered custom property
        out.trBefore = getComputedStyle(tr).getPropertyValue('--tr-x');
        let sawRun = false;
        tr.addEventListener('transitionrun', (e) => {
            if (e.propertyName === '--tr-x') sawRun = true;
        });
        tr.classList.add('go');
        const anims = tr.getAnimations();
        out.trCount = anims.length;
        if (anims.length > 0) {
            const t0 = anims[0];
            out.trIsCssTransition = t0 instanceof CSSTransition && t0 instanceof Animation;
            out.trPropName = t0.transitionProperty;
            t0.pause();
            t0.currentTime = 500;
            out.trMid = getComputedStyle(tr).getPropertyValue('--tr-x');
        }
        await Promise.resolve();
        await Promise.resolve();
        out.sawRun = sawRun;

        return out;
    }"#;
    let res = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = res.value.unwrap();
    assert_eq!(v["propRuleProto"], true);
    assert_eq!(v["vpLenMatchesVw"], true);
    assert_eq!(v["lenMid"], "20px");
    assert_eq!(v["angQuarter"], "90deg");
    assert_eq!(v["intHalf"], "2");
    assert_eq!(v["lpMid"], "calc(25% + 5px)");
    assert_eq!(v["resMid"], "2dppx");
    assert_eq!(v["tmMid"], "1s");
    assert_eq!(v["colMid"], "rgb(100, 50, 25)");
    assert_eq!(v["listMid"], "20px, 40px");
    assert_eq!(v["lenAdd"], "120px");
    assert_eq!(v["lenAccum"], "75px");
    assert_eq!(v["trBefore"], "10px");
    assert_eq!(v["trCount"], 1);
    assert_eq!(v["trIsCssTransition"], true);
    assert_eq!(v["trPropName"], "--tr-x");
    assert_eq!(v["trMid"], "60px");
    assert_eq!(v["sawRun"], true);
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn phase9a_cssom_link_disabled_import_decl_keyframes_medialist_ffv() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><head>
            <style title=""></style>
            <style title="Preferred">#pref { color: rgb(0, 128, 0); }</style>
            <style title="Not preferred">#pref { color: rgb(255, 0, 0); }</style>
            <link id="lnk" title="alt" rel="alternate stylesheet" disabled href="data:text/css,.lnkTgt { color: rgb(0, 128, 0); }">
            <style id="impStyle">@import "data:text/css,.imp { color: rgb(255, 0, 0); }" layer(foo) supports(display: flex) screen;</style>
            <style id="impFalse">@import "data:text/css,.x{}" supports(not (display: flex));</style>
            <style id="ffvStyle">
                @font-feature-values test_family {
                    @annotation { the_first: 6; }
                    @styleset { yo: 7; di: 10 9 4 5; }
                }
            </style>
        </head><body>
            <div id="pref"></div>
            <div id="lnkTgt" class="lnkTgt"></div>
            <div id="impTgt" class="imp"></div>
            <div id="declEl"></div>
        </body></html>"#,
    );
    let script = r#"async () => {
        const out = {};

        // 1. StyleSheet.title & preferred stylesheet set
        const styles = document.querySelectorAll('style');
        out.emptyTitleNull = styles[0].sheet.title === null;
        out.prefTitle = styles[1].sheet.title;
        out.prefColor = getComputedStyle(document.getElementById('pref')).color;

        // 2. HTMLLinkElement.disabled explicitly-enabled flag & clone isolation
        const lnk = document.getElementById('lnk');
        out.lnkInitDisabled = lnk.disabled;
        out.lnkInitSheetNull = lnk.sheet === null;
        const loaded = new Promise(r => { lnk.onload = r; });
        lnk.disabled = false;
        await loaded;
        const sh = lnk.sheet;
        out.lnkOwnerBefore = sh && sh.ownerNode === lnk;
        out.lnkColorEnabled = getComputedStyle(document.getElementById('lnkTgt')).color;
        const clone = lnk.cloneNode(false);
        lnk.disabled = true;
        out.lnkDetachedOwner = sh.ownerNode === null;
        out.lnkDetachedStillNotDisabled = sh.disabled === false;
        out.lnkColorDisabled = getComputedStyle(document.getElementById('lnkTgt')).color !== 'rgb(0, 128, 0)';
        // Clone must NOT inherit explicitly-enabled
        const cloneLoaded = new Promise(r => { clone.onload = r; });
        document.head.appendChild(clone);
        await cloneLoaded;
        out.cloneDoesNotApply = getComputedStyle(document.getElementById('lnkTgt')).color !== 'rgb(0, 128, 0)';
        clone.remove();

        // 3. CSSImportRule: parentStyleSheet, unlink, insertRule->computed, layerName, supportsText
        const impSheet = document.getElementById('impStyle').sheet;
        const impRule = impSheet.cssRules[0];
        out.impLayer = impRule.layerName;
        out.impSupports = impRule.supportsText;
        out.impMedia = impRule.media.mediaText;
        out.impParent = impRule.styleSheet.parentStyleSheet === impSheet;
        out.impFalseNull = document.getElementById('impFalse').sheet.cssRules[0].styleSheet === null;
        impRule.styleSheet.insertRule('.imp { color: rgb(0, 128, 0); }', impRule.styleSheet.cssRules.length);
        out.impComputedUpdated = getComputedStyle(document.getElementById('impTgt')).color;
        const childSh = impRule.styleSheet;
        impSheet.deleteRule(0);
        out.impUnlinked = childSh.parentStyleSheet === null;

        // 4. CSSStyleDeclaration: OOB undefined, invalid negative no-MR, shorthand !important, removeProperty("all")
        const el = document.getElementById('declEl');
        let mrCount = 0;
        const mo = new MutationObserver((rs) => { mrCount += rs.length; });
        mo.observe(el, { attributes: true });
        el.style.width = '-100px';
        await Promise.resolve();
        out.negWidthNoMr = mrCount === 0 && el.style.width === '';

        el.style.cssText = 'padding: 10px !important; padding-left: 20px;';
        out.importantPaddingLeft = el.style.getPropertyValue('padding-left');
        out.oobUndefined = el.style[99] === undefined;
        out.itemOobEmpty = el.style.item(99) === '';
        el.style.setProperty('--keep', '1');
        el.style.removeProperty('all');
        out.removeAllKeptCustom = el.style.getPropertyValue('--keep') === '1' && el.style.getPropertyValue('padding-top') === '';

        // 5. CSS.supports unescaped !
        out.supportsBangFalse = CSS.supports('margin-top', '!invalid') === false;

        // 6. CSSKeyframesRule.cssText quoting
        const kfSt = document.createElement('style');
        kfSt.textContent = '@keyframes "initial" {} @keyframes "abcd" {}';
        document.head.appendChild(kfSt);
        out.kfInitialQuoted = kfSt.sheet.cssRules[0].cssText.replace(/\s/g, '') === '@keyframes"initial"{}';
        out.kfIdentUnquoted = kfSt.sheet.cssRules[1].cssText.replace(/\s/g, '') === '@keyframesabcd{}';

        // 7. MediaList
        const ml = kfSt.sheet.media;
        ml.mediaText = 'screen, bad$, print, screen';
        out.mlInvalidNotAll = ml.item(1) === 'not all';
        ml.appendMedium('a, b');
        out.mlAppendCommaNoop = ml.length === 4;
        ml.deleteMedium('SCREEN');
        out.mlDeleteAll = ml.length === 2 && ml.mediaText === 'not all, print';
        let del0Threw = false;
        try { ml.deleteMedium(); } catch (e) { del0Threw = e instanceof TypeError; }
        out.mlDel0Threw = del0Threw;

        // 8. CSSFontFeatureValuesRule
        const ffv = document.getElementById('ffvStyle').sheet.cssRules[0];
        out.ffvType = ffv.type;
        out.ffvFamily = ffv.fontFamily;
        out.ffvAnn = ffv.annotation.get('the_first');
        out.ffvDi = ffv.styleset.get('di');
        ffv.styleset.set('di', 43);
        out.ffvSetSingle = ffv.styleset.get('di');
        ffv.fontFamily = 'changed_family';
        out.ffvFamilyChanged = ffv.fontFamily;

        return out;
    }"#;
    let res = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = res.value.unwrap();
    assert_eq!(v["emptyTitleNull"], true);
    assert_eq!(v["prefTitle"], "Preferred");
    assert_eq!(v["prefColor"], "rgb(0, 128, 0)");
    assert_eq!(v["lnkInitDisabled"], true);
    assert_eq!(v["lnkInitSheetNull"], true);
    assert_eq!(v["lnkOwnerBefore"], true);
    assert_eq!(v["lnkColorEnabled"], "rgb(0, 128, 0)");
    assert_eq!(v["lnkDetachedOwner"], true);
    assert_eq!(v["lnkDetachedStillNotDisabled"], true);
    assert_eq!(v["lnkColorDisabled"], true);
    assert_eq!(v["cloneDoesNotApply"], true);
    assert_eq!(v["impLayer"], "foo");
    assert_eq!(v["impSupports"], "display: flex");
    assert_eq!(v["impMedia"], "screen");
    assert_eq!(v["impParent"], true);
    assert_eq!(v["impFalseNull"], true);
    assert_eq!(v["impComputedUpdated"], "rgb(0, 128, 0)");
    assert_eq!(v["impUnlinked"], true);
    assert_eq!(v["negWidthNoMr"], true);
    assert_eq!(v["importantPaddingLeft"], "10px");
    assert_eq!(v["oobUndefined"], true);
    assert_eq!(v["itemOobEmpty"], true);
    assert_eq!(v["removeAllKeptCustom"], true);
    assert_eq!(v["supportsBangFalse"], true);
    assert_eq!(v["kfInitialQuoted"], true);
    assert_eq!(v["kfIdentUnquoted"], true);
    assert_eq!(v["mlInvalidNotAll"], true);
    assert_eq!(v["mlAppendCommaNoop"], true);
    assert_eq!(v["mlDeleteAll"], true);
    assert_eq!(v["mlDel0Threw"], true);
    assert_eq!(v["ffvType"], 14);
    assert_eq!(v["ffvFamily"], "test_family");
    assert_eq!(v["ffvAnn"], serde_json::json!([6]));
    assert_eq!(v["ffvDi"], serde_json::json!([10, 9, 4, 5]));
    assert_eq!(v["ffvSetSingle"], serde_json::json!([43]));
    assert_eq!(v["ffvFamilyChanged"], "changed_family");
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn phase9a_intersection_observer_and_cssom_view() {
    let mut rt = setup_runtime(
        r#"<!doctype html><html><head><style>
            body { margin: 0; }
            #cpWrap { padding: 8px; width: 0px; height: 0px; }
            #cpTgt { width: 100px; height: 100px; }
            #smScr { width: 100px; height: 100px; overflow: hidden; clip-path: inset(10%); }
            #smSpc { width: 50px; height: 100px; }
            #smTgt { width: 50px; height: 50px; }
            #zOuter { zoom: 2; }
            #zInner { zoom: 2; }
            #zHidden { display: none; }
            .inlineBox { position: relative; width: 200px; padding: 16px; }
            #smoothBox { width: 200px; height: 100px; overflow: auto; }
            #smoothInner { width: 1000px; height: 600px; }
            #spOuter { overflow: scroll; height: 100px; }
            #spRel { position: relative; }
            #spInner { overflow: scroll; height: 50px; }
            #spAbs { position: absolute; }
            #spFix { position: fixed; }
            #rotFrame { width: 200px; height: 200px; display: block; transform: rotateX(90deg); }
            #visFrame { width: 200px; height: 200px; display: block; border: 0; }
            #zoomScroll { width: 200px; height: 200px; overflow: hidden; }
            #zoomChild { width: 50px; height: 50px; zoom: 4; }
        </style></head><body>
            <div id="cpWrap"><div id="cpTgt"></div></div>
            <div id="smScr"><div id="smSpc"></div><div id="smTgt"></div></div>
            <div id="zOuter"><div id="zInner"><div id="zVis"></div><div id="zHidden"></div></div></div>
            <div class="inlineBox"><br><span id="eSp1"></span><span id="rSp1">ref</span></div>
            <div class="inlineBox">offset<br>offset<span id="eSp2"></span><span id="rSp2">ref</span></div>
            <div id="smoothBox"><div id="smoothInner"></div></div>
            <div id="spOuter"><div id="spRel"><div id="spInner">
                <div id="spNorm"></div>
                <div id="spAbs"></div>
                <div id="spFix"></div>
            </div></div></div>
            <iframe id="rotFrame" srcdoc="<div id='it' style='width:100px;height:100px'></div>"></iframe>
            <iframe id="visFrame" srcdoc="<body style='margin:0'><div style='height:400px'></div><div id='off' style='width:50px;height:50px'></div></body>"></iframe>
            <div id="zoomScroll"><div id="zoomChild"></div></div>
        </body></html>"#,
    );
    let script = r#"async () => {
        const out = {};

        // 1. IntersectionObserverEntry exists (note: finalize_gen Chrome 157 shape_fix enforces .length === 0)
        out.ioeTypeof = typeof IntersectionObserverEntry;

        // 2. clip-path: inset(1000px) & display:none zero rootBounds
        const cpWrap = document.getElementById('cpWrap');
        const cpTgt = document.getElementById('cpTgt');
        const entries = [];
        const io = new IntersectionObserver(es => entries.push(...es));
        io.observe(cpTgt);
        await new Promise(r => setTimeout(r, 20));
        out.cpInit = entries[entries.length - 1]?.isIntersecting === true;
        cpWrap.style.clipPath = 'inset(1000px)';
        await new Promise(r => setTimeout(r, 20));
        out.cpHidden = entries[entries.length - 1]?.isIntersecting === false;
        cpWrap.style.clipPath = '';
        await new Promise(r => setTimeout(r, 20));
        cpTgt.style.display = 'none';
        await new Promise(r => setTimeout(r, 20));
        const dn = entries[entries.length - 1];
        out.dnZeroRoot = dn && dn.isIntersecting === false && dn.rootBounds.width === 0 && dn.rootBounds.height === 0;
        io.disconnect();

        // 3. scroll-margin + clip-path: inset(10%) -> ratio === 0.2
        const smEntries = [];
        const smIo = new IntersectionObserver(es => smEntries.push(...es), { scrollMargin: '20px' });
        smIo.observe(document.getElementById('smTgt'));
        await new Promise(r => setTimeout(r, 20));
        out.smClipRatio = smEntries[0] ? Math.round(smEntries[0].intersectionRatio * 100) / 100 : -1;
        smIo.disconnect();

        // 4. 3D perpendicular rotated iframe (rotateX(90deg)) -> isIntersecting === false
        const rotFrame = document.getElementById('rotFrame');
        rotFrame.srcdoc = '<body style="margin:0"><div id="it" style="width:100px;height:100px"></div></body>';
        await new Promise(r => setTimeout(r, 10));
        const it = rotFrame.contentDocument && rotFrame.contentDocument.getElementById('it');
        if (it) {
            const rotEntries = [];
            const rotIo = new IntersectionObserver(es => rotEntries.push(...es));
            rotIo.observe(it);
            await new Promise(r => setTimeout(r, 20));
            out.rot90NotIntersecting = rotEntries.length > 0 && rotEntries[rotEntries.length - 1].isIntersecting === false;
            rotIo.disconnect();
        } else {
            out.rot90NotIntersecting = false;
        }

        // 4b. Non-rotated iframe viewport clipping + zoom-scaled-target (zoom: 4 -> 200x200 rect, ratio 1)
        const visFrame = document.getElementById('visFrame');
        visFrame.srcdoc = '<body style="margin:0"><div style="height:400px"></div><div id="off" style="width:50px;height:50px"></div></body>';
        await new Promise(r => setTimeout(r, 10));
        const off = visFrame.contentDocument && visFrame.contentDocument.getElementById('off');
        if (off) {
            const offEntries = [];
            const offIo = new IntersectionObserver(es => offEntries.push(...es));
            offIo.observe(off);
            await new Promise(r => setTimeout(r, 20));
            out.iframeClippedOut = offEntries.length > 0 && offEntries[offEntries.length - 1].isIntersecting === false;
            offIo.disconnect();
        } else {
            out.iframeClippedOut = false;
        }
        const zEntries = [];
        const zIo = new IntersectionObserver(es => zEntries.push(...es), { root: document.getElementById('zoomScroll') });
        zIo.observe(document.getElementById('zoomChild'));
        await new Promise(r => setTimeout(r, 20));
        out.zoomTargetRatio = zEntries[0] ? Math.round(zEntries[0].intersectionRatio * 100) / 100 : -1;
        zIo.disconnect();

        // 5. Element.currentCSSZoom
        out.zoomVis = document.getElementById('zVis').currentCSSZoom;
        out.zoomHidden = document.getElementById('zHidden').currentCSSZoom;

        // 6. Empty inline anchor offsetTop / offsetLeft
        const e1 = document.getElementById('eSp1'), r1 = document.getElementById('rSp1');
        const e2 = document.getElementById('eSp2'), r2 = document.getElementById('rSp2');
        out.emptyInline1 = e1.offsetLeft === r1.offsetLeft && e1.offsetTop === r1.offsetTop;
        out.emptyInline2 = e2.offsetLeft === r2.offsetLeft && e2.offsetTop === r2.offsetTop;

        // 7. scroll-behavior validation + smooth rAF stepping
        out.sbValid = CSS.supports('scroll-behavior', 'auto') && CSS.supports('scroll-behavior', 'smooth') && !CSS.supports('scroll-behavior', 'bogus');
        const sb = document.getElementById('smoothBox');
        sb.scrollTo({ left: 300, top: 200, behavior: 'smooth' });
        out.smoothNotImmediate = sb.scrollLeft < 300 && sb.scrollTop < 200;
        await new Promise(r => setTimeout(r, 120));
        out.smoothFinal = sb.scrollLeft === 300 && sb.scrollTop === 200;

        return out;
    }"#;
    let res = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    let v = res.value.unwrap();
    assert_eq!(v["ioeTypeof"], "function");
    assert_eq!(v["cpInit"], true);
    assert_eq!(v["cpHidden"], true);
    assert_eq!(v["dnZeroRoot"], true);
    assert_eq!(v["smClipRatio"], 0.2);
    assert_eq!(v["rot90NotIntersecting"], true);
    assert_eq!(v["iframeClippedOut"], true);
    assert_eq!(v["zoomTargetRatio"], 1.0);
    assert_eq!(v["zoomVis"], 4.0);
    assert_eq!(v["zoomHidden"], 1.0);
    assert_eq!(v["emptyInline1"], true);
    assert_eq!(v["emptyInline2"], true);
    assert_eq!(v["sbValid"], true);
    assert_eq!(v["smoothNotImmediate"], true);
    assert_eq!(v["smoothFinal"], true);
}
