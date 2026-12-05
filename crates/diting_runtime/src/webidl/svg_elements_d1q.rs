//! Phase D1q: Native SVG element faces (21 interfaces: `SVGMarkerElement`,
//! `SVGAnimationElement`, `SVGTextContentElement`, `SVGFEDropShadowElement`,
//! `SVGPatternElement`, `SVGElement`, `SVGGraphicsElement`, `SVGGradientElement`,
//! `SVGAElement`, geometry & gradient & image/use/textPositioning faces) and
//! top-level [`install_svg_root`].
//!
//! Replaces lines 966–1562 of `svg_root.js`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::{set_bool, set_str};
use super::finalize_window::{make_native_fn, RawCb};
use super::svg_animated_d1q::{
    ctor_last, install_svg_animated_and_root, mk_svg_anim_enum, mk_svg_anim_length,
    mk_svg_anim_number, mk_svg_anim_par, mk_svg_anim_simple, mk_svg_anim_string,
};
use super::svg_lists_d1q::{install_svg_lists, mk_svg_string_list};
use super::svg_values_d1q::{
    check_svg_iface, el_get_attr, el_get_attr_ns, el_has_attr, el_rm_attr, el_set_attr, get_num,
    install_svg_values, is_proto_in_chain, set_num, svg_bag_ensure, svg_bag_get, svg_dacc,
    svg_dconst, svg_dmth, svg_proto, svg_throw_dom, svg_throw_type,
};

pub(crate) fn svg_elements_external_refs() -> [RawCb; 27] {
    [
        cb_el_anim_get,
        cb_marker_orient_type,
        cb_marker_set_orient_angle,
        cb_marker_set_orient_auto,
        cb_anim_el_target_get,
        cb_anim_el_on_get,
        cb_anim_el_on_set,
        cb_anim_el_noop,
        cb_anim_el_zero,
        cb_anim_el_simple_dur,
        cb_anim_el_start_time,
        cb_tc_neg_one,
        cb_tc_zero,
        cb_tc_char_oor,
        cb_tc_substr_len,
        cb_fe_drop_set_std_dev,
        cb_svg_el_owner_get,
        cb_svg_el_viewport_get,
        cb_svg_el_autofocus_get,
        cb_svg_el_autofocus_set,
        cb_svg_el_style_map_get,
        cb_gfx_viewport_get,
        cb_svga_str_get,
        cb_svga_str_set,
        cb_img_decoding_get,
        cb_img_decoding_set,
        cb_img_cors_and_decode,
    ]
}

const SVG_NS: &str = "http://www.w3.org/2000/svg";

fn wipe_face<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
    keep: &[&'static str],
) -> Vec<(&'static str, Local<'s, v8::Value>)> {
    let mut saved = Vec::new();
    let global = scope.get_current_context().global(scope);
    let Some(obj_ctor) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return saved;
    };
    let Some(names) = call_method(scope, obj_ctor, "getOwnPropertyNames", &[proto.into()])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return saved;
    };
    for i in 0..names.length() {
        let Some(k_val) = names.get_index(scope, i) else {
            continue;
        };
        let Some(k_js) = k_val.to_string(scope) else {
            continue;
        };
        let k_str = k_js.to_rust_string_lossy(scope);
        let k_nm: Local<Name> = k_js.into();
        let desc = proto.get_own_property_descriptor(scope, k_nm);
        for &kp in keep {
            if kp == k_str {
                if let Some(d) = desc.filter(|v| !v.is_undefined()) {
                    saved.push((kp, d));
                }
            }
        }
        if k_str != "constructor" {
            let can_del = desc
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| get_prop(scope, d, "configurable"))
                .map(|v| v.boolean_value(scope))
                .unwrap_or(true);
            if can_del {
                let _ = proto.delete(scope, k_js.into());
            }
        }
    }
    saved
}

fn restore_saved(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    saved: &[(&'static str, Local<'_, v8::Value>)],
    key: &str,
) {
    let Some(obj_ctor) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    for &(k, d) in saved {
        if k == key {
            let ks = v8_str(scope, k);
            let _ = call_method(
                scope,
                obj_ctor,
                "defineProperty",
                &[proto.into(), ks.into(), d],
            );
        }
    }
}

// ---------- Generic cached SVG animated view getter -------------------------
// `data` is a JS Object `{ prop, brand?, kind, attr?, dv?, du?, noPct?, kw?, def?, custom?, max?, pair?, pctDiv? }`
// `kind`:
//  0 = AnimLength, 1 = AnimEnum, 2 = AnimAngle, 3 = AnimPAR, 4 = AnimString,
//  5 = AnimNumber, 6 = AnimTransformList, 7 = AnimLengthList, 8 = AnimNumberList,
//  9 = AnimRect, 10 = StringList

