//! Installer half of `HTMLElement` / `Element` / `Document` /
//! `DocumentFragment` / `SVGElement` common-member bindings.
//!
//! Split out of `htmlelement_api.rs` so both files stay well below the
//! production-line ceiling while `htmlelement_external_refs()` keeps its
//! snapshot callback indices untouched.

use super::finalize::{obj_helpers, ObjHelpers};
use super::finalize_window::{alloc_patch_slot, define_accessor, make_native_fn};
use super::htmlelement_api::{
    cb_aria_swallow_get, cb_aria_swallow_set, cb_const_get, cb_ht_call, cb_ht_get, cb_ht_set,
    get_own_desc, has_own, install_on_handler,
};
use super::reflect::install_elem_reflector;
use super::stylemap_api::install_stylemap_api;
use super::value_families::define_method_on;
use v8::{Local, Name, PropertyAttribute};

fn new_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, "WeakMap").unwrap();
    let ctor = Local::<v8::Function>::try_from(global.get(scope, k.into())?).ok()?;
    ctor.new_instance(scope, &[])
}

fn get_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, name).unwrap();
    let ctor = Local::<v8::Object>::try_from(global.get(scope, k.into())?).ok()?;
    let pk = v8::String::new(scope, "prototype").unwrap();
    Local::<v8::Object>::try_from(ctor.get(scope, pk.into())?).ok()
}

fn tag_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    tag: i32,
    htctx: Local<v8::Array>,
) -> Local<'s, v8::Value> {
    let p = v8::Array::new(scope, 2);
    let tv: Local<v8::Value> = v8::Integer::new(scope, tag).into();
    p.set_index(scope, 0, tv);
    p.set_index(scope, 1, htctx.into());
    alloc_patch_slot(scope, global, p.into())
}

#[rustfmt::skip]
const ON_HT: &[&str] = &[
    "onabort", "onbeforeinput", "onbeforematch", "onbeforetoggle", "onblur", "oncancel",
    "oncanplay", "oncanplaythrough", "onchange", "onclick", "onclose", "oncommand",
    "oncontentvisibilityautostatechange", "oncontextlost", "oncontextmenu", "oncontextrestored",
    "oncuechange", "ondblclick", "ondrag", "ondragend", "ondragenter", "ondragleave",
    "ondragover", "ondragstart", "ondrop", "ondurationchange", "onemptied", "onended", "onerror",
    "onfocus", "onformdata", "oninput", "oninvalid", "onkeydown", "onkeypress", "onkeyup",
    "onload", "onloadeddata", "onloadedmetadata", "onloadstart", "onmousedown", "onmouseenter",
    "onmouseleave", "onmousemove", "onmouseout", "onmouseover", "onmouseup", "onmousewheel",
    "onpause", "onplay", "onplaying", "onprogress", "onratechange", "onreset", "onresize",
    "onscroll", "onscrollend", "onsecuritypolicyviolation", "onseeked", "onseeking", "onselect",
    "onslotchange", "onstalled", "onsubmit", "onsuspend", "ontimeupdate", "ontoggle",
    "onvolumechange", "onwaiting", "onwebkitanimationend", "onwebkitanimationiteration",
    "onwebkitanimationstart", "onwebkittransitionend", "onwheel", "onauxclick",
    "ongotpointercapture", "onlostpointercapture", "onpointerdown", "onpointermove",
    "onpointerup", "onpointercancel", "onpointerover", "onpointerout", "onpointerenter",
    "onpointerleave", "onselectstart", "onselectionchange", "onanimationcancel", "onanimationend",
    "onanimationiteration", "onanimationstart", "ontransitionrun", "ontransitionstart",
    "ontransitionend", "ontransitioncancel", "onbeforexrselect", "oncopy", "oncut", "onpaste",
];

