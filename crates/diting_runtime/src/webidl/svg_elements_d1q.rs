//! Phase D1q: Native SVG element faces (21 interfaces: `SVGMarkerElement`,
//! `SVGAnimationElement`, `SVGTextContentElement`, `SVGFEDropShadowElement`,
//! `SVGPatternElement`, `SVGElement`, `SVGGraphicsElement`, `SVGGradientElement`,
//! `SVGAElement`, geometry & gradient & image/use/textPositioning faces) and
//! top-level [`install_svg_root`].
//!
//! Replaces lines 966–1562 of `svg_root.js`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::finalize_window::RawCb;
use super::svg_animated_d1q::{
    mk_svg_anim_enum, mk_svg_anim_length, mk_svg_anim_number, mk_svg_anim_par, mk_svg_anim_simple,
    mk_svg_anim_string,
};
pub use super::svg_elements_faces_d1q::install_svg_root;
use super::svg_lists_d1q::mk_svg_string_list;
use super::svg_values_d1q::{
    check_svg_iface, el_get_attr, el_get_attr_ns, el_has_attr, el_rm_attr, el_set_attr, get_num,
    is_proto_in_chain, svg_bag_ensure, svg_bag_get, svg_proto, svg_throw_dom, svg_throw_type,
};

pub(crate) fn svg_elements_external_refs() -> [RawCb; 26] {
    [
        cb_el_anim_get,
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

// ---------- Generic cached SVG animated view getter -------------------------
// `data` is a JS Object `{ prop, brand?, kind, attr?, dv?, du?, noPct?, kw?, def?, custom?, max?, pair?, pctDiv? }`
// `kind`:
//  0 = AnimLength, 1 = AnimEnum, 2 = AnimAngle, 3 = AnimPAR, 4 = AnimString,
//  5 = AnimNumber, 6 = AnimTransformList, 7 = AnimLengthList, 8 = AnimNumberList,
//  9 = AnimRect, 10 = StringList

pub(super) unsafe extern "C" fn cb_el_anim_get(info: *const FunctionCallbackInfo) {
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
                let custom = get_prop(scope, cfg, "custom").filter(|v| !v.is_null_or_undefined());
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

// ---------- SVGMarkerElement ------------------------------------------------

pub(super) unsafe extern "C" fn cb_marker_set_orient_angle(info: *const FunctionCallbackInfo) {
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

pub(super) unsafe extern "C" fn cb_marker_set_orient_auto(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    el_set_attr(scope, args.this(), "orient", "auto");
}

// ---------- SVGAnimationElement ---------------------------------------------

pub(super) unsafe extern "C" fn cb_anim_el_target_get(info: *const FunctionCallbackInfo) {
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

pub(super) unsafe extern "C" fn cb_anim_el_on_get(info: *const FunctionCallbackInfo) {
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

pub(super) unsafe extern "C" fn cb_anim_el_on_set(info: *const FunctionCallbackInfo) {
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

pub(super) unsafe extern "C" fn cb_anim_el_noop(_: *const FunctionCallbackInfo) {}

pub(super) unsafe extern "C" fn cb_anim_el_zero(info: *const FunctionCallbackInfo) {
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

pub(super) unsafe extern "C" fn cb_anim_el_simple_dur(info: *const FunctionCallbackInfo) {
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

pub(super) unsafe extern "C" fn cb_anim_el_start_time(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    svg_throw_dom(
        scope,
        "Failed to execute 'getStartTime' on 'SVGAnimationElement': No current interval.",
        "InvalidStateError",
    );
}

// ---------- SVGTextContentElement -------------------------------------------

pub(super) unsafe extern "C" fn cb_tc_neg_one(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set(v8::Integer::new(scope, -1).into());
}

pub(super) unsafe extern "C" fn cb_tc_zero(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set(v8::Integer::new(scope, 0).into());
}

pub(super) unsafe extern "C" fn cb_tc_char_oor(info: *const FunctionCallbackInfo) {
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

pub(super) unsafe extern "C" fn cb_tc_substr_len(info: *const FunctionCallbackInfo) {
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

pub(super) unsafe extern "C" fn cb_fe_drop_set_std_dev(info: *const FunctionCallbackInfo) {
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

pub(super) unsafe extern "C" fn cb_svg_el_owner_get(info: *const FunctionCallbackInfo) {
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

pub(super) unsafe extern "C" fn cb_svg_el_viewport_get(info: *const FunctionCallbackInfo) {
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

pub(super) unsafe extern "C" fn cb_svg_el_autofocus_get(info: *const FunctionCallbackInfo) {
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

pub(super) unsafe extern "C" fn cb_svg_el_autofocus_set(info: *const FunctionCallbackInfo) {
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

pub(super) unsafe extern "C" fn cb_svg_el_style_map_get(info: *const FunctionCallbackInfo) {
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

pub(super) unsafe extern "C" fn cb_gfx_viewport_get(info: *const FunctionCallbackInfo) {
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

pub(super) unsafe extern "C" fn cb_svga_str_get(info: *const FunctionCallbackInfo) {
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

pub(super) unsafe extern "C" fn cb_svga_str_set(info: *const FunctionCallbackInfo) {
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

pub(super) unsafe extern "C" fn cb_img_decoding_get(info: *const FunctionCallbackInfo) {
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

pub(super) unsafe extern "C" fn cb_img_decoding_set(info: *const FunctionCallbackInfo) {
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
pub(super) unsafe extern "C" fn cb_img_cors_and_decode(info: *const FunctionCallbackInfo) {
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