unsafe extern "C" fn cb_el_anim_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(cfg) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(brand_s) = get_prop(scope, cfg, "brand")
        .filter(|v| v.is_string())
        .and_then(|v| v.to_string(scope))
    {
        let bname = brand_s.to_rust_string_lossy(scope);
        if check_svg_iface(scope, global, args.this().into(), &bname).is_none() {
            return;
        }
    }
    let prop = get_prop(scope, cfg, "prop")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let slot = format!("a63_{prop}");
    let bag = svg_bag_ensure(scope, global, args.this().into());
    if let Some(hit) = get_prop(scope, bag, &slot).filter(|v| !v.is_null_or_undefined()) {
        rv.set(hit);
        return;
    }
    let kind = get_num(scope, cfg, "kind").unwrap_or(0.0) as i32;
    let attr = get_prop(scope, cfg, "attr")
        .filter(|v| v.is_string())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| prop.clone());
    let this_el = args.this();
    let created: Local<v8::Value> =
        match kind {
            0 => {
                let def = match (get_num(scope, cfg, "dv"), get_num(scope, cfg, "du")) {
                    (Some(dv), Some(du)) => Some((dv, du as i32)),
                    _ => None,
                };
                let no_pct = get_prop(scope, cfg, "noPct")
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false);
                mk_svg_anim_length(scope, global, Some(this_el), &attr, def, no_pct).into()
            }
            1 => {
                let kw = get_prop(scope, cfg, "kw")
                    .filter(|v| !v.is_null_or_undefined())
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                let def = get_num(scope, cfg, "def").unwrap_or(0.0) as i32;
                let custom = get_prop(scope, cfg, "custom")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok());
                let max = get_num(scope, cfg, "max").unwrap_or(0.0) as i32;
                mk_svg_anim_enum(scope, global, Some(this_el), &attr, kw, def, custom, max).into()
            }
            2 => mk_svg_anim_simple(scope, global, "SVGAnimatedAngle", Some(this_el), &attr).into(),
            3 => mk_svg_anim_par(scope, global, Some(this_el)).into(),
            4 => mk_svg_anim_string(scope, global, Some(this_el), &attr).into(),
            5 => {
                let def = get_num(scope, cfg, "def");
                let pair = get_num(scope, cfg, "pair").map(|n| n as i32);
                let pct_div = get_prop(scope, cfg, "pctDiv")
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false);
                mk_svg_anim_number(scope, global, Some(this_el), &attr, def, pair, pct_div).into()
            }
            6 => mk_svg_anim_simple(
                scope,
                global,
                "SVGAnimatedTransformList",
                Some(this_el),
                &attr,
            )
            .into(),
            7 => mk_svg_anim_simple(scope, global, "SVGAnimatedLengthList", Some(this_el), &attr)
                .into(),
            8 => mk_svg_anim_simple(scope, global, "SVGAnimatedNumberList", Some(this_el), &attr)
                .into(),
            9 => mk_svg_anim_simple(scope, global, "SVGAnimatedRect", Some(this_el), &attr).into(),
            _ => mk_svg_string_list(scope, global, Some(this_el), &attr),
        };
    set_prop(scope, bag, &slot, created);
    rv.set(created);
}

fn cfg_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    prop: &str,
    kind: i32,
    brand: Option<&str>,
) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    set_str(scope, o, "prop", prop);
    set_num(scope, o, "kind", f64::from(kind));
    if let Some(b) = brand {
        set_str(scope, o, "brand", b);
    }
    o
}

fn def_anim_len(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
    prop: &str,
    dv: f64,
    du: i32,
    no_pct: bool,
) {
    let c = cfg_obj(scope, prop, 0, None);
    set_num(scope, c, "dv", dv);
    set_num(scope, c, "du", f64::from(du));
    set_bool(scope, c, "noPct", no_pct);
    svg_dacc(scope, proto, prop, cb_el_anim_get, None, Some(c.into()));
}

fn kw_map<'s>(scope: &mut v8::PinScope<'s, '_>, pairs: &[(&str, i32)]) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    for &(k, v) in pairs {
        let iv = v8::Integer::new(scope, v);
        set_prop(scope, o, k, iv.into());
    }
    o
}

#[allow(clippy::too_many_arguments)]
fn def_anim_enum(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
    prop: &str,
    attr: &str,
    kw: Option<Local<'_, v8::Object>>,
    def: i32,
    custom: Option<Local<'_, v8::Function>>,
    max: i32,
    brand: Option<&str>,
) {
    let c = cfg_obj(scope, prop, 1, brand);
    set_str(scope, c, "attr", attr);
    if let Some(k) = kw {
        set_prop(scope, c, "kw", k.into());
    }
    set_num(scope, c, "def", f64::from(def));
    if let Some(cf) = custom {
        set_prop(scope, c, "custom", cf.into());
    }
    set_num(scope, c, "max", f64::from(max));
    svg_dacc(scope, proto, prop, cb_el_anim_get, None, Some(c.into()));
}

fn def_anim_kind(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
    prop: &str,
    attr: &str,
    kind: i32,
    brand: Option<&str>,
) {
    let c = cfg_obj(scope, prop, kind, brand);
    set_str(scope, c, "attr", attr);
    svg_dacc(scope, proto, prop, cb_el_anim_get, None, Some(c.into()));
}

// ---------- SVGMarkerElement ------------------------------------------------

unsafe extern "C" fn cb_marker_orient_type(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set(v8::Integer::new(scope, 2).into());
        return;
    };
    let code = match el_get_attr(scope, el, "orient").as_deref() {
        Some("auto") => 1,
        Some("auto-start-reverse") => 0,
        _ => 2,
    };
    rv.set(v8::Integer::new(scope, code).into());
}