#[rustfmt::skip]
const ON_DOC: &[&str] = &[
    "onabort", "onanimationcancel", "onanimationend", "onanimationiteration", "onanimationstart",
    "onauxclick", "onbeforecopy", "onbeforecut", "onbeforeinput", "onbeforematch",
    "onbeforepaste", "onbeforetoggle", "onbeforexrselect", "onblur", "oncancel", "oncanplay",
    "oncanplaythrough", "onchange", "onclick", "onclose", "oncommand",
    "oncontentvisibilityautostatechange", "oncontextlost", "oncontextmenu", "oncontextrestored",
    "oncopy", "oncuechange", "oncut", "ondblclick", "ondrag", "ondragend", "ondragenter",
    "ondragleave", "ondragover", "ondragstart", "ondrop", "ondurationchange", "onemptied",
    "onended", "onerror", "onfocus", "onformdata", "onfullscreenchange", "onfullscreenerror",
    "ongotpointercapture", "oninput", "oninvalid", "onkeydown", "onkeypress", "onkeyup",
    "onload", "onloadeddata", "onloadedmetadata", "onloadstart", "onlostpointercapture",
    "onmousedown", "onmouseenter", "onmouseleave", "onmousemove", "onmouseout", "onmouseover",
    "onmouseup", "onmousewheel", "onpaste", "onpause", "onplay", "onplaying", "onpointercancel",
    "onpointerdown", "onpointerenter", "onpointerleave", "onpointermove", "onpointerout",
    "onpointerover", "onpointerrawupdate", "onpointerup", "onprogress", "onratechange", "onreset",
    "onresize", "onscroll", "onscrollend", "onscrollsnapchange", "onscrollsnapchanging",
    "onsearch", "onsecuritypolicyviolation", "onseeked", "onseeking", "onselect",
    "onselectionchange", "onselectstart", "onslotchange", "onstalled", "onsubmit", "onsuspend",
    "ontimeupdate", "ontoggle", "ontransitioncancel", "ontransitionend", "ontransitionrun",
    "ontransitionstart", "onvolumechange", "onwaiting", "onwebkitanimationend",
    "onwebkitanimationiteration", "onwebkitanimationstart", "onwebkitfullscreenchange",
    "onwebkitfullscreenerror", "onwebkittransitionend", "onwheel",
];

const SVG_SHARE: &[&str] = &["dataset", "style", "tabIndex", "focus", "blur"];