unsafe extern "C" fn cb_marker_set_orient_angle(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some((_, ang_proto)) = svg_proto(scope, global, "SVGAngle") else {
        return;
    };
    let arg0 = args.get(0);
    if !is_proto_in_chain(scope, arg0, ang_proto) {
        svg_throw_type(
            scope,
            "Failed to execute 'setOrientToAngle' on 'SVGMarkerElement': parameter 1 is not of type 'SVGAngle'.",
        );
        return;
    }
    let Ok(ao) = Local::<v8::Object>::try_from(arg0) else {
        return;
    };
    let vas = get_prop(scope, ao, "valueAsString")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    el_set_attr(scope, args.this(), "orient", &vas);
}

unsafe extern "C" fn cb_marker_set_orient_auto(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    el_set_attr(scope, args.this(), "orient", "auto");
}

// ---------- SVGAnimationElement ---------------------------------------------

unsafe extern "C" fn cb_anim_el_target_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let h = el_get_attr(scope, this, "href")
        .or_else(|| el_get_attr_ns(scope, this, "http://www.w3.org/1999/xlink", "href"));
    if let Some(href) = h.filter(|s| s.starts_with('#')) {
        if let Some(doc) = get_prop(scope, this, "ownerDocument")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let id_v = v8_str(scope, &href[1..]);
            if let Some(el) = call_method(scope, doc, "getElementById", &[id_v.into()])
                .filter(|v| !v.is_null_or_undefined())
            {
                rv.set(el);
                return;
            }
        }
    }
    rv.set_null();
}

unsafe extern "C" fn cb_anim_el_on_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let key = args
        .data()
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let global = scope.get_current_context().global(scope);
    if let Some(v) = svg_bag_get(scope, global, args.this().into())
        .and_then(|b| get_prop(scope, b, &key))
        .filter(|v| v.is_function())
    {
        rv.set(v);
    } else {
        rv.set_null();
    }
}

unsafe extern "C" fn cb_anim_el_on_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let key = args
        .data()
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    let val: Local<v8::Value> = if args.get(0).is_function() {
        args.get(0)
    } else {
        v8::null(scope).into()
    };
    set_prop(scope, bag, &key, val);
}

unsafe extern "C" fn cb_anim_el_noop(_: *const FunctionCallbackInfo) {}

unsafe extern "C" fn cb_anim_el_zero(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set(v8::Integer::new(scope, 0).into());
}

fn parse_simple_dur(s: &str) -> Option<f64> {
    let t = s.trim();
    let (num_s, factor) = if let Some(p) = t.strip_suffix("ms") {
        (p, 0.001)
    } else if let Some(p) = t.strip_suffix('s') {
        (p, 1.0)
    } else if let Some(p) = t.strip_suffix('m') {
        (p, 60.0)
    } else if let Some(p) = t.strip_suffix('h') {
        (p, 3600.0)
    } else {
        (t, 1.0)
    };
    let b = num_s.as_bytes();
    if b.is_empty() {
        return None;
    }
    let mut i = 0;
    let mut has_int = false;
    while i < b.len() && b[i].is_ascii_digit() {
        has_int = true;
        i += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == frac_start {
            return None;
        }
    } else if !has_int {
        return None;
    }
    if i != b.len() {
        return None;
    }
    num_s.parse::<f64>().ok().map(|v| v * factor)
}

unsafe extern "C" fn cb_anim_el_simple_dur(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let dur = el_get_attr(scope, args.this(), "dur").unwrap_or_default();
    match parse_simple_dur(&dur) {
        Some(sec) => rv.set(v8::Number::new(scope, sec).into()),
        None => svg_throw_dom(
            scope,
            "Failed to execute 'getSimpleDuration' on 'SVGAnimationElement': No simple duration defined.",
            "NotSupportedError",
        ),
    }
}

unsafe extern "C" fn cb_anim_el_start_time(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    svg_throw_dom(
        scope,
        "Failed to execute 'getStartTime' on 'SVGAnimationElement': No current interval.",
        "InvalidStateError",
    );
}

// ---------- SVGTextContentElement -------------------------------------------

unsafe extern "C" fn cb_tc_neg_one(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set(v8::Integer::new(scope, -1).into());
}

unsafe extern "C" fn cb_tc_zero(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set(v8::Integer::new(scope, 0).into());
}

unsafe extern "C" fn cb_tc_char_oor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let m = args
        .data()
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    svg_throw_dom(
        scope,
        &format!("Failed to execute '{m}' on 'SVGTextContentElement': The charnum provided (0) is out of range."),
        "IndexSizeError",
    );
}

unsafe extern "C" fn cb_tc_substr_len(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let a0 = args.get(0);
    let a1 = args.get(1);
    if a0.is_number()
        && a1.is_number()
        && a0.number_value(scope) == Some(0.0)
        && a1.number_value(scope) == Some(0.0)
    {
        rv.set(v8::Integer::new(scope, 0).into());
        return;
    }
    svg_throw_dom(
        scope,
        "Failed to execute 'getSubStringLength' on 'SVGTextContentElement': The charnum provided (0) is out of range.",
        "IndexSizeError",
    );
}

// ---------- SVGFEDropShadowElement ------------------------------------------

unsafe extern "C" fn cb_fe_drop_set_std_dev(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let x_v = args.get(0);
    let y_v = args.get(1);
    if x_v.is_undefined() || y_v.is_undefined() {
        svg_throw_type(
            scope,
            "Failed to execute 'setStdDeviation' on 'SVGFEDropShadowElement': The provided double value is non-finite.",
        );
        return;
    }
    let Some(nx) = x_v.number_value(scope) else {
        return;
    };
    let Some(ny) = y_v.number_value(scope) else {
        return;
    };
    if !nx.is_finite() || !ny.is_finite() {
        svg_throw_type(
            scope,
            "Failed to execute 'setStdDeviation' on 'SVGFEDropShadowElement': The provided double value is non-finite.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    let ov = v8::Array::new(scope, 2);
    let vx = v8::Number::new(scope, nx);
    let vy = v8::Number::new(scope, ny);
    ov.set_index(scope, 0, vx.into());
    ov.set_index(scope, 1, vy.into());
    set_prop(scope, bag, "sdOv", ov.into());
}

// ---------- SVGElement & SVGGraphicsElement ---------------------------------

fn is_svg_tag(
    scope: &mut v8::PinScope<'_, '_>,
    el_val: Local<'_, v8::Value>,
    tags: &[&str],
) -> bool {
    let Ok(eo) = Local::<v8::Object>::try_from(el_val) else {
        return false;
    };
    let ns = get_prop(scope, eo, "namespaceURI")
        .filter(|v| v.is_string())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope));
    if ns.as_deref() != Some(SVG_NS) {
        return false;
    }
    let ln = get_prop(scope, eo, "localName")
        .filter(|v| v.is_string())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope));
    let Some(l) = ln else { return false };
    tags.iter().any(|&t| t == l)
}

fn nearest_svg_ancestor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    start: Local<'_, v8::Object>,
    tags: &[&str],
) -> Option<Local<'s, v8::Object>> {
    let mut cur = get_prop(scope, start, "parentNode")?;
    for _ in 0..512 {
        if cur.is_null_or_undefined() {
            return None;
        }
        let eo = Local::<v8::Object>::try_from(cur).ok()?;
        if is_svg_tag(scope, eo.into(), tags) {
            return Some(eo);
        }
        cur = get_prop(scope, eo, "parentNode")?;
    }
    None
}

unsafe extern "C" fn cb_svg_el_owner_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(el) = check_svg_iface(scope, global, args.this().into(), "SVGElement") else {
        return;
    };
    if is_svg_tag(scope, el.into(), &["svg"]) {
        if let Some(pn) = get_prop(scope, el, "parentNode") {
            if is_svg_tag(scope, pn, &["foreignObject"]) {
                rv.set_null();
                return;
            }
        }
    }
    match nearest_svg_ancestor(scope, el, &["svg"]) {
        Some(anc) => rv.set(anc.into()),
        None => rv.set_null(),
    }
}

unsafe extern "C" fn cb_svg_el_viewport_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(el) = check_svg_iface(scope, global, args.this().into(), "SVGElement") else {
        return;
    };
    match nearest_svg_ancestor(scope, el, &["svg", "symbol", "image"]) {
        Some(anc) => rv.set(anc.into()),
        None => rv.set_null(),
    }
}

unsafe extern "C" fn cb_svg_el_autofocus_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(el) = check_svg_iface(scope, global, args.this().into(), "SVGElement") else {
        return;
    };
    rv.set_bool(el_has_attr(scope, el, "autofocus"));
}

unsafe extern "C" fn cb_svg_el_autofocus_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(el) = check_svg_iface(scope, global, args.this().into(), "SVGElement") else {
        return;
    };
    if args.get(0).boolean_value(scope) {
        el_set_attr(scope, el, "autofocus", "");
    } else {
        el_rm_attr(scope, el, "autofocus");
    }
}

unsafe extern "C" fn cb_svg_el_style_map_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(el) = check_svg_iface(scope, global, args.this().into(), "SVGElement") else {
        return;
    };
    if let Ok(hget) = Local::<v8::Function>::try_from(args.data()) {
        if let Some(res) = hget.call(scope, el.into(), &[]) {
            rv.set(res);
        }
    }
}

unsafe extern "C" fn cb_gfx_viewport_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let farthest = args.data().int32_value(scope).unwrap_or(0) == 1;
    let global = scope.get_current_context().global(scope);
    let Some(el) = check_svg_iface(scope, global, args.this().into(), "SVGGraphicsElement") else {
        return;
    };
    let mut found: Option<Local<v8::Object>> = None;
    let mut cur_opt = get_prop(scope, el, "parentNode");
    for _ in 0..512 {
        let Some(cur) = cur_opt.filter(|v| !v.is_null_or_undefined()) else {
            break;
        };
        let Ok(eo) = Local::<v8::Object>::try_from(cur) else {
            break;
        };
        if is_svg_tag(scope, eo.into(), &["svg", "symbol", "image"]) {
            found = Some(eo);
            if !farthest {
                break;
            }
        }
        cur_opt = get_prop(scope, eo, "parentNode");
    }
    match found {
        Some(anc) => rv.set(anc.into()),
        None => rv.set_null(),
    }
}

// ---------- SVGAElement plain reflected strings & SVGImageElement -----------

unsafe extern "C" fn cb_svga_str_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(el) = check_svg_iface(scope, global, args.this().into(), "SVGAElement") else {
        return;
    };
    let attr = args
        .data()
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let val = el_get_attr(scope, el, &attr).unwrap_or_default();
    rv.set(v8_str(scope, &val).into());
}