enum HtSeat<'a> {
    Reflect(&'a str),
    Acc(&'a str, i32),
    Getter(&'a str, i32),
    Move(&'a str),
    On(&'a str),
    Ctor,
}

fn seat_on_ht(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    h: &ObjHelpers<'_>,
    ht: Local<v8::Object>,
    el: Local<v8::Object>,
    name: &str,
) {
    if let Some(d) = get_own_desc(scope, h, el, name) {
        let k = v8::String::new(scope, name).unwrap();
        let _ = h
            .def
            .call(scope, h.object.into(), &[ht.into(), k.into(), d.into()]);
        let _ = el.delete(scope, k.into());
    } else {
        install_on_handler(scope, global, h, ht, name, true);
    }
}

fn seat_relocate(
    scope: &mut v8::PinScope<'_, '_>,
    h: &ObjHelpers<'_>,
    ht: Local<v8::Object>,
    el: Local<v8::Object>,
    svg: Option<Local<v8::Object>>,
    name: &str,
) -> bool {
    let Some(d) = get_own_desc(scope, h, el, name) else {
        return false;
    };
    let k = v8::String::new(scope, name).unwrap();
    let _ = h
        .def
        .call(scope, h.object.into(), &[ht.into(), k.into(), d.into()]);
    if let Some(svg_p) = svg {
        if SVG_SHARE.contains(&name) && !has_own(scope, svg_p, name) {
            let _ = h
                .def
                .call(scope, h.object.into(), &[svg_p.into(), k.into(), d.into()]);
        }
    }
    let _ = el.delete(scope, k.into());
    true
}

/// Install `StylePropertyMap*` and the `HTMLElement`/`Element`/`Document`/
/// `DocumentFragment`/`SVGElement` common-member layer.
pub fn install_htmlelement_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(sctx) = install_stylemap_api(scope, global) else {
        return;
    };
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let (Some(ht), Some(el), Some(doc)) = (
        get_proto(scope, global, "HTMLElement"),
        get_proto(scope, global, "Element"),
        get_proto(scope, global, "Document"),
    ) else {
        return;
    };
    let frag = get_proto(scope, global, "DocumentFragment");
    let svg = get_proto(scope, global, "SVGElement");

    let (Some(wm_nonce), Some(wm_part), Some(wm_fg), Some(wm_aa)) = (
        new_wm(scope, global),
        new_wm(scope, global),
        new_wm(scope, global),
        new_wm(scope, global),
    ) else {
        return;
    };
    let htctx = v8::Array::new(scope, 6);
    htctx.set_index(scope, 0, wm_nonce.into());
    htctx.set_index(scope, 1, wm_part.into());
    htctx.set_index(scope, 2, wm_fg.into());
    htctx.set_index(scope, 3, wm_aa.into());
    htctx.set_index(scope, 4, sctx.into());
    let mk = v8::String::new(scope, "matches").unwrap();
    let nat_m = el
        .get(scope, mk.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    htctx.set_index(scope, 5, nat_m);

    // ---- HTMLElement.prototype in Chrome own order (HT.order)
    let mut seq: Vec<HtSeat<'_>> = vec![
        HtSeat::Reflect("title"),
        HtSeat::Reflect("lang"),
        HtSeat::Acc("translate", 0),
        HtSeat::Reflect("dir"),
        HtSeat::Reflect("hidden"),
        HtSeat::Reflect("inert"),
        HtSeat::Reflect("accessKey"),
        HtSeat::Reflect("draggable"),
        HtSeat::Acc("spellcheck", 1),
        HtSeat::Reflect("autocapitalize"),
        HtSeat::Acc("editContext", 9),
        HtSeat::Acc("contentEditable", 6),
        HtSeat::Reflect("enterKeyHint"),
        HtSeat::Getter("isContentEditable", 7),
        HtSeat::Reflect("inputMode"),
        HtSeat::Reflect("virtualKeyboardPolicy"),
        HtSeat::Move("offsetParent"),
        HtSeat::Move("offsetTop"),
        HtSeat::Move("offsetLeft"),
        HtSeat::Move("offsetWidth"),
        HtSeat::Move("offsetHeight"),
        HtSeat::Move("popover"),
        HtSeat::Move("innerText"),
        HtSeat::Acc("outerText", 8),
        HtSeat::Reflect("writingSuggestions"),
    ];
    for &on in ON_HT {
        seq.push(HtSeat::On(on));
    }
    seq.extend([
        HtSeat::Move("dataset"),
        HtSeat::Acc("nonce", 5),
        HtSeat::Reflect("autofocus"),
        HtSeat::Move("tabIndex"),
        HtSeat::Move("style"),
        HtSeat::Getter("attributeStyleMap", 11),
        HtSeat::Move("attachInternals"),
        HtSeat::Move("blur"),
        HtSeat::Move("click"),
        HtSeat::Move("focus"),
        HtSeat::Move("hidePopover"),
        HtSeat::Move("showPopover"),
        HtSeat::Move("togglePopover"),
        HtSeat::Acc("autocorrect", 2),
        HtSeat::On("onscrollsnapchange"),
        HtSeat::On("onscrollsnapchanging"),
        HtSeat::Acc("focusGroup", 4),
        HtSeat::Reflect("focusGroupStart"),
        HtSeat::Ctor,
        HtSeat::On("onpointerrawupdate"),
    ]);

    let ht_ctor_k = v8::String::new(scope, "HTMLElement").unwrap();
    let ht_ctor_v = global.get(scope, ht_ctor_k.into());
    for item in seq {
        match item {
            HtSeat::On(n) => seat_on_ht(scope, global, &h, ht, el, n),
            HtSeat::Move(n) => {
                seat_relocate(scope, &h, ht, el, svg, n);
            }
            HtSeat::Reflect(n) => {
                if !seat_relocate(scope, &h, ht, el, svg, n) && !has_own(scope, ht, n) {
                    install_elem_reflector(scope, &h, ht, "HTMLElement", n);
                }
            }
            HtSeat::Acc(n, tag) => {
                if !seat_relocate(scope, &h, ht, el, svg, n) && !has_own(scope, ht, n) {
                    let slot = tag_slot(scope, global, tag, htctx);
                    let g = make_native_fn(scope, cb_ht_get, &format!("get {n}"), 0, Some(slot));
                    let s = make_native_fn(scope, cb_ht_set, &format!("set {n}"), 1, Some(slot));
                    let k: Local<Name> = v8::String::new(scope, n).unwrap().into();
                    define_accessor(scope, &h, ht, k, g, s, true, true);
                }
            }
            HtSeat::Getter(n, tag) => {
                if !seat_relocate(scope, &h, ht, el, svg, n) && !has_own(scope, ht, n) {
                    let slot = tag_slot(scope, global, tag, htctx);
                    let g = make_native_fn(scope, cb_ht_get, &format!("get {n}"), 0, Some(slot));
                    let k: Local<Name> = v8::String::new(scope, n).unwrap().into();
                    define_accessor(scope, &h, ht, k, g, None, true, true);
                }
            }
            HtSeat::Ctor => {
                if let Some(cv) = ht_ctor_v {
                    let ck = v8::String::new(scope, "constructor").unwrap();
                    let _ = ht.delete(scope, ck.into());
                    let _ =
                        ht.define_own_property(scope, ck.into(), cv, PropertyAttribute::DONT_ENUM);
                }
            }
        }
    }

    // ---- arity alignment for relocated natives
    let lk = v8::String::new(scope, "length").unwrap();
    let vk = v8::String::new(scope, "value").unwrap();
    for name in [
        "attachInternals",
        "blur",
        "click",
        "focus",
        "showPopover",
        "togglePopover",
    ] {
        if let Some(d) = get_own_desc(scope, &h, ht, name) {
            if let Some(f) = d
                .get(scope, vk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let cur = f.get(scope, lk.into()).and_then(|v| v.int32_value(scope));
                if cur != Some(0) {
                    let zv: Local<v8::Value> = v8::Integer::new(scope, 0).into();
                    let _ = f.define_own_property(
                        scope,
                        lk.into(),
                        zv,
                        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                    );
                }
            }
        }
    }

    // ---- Element.prototype additions
    let add_const = |sc: &mut v8::PinScope<'_, '_>, name: &str, ctag: i32| {
        if !has_own(sc, el, name) {
            let d: Local<v8::Value> = v8::Integer::new(sc, ctag).into();
            let g = make_native_fn(sc, cb_const_get, &format!("get {name}"), 0, Some(d));
            let k: Local<Name> = v8::String::new(sc, name).unwrap().into();
            define_accessor(sc, &h, el, k, g, None, true, true);
        }
    };
    add_const(scope, "prefix", 0);
    if !has_own(scope, el, "part") {
        let slot = tag_slot(scope, global, 10, htctx);
        let g = make_native_fn(scope, cb_ht_get, "get part", 0, Some(slot));
        let s = make_native_fn(scope, cb_ht_set, "set part", 1, Some(slot));
        let k: Local<Name> = v8::String::new(scope, "part").unwrap().into();
        define_accessor(scope, &h, el, k, g, s, true, true);
    }
    add_const(scope, "assignedSlot", 3);
    add_const(scope, "clientTop", 1);
    add_const(scope, "clientLeft", 1);
    for on in ["onbeforecopy", "onbeforecut", "onbeforepaste", "onsearch"] {
        install_on_handler(scope, global, &h, el, on, false);
    }
    if !has_own(scope, el, "elementTiming") {
        install_elem_reflector(scope, &h, el, "Element", "elementTiming");
    }
    for on in [
        "onfullscreenchange",
        "onfullscreenerror",
        "onwebkitfullscreenchange",
        "onwebkitfullscreenerror",
    ] {
        install_on_handler(scope, global, &h, el, on, false);
    }
    for (name, len, tag) in [
        ("computedStyleMap", 0, 3),
        ("hasAttributeNS", 2, 0),
        ("moveBefore", 2, 4),
        ("requestFullscreen", 0, 7),
        ("requestPointerLock", 0, 10),
        ("scrollIntoViewIfNeeded", 0, 1),
        ("webkitMatchesSelector", 1, 2),
        ("webkitRequestFullScreen", 0, 8),
        ("webkitRequestFullscreen", 0, 9),
    ] {
        if !has_own(scope, el, name) {
            let slot = tag_slot(scope, global, tag, htctx);
            define_method_on(scope, el, name, len, cb_ht_call, Some(slot));
        }
    }
    add_const(scope, "currentCSSZoom", 2);
    if !has_own(scope, el, "ariaActionsElements") {
        let slot = tag_slot(scope, global, 3, htctx);
        let g = make_native_fn(scope, cb_ht_get, "get ariaActionsElements", 0, Some(slot));
        let s = make_native_fn(scope, cb_ht_set, "set ariaActionsElements", 1, Some(slot));
        let k: Local<Name> = v8::String::new(scope, "ariaActionsElements")
            .unwrap()
            .into();
        define_accessor(scope, &h, el, k, g, s, true, true);
    }
    for name in [
        "ariaActiveDescendantElement",
        "ariaControlsElements",
        "ariaDescribedByElements",
        "ariaDetailsElements",
        "ariaErrorMessageElements",
        "ariaFlowToElements",
        "ariaLabelledByElements",
    ] {
        if !has_own(scope, el, name) {
            let g = make_native_fn(scope, cb_aria_swallow_get, &format!("get {name}"), 0, None);
            let s = make_native_fn(scope, cb_aria_swallow_set, &format!("set {name}"), 1, None);
            let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
            define_accessor(scope, &h, el, k, g, s, true, true);
        }
    }
    if !has_own(scope, el, "ariaNotify") {
        let slot = tag_slot(scope, global, 11, htctx);
        define_method_on(scope, el, "ariaNotify", 1, cb_ht_call, Some(slot));
    }

    // ---- moveBefore on Document and DocumentFragment
    if !has_own(scope, doc, "moveBefore") {
        let slot = tag_slot(scope, global, 5, htctx);
        define_method_on(scope, doc, "moveBefore", 2, cb_ht_call, Some(slot));
    }
    if let Some(frag_p) = frag {
        if !has_own(scope, frag_p, "moveBefore") {
            let slot = tag_slot(scope, global, 6, htctx);
            define_method_on(scope, frag_p, "moveBefore", 2, cb_ht_call, Some(slot));
        }
    }

    // ---- uprw: classList & outerHTML
    let gk = v8::String::new(scope, "get").unwrap();
    let sk = v8::String::new(scope, "set").unwrap();
    for (name, tag) in [("classList", 12), ("outerHTML", 13)] {
        if let Some(d) = get_own_desc(scope, &h, el, name) {
            let has_val = d.has_own_property(scope, vk.into()) == Some(true);
            let get_f = d
                .get(scope, gk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok());
            let has_set = d
                .get(scope, sk.into())
                .map(|v| !v.is_undefined())
                .unwrap_or(false);
            if !has_val && !has_set {
                if let Some(gf) = get_f {
                    let slot = tag_slot(scope, global, tag, htctx);
                    let sf =
                        make_native_fn(scope, cb_ht_set, &format!("set {name}"), 1, Some(slot));
                    let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
                    define_accessor(scope, &h, el, k, Some(gf), sf, true, true);
                }
            }
        }
    }

    // ---- remove extra on* handlers Chrome 157 owns on no level
    for name in [
        "ondragexit",
        "onfocusin",
        "onfocusout",
        "ontouchcancel",
        "ontouchend",
        "ontouchmove",
        "ontouchstart",
    ] {
        let k = v8::String::new(scope, name).unwrap();
        if el.has_own_property(scope, k.into()) == Some(true) {
            let _ = el.delete(scope, k.into());
        }
        if doc.has_own_property(scope, k.into()) == Some(true) {
            let _ = doc.delete(scope, k.into());
        }
    }

    // ---- Document.prototype: all 110 on* (no inline fallback)
    for &on in ON_DOC {
        install_on_handler(scope, global, &h, doc, on, false);
    }

    // ---- SVGElement.prototype: 102 on* (with inline fallback) + nonce
    if let Some(svg_p) = svg {
        for &on in ON_HT {
            install_on_handler(scope, global, &h, svg_p, on, true);
        }
        for on in [
            "onscrollsnapchange",
            "onscrollsnapchanging",
            "onpointerrawupdate",
        ] {
            install_on_handler(scope, global, &h, svg_p, on, true);
        }
        if !has_own(scope, svg_p, "nonce") {
            let slot = tag_slot(scope, global, 5, htctx);
            let g = make_native_fn(scope, cb_ht_get, "get nonce", 0, Some(slot));
            let s = make_native_fn(scope, cb_ht_set, "set nonce", 1, Some(slot));
            let k: Local<Name> = v8::String::new(scope, "nonce").unwrap().into();
            define_accessor(scope, &h, svg_p, k, g, s, true, true);
        }
    }
}