unsafe extern "C" fn cb_svga_str_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(el) = check_svg_iface(scope, global, args.this().into(), "SVGAElement") else {
        return;
    };
    let Some(s_js) = args.get(0).to_string(scope) else {
        return;
    };
    let s = s_js.to_rust_string_lossy(scope);
    let attr = args
        .data()
        .to_string(scope)
        .map(|x| x.to_rust_string_lossy(scope))
        .unwrap_or_default();
    el_set_attr(scope, el, &attr, &s);
}

unsafe extern "C" fn cb_img_decoding_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let raw = el_get_attr(scope, args.this(), "decoding")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "auto".to_string());
    let norm = if raw == "sync" || raw == "async" {
        raw.as_str()
    } else {
        "auto"
    };
    rv.set(v8_str(scope, norm).into());
}

unsafe extern "C" fn cb_img_decoding_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(s_js) = args.get(0).to_string(scope) else {
        return;
    };
    let s = s_js.to_rust_string_lossy(scope);
    el_set_attr(scope, args.this(), "decoding", &s);
}

// Mode in data: 0=get crossOrigin, 1=set crossOrigin, 2=decode()
unsafe extern "C" fn cb_img_cors_and_decode(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let mode = args.data().int32_value(scope).unwrap_or(0);
    match mode {
        0 => match el_get_attr(scope, args.this(), "crossorigin") {
            None => rv.set_null(),
            Some(s) if s.is_empty() => rv.set_null(),
            Some(s) => rv.set(v8_str(scope, &s.to_ascii_lowercase()).into()),
        },
        1 => {
            let v = args.get(0);
            if v.is_null_or_undefined() {
                el_rm_attr(scope, args.this(), "crossorigin");
            } else if let Some(s_js) = v.to_string(scope) {
                let s = s_js.to_rust_string_lossy(scope);
                el_set_attr(scope, args.this(), "crossorigin", &s);
            }
        }
        _ => {
            if let Some(res) = v8::PromiseResolver::new(scope) {
                let p = res.get_promise(scope);
                let u = v8::undefined(scope);
                let _ = res.resolve(scope, u.into());
                rv.set(p.into());
            }
        }
    }
}

// ---------- Install all 21 SVG element faces --------------------------------

fn install_svg_element_faces(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    // 1. SVGMarkerElement
    if let Some((ctor, p)) = svg_proto(scope, global, "SVGMarkerElement") {
        let ctor_obj: Local<v8::Object> = ctor.into();
        let saved = wipe_face(scope, p, &["viewBox"]);
        def_anim_len(scope, p, "refX", 0.0, 1, false);
        def_anim_len(scope, p, "refY", 0.0, 1, false);
        let mu = kw_map(
            scope,
            &[
                ("userSpaceOnUse", 1),
                ("strokeWidth", 2),
                ("stroke-width", 2),
            ],
        );
        def_anim_enum(
            scope,
            p,
            "markerUnits",
            "markerUnits",
            Some(mu),
            2,
            None,
            0,
            None,
        );
        def_anim_len(scope, p, "markerWidth", 3.0, 1, false);
        def_anim_len(scope, p, "markerHeight", 3.0, 1, false);
        let orient_fn = make_native_fn(scope, cb_marker_orient_type, "", 0, None);
        def_anim_enum(
            scope,
            p,
            "orientType",
            "orient",
            None,
            2,
            orient_fn,
            0,
            None,
        );
        def_anim_kind(scope, p, "orientAngle", "orient", 2, None);
        restore_saved(scope, global, p, &saved, "viewBox");
        def_anim_kind(
            scope,
            p,
            "preserveAspectRatio",
            "preserveAspectRatio",
            3,
            None,
        );
        for (n, v) in [
            ("SVG_MARKERUNITS_UNKNOWN", 0),
            ("SVG_MARKERUNITS_USERSPACEONUSE", 1),
            ("SVG_MARKERUNITS_STROKEWIDTH", 2),
            ("SVG_MARKER_ORIENT_UNKNOWN", 0),
            ("SVG_MARKER_ORIENT_AUTO", 1),
            ("SVG_MARKER_ORIENT_ANGLE", 2),
        ] {
            svg_dconst(scope, p, n, v);
            svg_dconst(scope, ctor_obj, n, v);
        }
        svg_dmth(
            scope,
            p,
            "setOrientToAngle",
            1,
            cb_marker_set_orient_angle,
            None,
        );
        svg_dmth(
            scope,
            p,
            "setOrientToAuto",
            0,
            cb_marker_set_orient_auto,
            None,
        );
        ctor_last(scope, p);
    }

    // 2. SVGAnimationElement
    if let Some((_, p)) = svg_proto(scope, global, "SVGAnimationElement") {
        let _ = wipe_face(scope, p, &[]);
        svg_dacc(scope, p, "targetElement", cb_anim_el_target_get, None, None);
        for ev in ["onbegin", "onend", "onrepeat"] {
            let ks = v8_str(scope, ev);
            svg_dacc(
                scope,
                p,
                ev,
                cb_anim_el_on_get,
                Some(cb_anim_el_on_set),
                Some(ks.into()),
            );
        }
        def_anim_kind(
            scope,
            p,
            "requiredExtensions",
            "requiredExtensions",
            10,
            None,
        );
        def_anim_kind(scope, p, "systemLanguage", "systemLanguage", 10, None);
        svg_dmth(scope, p, "beginElement", 0, cb_anim_el_noop, None);
        svg_dmth(scope, p, "beginElementAt", 1, cb_anim_el_noop, None);
        svg_dmth(scope, p, "endElement", 0, cb_anim_el_noop, None);
        svg_dmth(scope, p, "endElementAt", 1, cb_anim_el_noop, None);
        svg_dmth(scope, p, "getCurrentTime", 0, cb_anim_el_zero, None);
        svg_dmth(
            scope,
            p,
            "getSimpleDuration",
            0,
            cb_anim_el_simple_dur,
            None,
        );
        svg_dmth(scope, p, "getStartTime", 0, cb_anim_el_start_time, None);
        ctor_last(scope, p);
    }

    // 3. SVGTextContentElement
    if let Some((ctor, p)) = svg_proto(scope, global, "SVGTextContentElement") {
        let ctor_obj: Local<v8::Object> = ctor.into();
        let _ = wipe_face(scope, p, &[]);
        def_anim_len(scope, p, "textLength", 0.0, 1, false);
        let la = kw_map(scope, &[("spacing", 1), ("spacingAndGlyphs", 2)]);
        def_anim_enum(
            scope,
            p,
            "lengthAdjust",
            "lengthAdjust",
            Some(la),
            1,
            None,
            0,
            None,
        );
        for (n, v) in [
            ("LENGTHADJUST_UNKNOWN", 0),
            ("LENGTHADJUST_SPACING", 1),
            ("LENGTHADJUST_SPACINGANDGLYPHS", 2),
        ] {
            svg_dconst(scope, p, n, v);
            svg_dconst(scope, ctor_obj, n, v);
        }
        svg_dmth(scope, p, "getCharNumAtPosition", 1, cb_tc_neg_one, None);
        svg_dmth(scope, p, "getComputedTextLength", 0, cb_tc_zero, None);
        for (m, arity) in [("getEndPositionOfChar", 1), ("getExtentOfChar", 1)] {
            let ms = v8_str(scope, m);
            svg_dmth(scope, p, m, arity, cb_tc_char_oor, Some(ms.into()));
        }
        svg_dmth(scope, p, "getNumberOfChars", 0, cb_tc_zero, None);
        for (m, arity) in [("getRotationOfChar", 1), ("getStartPositionOfChar", 1)] {
            let ms = v8_str(scope, m);
            svg_dmth(scope, p, m, arity, cb_tc_char_oor, Some(ms.into()));
        }
        svg_dmth(scope, p, "getSubStringLength", 2, cb_tc_substr_len, None);
        let sel_s = v8_str(scope, "selectSubString");
        svg_dmth(
            scope,
            p,
            "selectSubString",
            2,
            cb_tc_char_oor,
            Some(sel_s.into()),
        );
        ctor_last(scope, p);
    }

    // 4. SVGFEDropShadowElement
    if let Some((_, p)) = svg_proto(scope, global, "SVGFEDropShadowElement") {
        if let Some((_, svg_el_p)) = svg_proto(scope, global, "SVGElement") {
            let _ = p.set_prototype(scope, svg_el_p.into());
        }
        let _ = wipe_face(scope, p, &[]);
        def_anim_kind(scope, p, "in1", "in", 4, None);
        for (prop, attr, pair_idx) in [
            ("dx", "dx", 0),
            ("dy", "dy", 0),
            ("stdDeviationX", "stdDeviation", 0),
            ("stdDeviationY", "stdDeviation", 1),
        ] {
            let c = cfg_obj(scope, prop, 5, None);
            set_str(scope, c, "attr", attr);
            set_num(scope, c, "def", 2.0);
            set_num(scope, c, "pair", f64::from(pair_idx));
            svg_dacc(scope, p, prop, cb_el_anim_get, None, Some(c.into()));
        }
        for k in ["x", "y", "width", "height"] {
            def_anim_len(scope, p, k, 0.0, 2, true);
        }
        def_anim_kind(scope, p, "result", "result", 4, None);
        svg_dmth(scope, p, "setStdDeviation", 2, cb_fe_drop_set_std_dev, None);
        ctor_last(scope, p);
    }

    // 5. SVGPatternElement
    if let Some((_, p)) = svg_proto(scope, global, "SVGPatternElement") {
        let saved = wipe_face(scope, p, &["viewBox"]);
        let pu = kw_map(scope, &[("userSpaceOnUse", 1), ("objectBoundingBox", 2)]);
        def_anim_enum(
            scope,
            p,
            "patternUnits",
            "patternUnits",
            Some(pu),
            2,
            None,
            0,
            None,
        );
        def_anim_enum(
            scope,
            p,
            "patternContentUnits",
            "patternContentUnits",
            Some(pu),
            1,
            None,
            0,
            None,
        );
        def_anim_kind(scope, p, "patternTransform", "patternTransform", 6, None);
        for k in ["x", "y", "width", "height"] {
            def_anim_len(scope, p, k, 0.0, 1, false);
        }
        restore_saved(scope, global, p, &saved, "viewBox");
        def_anim_kind(
            scope,
            p,
            "preserveAspectRatio",
            "preserveAspectRatio",
            3,
            None,
        );
        def_anim_kind(scope, p, "href", "href", 4, None);
        def_anim_kind(
            scope,
            p,
            "requiredExtensions",
            "requiredExtensions",
            10,
            None,
        );
        def_anim_kind(scope, p, "systemLanguage", "systemLanguage", 10, None);
        ctor_last(scope, p);
    }

    // 6. SVGElement
    if let Some((_, p)) = svg_proto(scope, global, "SVGElement") {
        def_anim_kind(scope, p, "className", "class", 4, Some("SVGElement"));
        svg_dacc(scope, p, "ownerSVGElement", cb_svg_el_owner_get, None, None);
        svg_dacc(
            scope,
            p,
            "viewportElement",
            cb_svg_el_viewport_get,
            None,
            None,
        );
        svg_dacc(
            scope,
            p,
            "autofocus",
            cb_svg_el_autofocus_get,
            Some(cb_svg_el_autofocus_set),
            None,
        );
        if let Some((_, html_p)) = svg_proto(scope, global, "HTMLElement") {
            let asm_k: Local<Name> = v8_str(scope, "attributeStyleMap").into();
            if let Some(hget) = html_p
                .get_own_property_descriptor(scope, asm_k)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| get_prop(scope, d, "get"))
                .filter(|v| v.is_function())
            {
                svg_dacc(
                    scope,
                    p,
                    "attributeStyleMap",
                    cb_svg_el_style_map_get,
                    None,
                    Some(hget),
                );
            }
        }
    }

    // 7. SVGGraphicsElement
    if let Some((_, p)) = svg_proto(scope, global, "SVGGraphicsElement") {
        let saved = wipe_face(scope, p, &["getBBox", "getCTM", "getScreenCTM"]);
        def_anim_kind(
            scope,
            p,
            "transform",
            "transform",
            6,
            Some("SVGGraphicsElement"),
        );
        let i0 = v8::Integer::new(scope, 0);
        let i1 = v8::Integer::new(scope, 1);
        svg_dacc(
            scope,
            p,
            "nearestViewportElement",
            cb_gfx_viewport_get,
            None,
            Some(i0.into()),
        );
        svg_dacc(
            scope,
            p,
            "farthestViewportElement",
            cb_gfx_viewport_get,
            None,
            Some(i1.into()),
        );
        def_anim_kind(
            scope,
            p,
            "requiredExtensions",
            "requiredExtensions",
            10,
            Some("SVGGraphicsElement"),
        );
        def_anim_kind(
            scope,
            p,
            "systemLanguage",
            "systemLanguage",
            10,
            Some("SVGGraphicsElement"),
        );
        for k in ["getBBox", "getCTM", "getScreenCTM"] {
            restore_saved(scope, global, p, &saved, k);
        }
        ctor_last(scope, p);
    }

    // 8. SVGGradientElement
    if let Some((ctor, p)) = svg_proto(scope, global, "SVGGradientElement") {
        let ctor_obj: Local<v8::Object> = ctor.into();
        let _ = wipe_face(scope, p, &[]);
        let gu = kw_map(scope, &[("userSpaceOnUse", 1), ("objectBoundingBox", 2)]);
        def_anim_enum(
            scope,
            p,
            "gradientUnits",
            "gradientUnits",
            Some(gu),
            2,
            None,
            2,
            Some("SVGGradientElement"),
        );
        def_anim_kind(
            scope,
            p,
            "gradientTransform",
            "gradientTransform",
            6,
            Some("SVGGradientElement"),
        );
        let sm = kw_map(scope, &[("pad", 1), ("reflect", 2), ("repeat", 3)]);
        def_anim_enum(
            scope,
            p,
            "spreadMethod",
            "spreadMethod",
            Some(sm),
            1,
            None,
            3,
            Some("SVGGradientElement"),
        );
        def_anim_kind(scope, p, "href", "href", 4, Some("SVGGradientElement"));
        for (n, v) in [
            ("SVG_SPREADMETHOD_UNKNOWN", 0),
            ("SVG_SPREADMETHOD_PAD", 1),
            ("SVG_SPREADMETHOD_REFLECT", 2),
            ("SVG_SPREADMETHOD_REPEAT", 3),
        ] {
            svg_dconst(scope, p, n, v);
            svg_dconst(scope, ctor_obj, n, v);
        }
        ctor_last(scope, p);
    }

    // 9. SVGAElement
    if let Some((_, p)) = svg_proto(scope, global, "SVGAElement") {
        def_anim_kind(scope, p, "target", "target", 4, Some("SVGAElement"));
        def_anim_kind(scope, p, "href", "href", 4, Some("SVGAElement"));
        for (prop, attr) in [
            ("download", "download"),
            ("ping", "ping"),
            ("hreflang", "hreflang"),
            ("referrerPolicy", "referrerpolicy"),
        ] {
            let ak = v8_str(scope, attr);
            svg_dacc(
                scope,
                p,
                prop,
                cb_svga_str_get,
                Some(cb_svga_str_set),
                Some(ak.into()),
            );
        }
        ctor_last(scope, p);
    }

    // 10. Geometry faces (rect/circle/ellipse/line/foreignObject)
    for (iface, names) in [
        (
            "SVGRectElement",
            &["x", "y", "width", "height", "rx", "ry"][..],
        ),
        ("SVGCircleElement", &["cx", "cy", "r"][..]),
        ("SVGEllipseElement", &["cx", "cy", "rx", "ry"][..]),
        ("SVGLineElement", &["x1", "y1", "x2", "y2"][..]),
        (
            "SVGForeignObjectElement",
            &["x", "y", "width", "height"][..],
        ),
    ] {
        if let Some((_, p)) = svg_proto(scope, global, iface) {
            for &n in names {
                def_anim_len(scope, p, n, 0.0, 1, true);
            }
            ctor_last(scope, p);
        }
    }

    // 11. SVGLinearGradientElement & SVGRadialGradientElement
    if let Some((_, p)) = svg_proto(scope, global, "SVGLinearGradientElement") {
        def_anim_len(scope, p, "x1", 0.0, 2, true);
        def_anim_len(scope, p, "y1", 0.0, 2, true);
        def_anim_len(scope, p, "x2", 100.0, 2, true);
        def_anim_len(scope, p, "y2", 0.0, 2, true);
        ctor_last(scope, p);
    }
    if let Some((_, p)) = svg_proto(scope, global, "SVGRadialGradientElement") {
        for n in ["cx", "cy", "r", "fx", "fy"] {
            def_anim_len(scope, p, n, 50.0, 2, true);
        }
        def_anim_len(scope, p, "fr", 0.0, 2, true);
        ctor_last(scope, p);
    }

    // 12. SVGStopElement, SVGSymbolElement, SVGClipPathElement
    if let Some((_, p)) = svg_proto(scope, global, "SVGStopElement") {
        let c = cfg_obj(scope, "offset", 5, None);
        set_str(scope, c, "attr", "offset");
        set_num(scope, c, "def", 0.0);
        set_bool(scope, c, "pctDiv", true);
        svg_dacc(scope, p, "offset", cb_el_anim_get, None, Some(c.into()));
        ctor_last(scope, p);
    }
    if let Some((_, p)) = svg_proto(scope, global, "SVGSymbolElement") {
        def_anim_kind(scope, p, "viewBox", "viewBox", 9, None);
        def_anim_kind(
            scope,
            p,
            "preserveAspectRatio",
            "preserveAspectRatio",
            3,
            None,
        );
        ctor_last(scope, p);
    }
    if let Some((_, p)) = svg_proto(scope, global, "SVGClipPathElement") {
        let cu = kw_map(scope, &[("userSpaceOnUse", 1), ("objectBoundingBox", 2)]);
        def_anim_enum(
            scope,
            p,
            "clipPathUnits",
            "clipPathUnits",
            Some(cu),
            1,
            None,
            0,
            None,
        );
        def_anim_kind(scope, p, "transform", "transform", 6, None);
        ctor_last(scope, p);
    }

    // 13. SVGImageElement, SVGUseElement, SVGTextPositioningElement
    if let Some((_, p)) = svg_proto(scope, global, "SVGImageElement") {
        let _ = wipe_face(scope, p, &[]);
        for n in ["x", "y", "width", "height"] {
            def_anim_len(scope, p, n, 0.0, 1, true);
        }
        def_anim_kind(
            scope,
            p,
            "preserveAspectRatio",
            "preserveAspectRatio",
            3,
            None,
        );
        svg_dacc(
            scope,
            p,
            "decoding",
            cb_img_decoding_get,
            Some(cb_img_decoding_set),
            None,
        );
        let m0 = v8::Integer::new(scope, 0);
        let m1 = v8::Integer::new(scope, 1);
        let m2 = v8::Integer::new(scope, 2);
        if let (Some(gc), Some(sc)) = (
            make_native_fn(
                scope,
                cb_img_cors_and_decode,
                "get crossOrigin",
                0,
                Some(m0.into()),
            ),
            make_native_fn(
                scope,
                cb_img_cors_and_decode,
                "set crossOrigin",
                1,
                Some(m1.into()),
            ),
        ) {
            let mut d = v8::PropertyDescriptor::new_from_get_set(gc.into(), sc.into());
            d.set_enumerable(true);
            d.set_configurable(true);
            let k: Local<Name> = v8_str(scope, "crossOrigin").into();
            let _ = p.define_property(scope, k, &d);
        }
        def_anim_kind(scope, p, "href", "href", 4, None);
        svg_dmth(
            scope,
            p,
            "decode",
            0,
            cb_img_cors_and_decode,
            Some(m2.into()),
        );
        ctor_last(scope, p);
    }

    if let Some((_, p)) = svg_proto(scope, global, "SVGUseElement") {
        let _ = wipe_face(scope, p, &[]);
        for n in ["x", "y", "width", "height"] {
            def_anim_len(scope, p, n, 0.0, 1, true);
        }
        def_anim_kind(scope, p, "href", "href", 4, None);
        ctor_last(scope, p);
    }

    if let Some((_, p)) = svg_proto(scope, global, "SVGTextPositioningElement") {
        for n in ["x", "y", "dx", "dy"] {
            def_anim_kind(scope, p, n, n, 7, None);
        }
        def_anim_kind(scope, p, "rotate", "rotate", 8, None);
        ctor_last(scope, p);
    }
}

/// Install the complete native SVG value, list, animated, root, and element surface.
/// Replaces `svg_root.js`.
pub fn install_svg_root(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    install_svg_values(scope, global);
    install_svg_lists(scope, global);
    install_svg_animated_and_root(scope, global);
    install_svg_element_faces(scope, global);
}
