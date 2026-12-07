//! Phase D1q: Native `SVGAnimated*` interfaces (10 types).
//! `SVGSVGElement` root prototype face lives in `svg_root_elem_d1q.rs`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::{set_bool, set_str};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, RawCb};
use super::svg_lists_d1q::{mk_svg_length_list, mk_svg_number_list, mk_svg_transform_list};
use super::svg_root_elem_d1q::{
    cb_svg_root_check_geom, cb_svg_root_factory, cb_svg_root_false, cb_svg_root_get_by_id,
    cb_svg_root_len_get, cb_svg_root_list_geom, cb_svg_root_noop, cb_svg_root_one,
    cb_svg_root_par_get, cb_svg_root_scale_get, cb_svg_root_scale_set, cb_svg_root_translate_get,
    cb_svg_root_xf_from_matrix, cb_svg_root_zap_get, cb_svg_root_zap_set, cb_svg_root_zero,
    install_svg_root_proto,
};
use super::svg_values_d1q::{
    el_get_attr, el_get_attr_ns, el_set_attr, fmt_num, get_num, mk_svg_angle, mk_svg_length,
    mk_svg_par, mk_svg_rect, new_with_proto, parse_svg_num, set_num, svg_bag_ensure, svg_bag_get,
    svg_dacc, svg_proto, svg_throw_type,
};

pub(crate) fn svg_animated_external_refs() -> [RawCb; 34] {
    [
        cb_anim_dual_get,
        cb_mk_anim_length,
        cb_mk_anim_par,
        cb_mk_anim_angle,
        cb_mk_anim_transform_list,
        cb_mk_anim_length_list,
        cb_mk_anim_number_list,
        cb_mk_anim_rect,
        cb_anim_num_get,
        cb_anim_num_set,
        cb_mk_anim_number,
        cb_anim_enum_get,
        cb_anim_enum_set,
        cb_mk_anim_enum,
        cb_anim_str_get,
        cb_anim_str_set,
        cb_mk_anim_string,
        cb_svg_root_len_get,
        cb_svg_root_scale_get,
        cb_svg_root_scale_set,
        cb_svg_root_translate_get,
        cb_svg_root_par_get,
        cb_svg_root_zap_get,
        cb_svg_root_zap_set,
        cb_svg_root_false,
        cb_svg_root_zero,
        cb_svg_root_one,
        cb_svg_root_noop,
        cb_svg_root_check_geom,
        cb_svg_root_list_geom,
        cb_svg_root_factory,
        cb_svg_root_xf_from_matrix,
        cb_svg_root_get_by_id,
        cb_ctor_last_helper_unused,
    ]
}

unsafe extern "C" fn cb_ctor_last_helper_unused(_: *const FunctionCallbackInfo) {}

pub(crate) fn ctor_last(scope: &mut v8::PinScope<'_, '_>, proto: Local<'_, v8::Object>) {
    let ck: Local<Name> = v8_str(scope, "constructor").into();
    let Some(dv) = proto.get_own_property_descriptor(scope, ck) else {
        return;
    };
    let Ok(d_obj) = Local::<v8::Object>::try_from(dv) else {
        return;
    };
    let conf = get_prop(scope, d_obj, "configurable")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if !conf {
        return;
    }
    let _ = proto.delete(scope, ck.into());
    if let Some(obj_ctor) = get_prop(scope, scope.get_current_context().global(scope), "Object")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = super::blob_form_d1e::call_method(
            scope,
            obj_ctor,
            "defineProperty",
            &[proto.into(), ck.into(), d_obj.into()],
        );
    }
}

// ---------- Dual baseVal/animVal cached wrappers ----------------------------
// Modes:
//  0/1: SVGAnimatedLength (base/anim)
//  2/3: SVGAnimatedPreserveAspectRatio (base/anim)
//  4/5: SVGAnimatedAngle (base/anim)
//  6/7: SVGAnimatedTransformList (base/anim)
//  8/9: SVGAnimatedLengthList (base/anim)
// 10/11: SVGAnimatedNumberList (base/anim)
// 12/13: SVGAnimatedRect (base/anim)

unsafe extern "C" fn cb_anim_dual_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let mode = args.data().int32_value(scope).unwrap_or(0);
    let is_anim = (mode & 1) == 1;
    let kind = mode >> 1;
    let slot = if is_anim { "a" } else { "b" };
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    if let Some(hit) = get_prop(scope, bag, slot).filter(|v| !v.is_null_or_undefined()) {
        rv.set(hit);
        return;
    }
    let el = get_prop(scope, bag, "el")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let attr = get_prop(scope, bag, "attr")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let val: Local<v8::Object> = match kind {
        0 => {
            let def = match (get_num(scope, bag, "dv"), get_num(scope, bag, "du")) {
                (Some(dv), Some(du)) => Some((dv, du as i32)),
                _ => None,
            };
            let no_pct = get_prop(scope, bag, "noPct")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            mk_svg_length(scope, global, el, &attr, is_anim, def, no_pct)
        }
        1 => mk_svg_par(scope, global, el, is_anim),
        2 => mk_svg_angle(scope, global, el, Some(&attr)),
        3 => mk_svg_transform_list(scope, global, el, &attr),
        4 => mk_svg_length_list(scope, global, el, &attr),
        5 => mk_svg_number_list(scope, global, el, &attr),
        _ => mk_svg_rect(scope, global, None, el, Some(&attr)),
    };
    set_prop(scope, bag, slot, val.into());
    rv.set(val.into());
}

pub(crate) fn mk_svg_anim_length<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Option<Local<'_, v8::Object>>,
    attr: &str,
    def: Option<(f64, i32)>,
    no_pct: bool,
) -> Local<'s, v8::Object> {
    let o = new_with_proto(scope, global, "SVGAnimatedLength");
    let bag = svg_bag_ensure(scope, global, o.into());
    if let Some(e) = el {
        set_prop(scope, bag, "el", e.into());
    }
    set_str(scope, bag, "attr", attr);
    if let Some((dv, du)) = def {
        set_num(scope, bag, "dv", dv);
        set_num(scope, bag, "du", f64::from(du));
    }
    set_bool(scope, bag, "noPct", no_pct);
    o
}

pub(crate) fn mk_svg_anim_par<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Option<Local<'_, v8::Object>>,
) -> Local<'s, v8::Object> {
    let o = new_with_proto(scope, global, "SVGAnimatedPreserveAspectRatio");
    let bag = svg_bag_ensure(scope, global, o.into());
    if let Some(e) = el {
        set_prop(scope, bag, "el", e.into());
    }
    o
}

pub(crate) fn mk_svg_anim_simple<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    iface: &str,
    el: Option<Local<'_, v8::Object>>,
    attr: &str,
) -> Local<'s, v8::Object> {
    let o = new_with_proto(scope, global, iface);
    let bag = svg_bag_ensure(scope, global, o.into());
    if let Some(e) = el {
        set_prop(scope, bag, "el", e.into());
    }
    set_str(scope, bag, "attr", attr);
    o
}

unsafe extern "C" fn cb_mk_anim_length(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let el = Local::<v8::Object>::try_from(args.get(0)).ok();
    let attr = args
        .get(1)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let def = Local::<v8::Array>::try_from(args.get(2))
        .ok()
        .and_then(|arr| {
            let v0 = arr.get_index(scope, 0)?.number_value(scope)?;
            let v1 = arr.get_index(scope, 1)?.int32_value(scope)?;
            Some((v0, v1))
        });
    let no_pct = args.get(3).boolean_value(scope);
    rv.set(mk_svg_anim_length(scope, global, el, &attr, def, no_pct).into());
}

unsafe extern "C" fn cb_mk_anim_par(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let el = Local::<v8::Object>::try_from(args.get(0)).ok();
    rv.set(mk_svg_anim_par(scope, global, el).into());
}

fn mk_anim_simple_cb(info: *const FunctionCallbackInfo, iface: &str) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let el = Local::<v8::Object>::try_from(args.get(0)).ok();
    let attr = args
        .get(1)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    rv.set(mk_svg_anim_simple(scope, global, iface, el, &attr).into());
}

unsafe extern "C" fn cb_mk_anim_angle(info: *const FunctionCallbackInfo) {
    mk_anim_simple_cb(info, "SVGAnimatedAngle");
}
unsafe extern "C" fn cb_mk_anim_transform_list(info: *const FunctionCallbackInfo) {
    mk_anim_simple_cb(info, "SVGAnimatedTransformList");
}
unsafe extern "C" fn cb_mk_anim_length_list(info: *const FunctionCallbackInfo) {
    mk_anim_simple_cb(info, "SVGAnimatedLengthList");
}
unsafe extern "C" fn cb_mk_anim_number_list(info: *const FunctionCallbackInfo) {
    mk_anim_simple_cb(info, "SVGAnimatedNumberList");
}
unsafe extern "C" fn cb_mk_anim_rect(info: *const FunctionCallbackInfo) {
    mk_anim_simple_cb(info, "SVGAnimatedRect");
}

// ---------- SVGAnimatedNumber -----------------------------------------------

pub(crate) fn mk_svg_anim_number<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Option<Local<'_, v8::Object>>,
    attr: &str,
    def: Option<f64>,
    pair: Option<i32>,
    pct_div: bool,
) -> Local<'s, v8::Object> {
    let o = new_with_proto(scope, global, "SVGAnimatedNumber");
    let bag = svg_bag_ensure(scope, global, o.into());
    if let Some(e) = el {
        set_prop(scope, bag, "el", e.into());
    }
    set_str(scope, bag, "attr", attr);
    if let Some(d) = def {
        set_num(scope, bag, "def", d);
    }
    if let Some(p) = pair {
        set_num(scope, bag, "pair", f64::from(p));
    }
    set_bool(scope, bag, "pctDiv", pct_div);
    o
}

fn anim_num_read(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this_val: Local<'_, v8::Value>,
) -> f64 {
    let Some(bag) = svg_bag_get(scope, global, this_val) else {
        return 0.0;
    };
    let Some(el) = get_prop(scope, bag, "el")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return get_num(scope, bag, "v").unwrap_or(0.0);
    };
    let pair = get_num(scope, bag, "pair").map(|n| n as i32);
    if let Some(el_bag) = svg_bag_get(scope, global, el.into()) {
        if let Some(ov_arr) =
            get_prop(scope, el_bag, "sdOv").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let idx = if pair == Some(1) { 1 } else { 0 };
            if let Some(ov_v) = ov_arr
                .get_index(scope, idx)
                .and_then(|v| v.number_value(scope))
            {
                return ov_v;
            }
        }
    }
    let def = get_num(scope, bag, "def").unwrap_or(0.0);
    let attr = get_prop(scope, bag, "attr")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let Some(a) = el_get_attr(scope, el, &attr) else {
        return def;
    };
    let pct_div = get_prop(scope, bag, "pctDiv")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let trimmed = a.trim();
    if pct_div {
        if let Some(num_p) = trimmed.strip_suffix('%') {
            if let Some(v) = parse_svg_num(num_p.trim_end()) {
                return v / 100.0;
            }
        }
    }
    if let Some(p_idx) = pair {
        let mut it = trimmed
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|s| !s.is_empty());
        let t0 = it.next().unwrap_or("");
        let t1 = it.next().unwrap_or("");
        let x = parse_svg_num(t0).unwrap_or(def);
        return if p_idx == 1 {
            parse_svg_num(t1).unwrap_or(x)
        } else {
            x
        };
    }
    parse_svg_num(trimmed).unwrap_or(def)
}

unsafe extern "C" fn cb_anim_num_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let n = anim_num_read(scope, global, args.this().into());
    rv.set(v8::Number::new(scope, n).into());
}

unsafe extern "C" fn cb_anim_num_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(nv) = args.get(0).number_value(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    let attr = get_prop(scope, bag, "attr")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if let Some(el) = get_prop(scope, bag, "el")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if !attr.is_empty() {
            let s = fmt_num(scope, nv);
            el_set_attr(scope, el, &attr, &s);
            return;
        }
    }
    set_num(scope, bag, "v", nv);
}

unsafe extern "C" fn cb_mk_anim_number(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let el = Local::<v8::Object>::try_from(args.get(0)).ok();
    let attr = args
        .get(1)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let def = if args.get(2).is_null_or_undefined() {
        None
    } else {
        args.get(2).number_value(scope)
    };
    let pair = if args.get(3).is_null_or_undefined() {
        None
    } else {
        Some(if args.get(3).boolean_value(scope) {
            1
        } else {
            0
        })
    };
    let pct_div = args.get(4).boolean_value(scope);
    rv.set(mk_svg_anim_number(scope, global, el, &attr, def, pair, pct_div).into());
}

// ---------- SVGAnimatedEnumeration ------------------------------------------

// Mirrors the 6-arg `__diting_svgAnimEnum(el, name, kw, def, custom, max)` factory + V8 scope/global.
#[allow(clippy::too_many_arguments)]
pub(crate) fn mk_svg_anim_enum<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Option<Local<'_, v8::Object>>,
    attr: &str,
    kw: Option<Local<'_, v8::Object>>,
    def: i32,
    custom: Option<Local<'_, v8::Value>>,
    max: i32,
) -> Local<'s, v8::Object> {
    let o = new_with_proto(scope, global, "SVGAnimatedEnumeration");
    let bag = svg_bag_ensure(scope, global, o.into());
    if let Some(e) = el {
        set_prop(scope, bag, "el", e.into());
    }
    set_str(scope, bag, "attr", attr);
    if let Some(k) = kw {
        set_prop(scope, bag, "kw", k.into());
    }
    set_num(scope, bag, "def", f64::from(def));
    if let Some(c) = custom {
        set_prop(scope, bag, "custom", c);
    }
    set_num(scope, bag, "max", f64::from(max));
    o
}

fn anim_enum_read<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this_val: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    let Some(bag) = svg_bag_get(scope, global, this_val) else {
        return v8::Integer::new(scope, 0).into();
    };
    let def = get_num(scope, bag, "def").map(|n| n as i32).unwrap_or(0);
    let Some(el) = get_prop(scope, bag, "el")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        let ov = get_num(scope, bag, "ov").unwrap_or(f64::from(def));
        return v8::Number::new(scope, ov).into();
    };
    if let Some(custom_v) = get_prop(scope, bag, "custom").filter(|v| !v.is_null_or_undefined()) {
        if custom_v.int32_value(scope) == Some(1) {
            let code = match el_get_attr(scope, el, "orient").as_deref() {
                Some("auto") => 1,
                Some("auto-start-reverse") => 0,
                _ => 2,
            };
            return v8::Integer::new(scope, code).into();
        }
        if let Ok(custom_fn) = Local::<v8::Function>::try_from(custom_v) {
            if let Some(res) = custom_fn.call(scope, global.into(), &[el.into()]) {
                return res;
            }
        }
    }
    let attr = get_prop(scope, bag, "attr")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let Some(a) = el_get_attr(scope, el, &attr) else {
        return v8::Integer::new(scope, def).into();
    };
    if let Some(kw) = get_prop(scope, bag, "kw")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let ak = v8_str(scope, &a);
        if kw.has_own_property(scope, ak.into()).unwrap_or(false) {
            if let Some(v) = kw
                .get(scope, ak.into())
                .filter(|x| !x.is_null_or_undefined())
            {
                return v;
            }
        }
    }
    v8::Integer::new(scope, def).into()
}

unsafe extern "C" fn cb_anim_enum_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let v = anim_enum_read(scope, global, args.this().into());
    rv.set(v);
}

unsafe extern "C" fn cb_anim_enum_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(nv) = args.get(0).number_value(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    let max = get_num(scope, bag, "max").map(|n| n as i32).unwrap_or(0);
    if max > 0 {
        if nv == 0.0 {
            svg_throw_type(
                scope,
                "Failed to set the 'baseVal' property on 'SVGAnimatedEnumeration': The enumeration value provided is 0, which is not settable.",
            );
            return;
        }
        if nv > f64::from(max) {
            let ns = fmt_num(scope, nv);
            svg_throw_type(
                scope,
                &format!(
                    "Failed to set the 'baseVal' property on 'SVGAnimatedEnumeration': The enumeration value provided ({ns}) is larger than the largest allowed value ({max})."
                ),
            );
            return;
        }
    }
    let has_custom = get_prop(scope, bag, "custom")
        .map(|v| !v.is_null_or_undefined())
        .unwrap_or(false);
    if !has_custom {
        if let (Some(el), Some(kw)) = (
            get_prop(scope, bag, "el")
                .filter(|v| !v.is_null_or_undefined())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            get_prop(scope, bag, "kw")
                .filter(|v| !v.is_null_or_undefined())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ) {
            if let Some(names) = kw.get_own_property_names(scope, Default::default()) {
                for i in 0..names.length() {
                    if let Some(k) = names.get_index(scope, i) {
                        if let Some(kv) = kw.get(scope, k).and_then(|x| x.number_value(scope)) {
                            if kv == nv {
                                let attr = get_prop(scope, bag, "attr")
                                    .and_then(|x| x.to_string(scope))
                                    .map(|s| s.to_rust_string_lossy(scope))
                                    .unwrap_or_default();
                                if let Some(ks) = k.to_string(scope) {
                                    let k_str = ks.to_rust_string_lossy(scope);
                                    el_set_attr(scope, el, &attr, &k_str);
                                    return;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    set_num(scope, bag, "ov", nv);
}

unsafe extern "C" fn cb_mk_anim_enum(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let el = Local::<v8::Object>::try_from(args.get(0)).ok();
    let attr = args
        .get(1)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let kw = Local::<v8::Object>::try_from(args.get(2))
        .ok()
        .filter(|v| !v.is_function());
    let def = args.get(3).int32_value(scope).unwrap_or(0);
    let custom = Some(args.get(4)).filter(|v| !v.is_null_or_undefined());
    let max = args.get(5).int32_value(scope).unwrap_or(0);
    rv.set(mk_svg_anim_enum(scope, global, el, &attr, kw, def, custom, max).into());
}

// ---------- SVGAnimatedString -----------------------------------------------

pub(crate) fn mk_svg_anim_string<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Option<Local<'_, v8::Object>>,
    attr: &str,
) -> Local<'s, v8::Object> {
    mk_svg_anim_simple(scope, global, "SVGAnimatedString", el, attr)
}

fn anim_str_read(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this_val: Local<'_, v8::Value>,
) -> String {
    let Some(bag) = svg_bag_get(scope, global, this_val) else {
        return String::new();
    };
    let Some(el) = get_prop(scope, bag, "el")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return get_prop(scope, bag, "v")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
    };
    let attr = get_prop(scope, bag, "attr")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if let Some(a) = el_get_attr(scope, el, &attr) {
        return a;
    }
    if attr == "href" {
        if let Some(xa) = el_get_attr_ns(scope, el, "http://www.w3.org/1999/xlink", "href") {
            return xa;
        }
    }
    String::new()
}

unsafe extern "C" fn cb_anim_str_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let s = anim_str_read(scope, global, args.this().into());
    rv.set(v8_str(scope, &s).into());
}

unsafe extern "C" fn cb_anim_str_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(s_js) = args.get(0).to_string(scope) else {
        return;
    };
    let s = s_js.to_rust_string_lossy(scope);
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    let attr = get_prop(scope, bag, "attr")
        .and_then(|v| v.to_string(scope))
        .map(|x| x.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if let Some(el) = get_prop(scope, bag, "el")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if !attr.is_empty() {
            el_set_attr(scope, el, &attr, &s);
            return;
        }
    }
    set_str(scope, bag, "v", &s);
}

unsafe extern "C" fn cb_mk_anim_string(info: *const FunctionCallbackInfo) {
    mk_anim_simple_cb(info, "SVGAnimatedString");
}

// ---------- Installer -------------------------------------------------------

fn install_dual_anim(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    iface: &str,
    base_mode: i32,
    hook_name: &str,
    hook_cb: RawCb,
) {
    if let Some((_, p)) = svg_proto(scope, global, iface) {
        let mb = v8::Integer::new(scope, base_mode);
        let ma = v8::Integer::new(scope, base_mode + 1);
        svg_dacc(scope, p, "baseVal", cb_anim_dual_get, None, Some(mb.into()));
        svg_dacc(scope, p, "animVal", cb_anim_dual_get, None, Some(ma.into()));
        if let Some(f) = make_native_fn(scope, hook_cb, "", 0, None) {
            install_hidden_val(scope, global, hook_name, f.into());
        }
    }
}

pub(crate) fn install_svg_animated_and_root(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    install_dual_anim(
        scope,
        global,
        "SVGAnimatedLength",
        0,
        "__diting_svgAnimLength",
        cb_mk_anim_length,
    );
    install_dual_anim(
        scope,
        global,
        "SVGAnimatedPreserveAspectRatio",
        2,
        "__diting_svgAnimPAR",
        cb_mk_anim_par,
    );

    install_svg_root_proto(scope, global);

    if let Some((_, p)) = svg_proto(scope, global, "SVGAnimatedNumber") {
        svg_dacc(
            scope,
            p,
            "baseVal",
            cb_anim_num_get,
            Some(cb_anim_num_set),
            None,
        );
        svg_dacc(scope, p, "animVal", cb_anim_num_get, None, None);
        if let Some(f) = make_native_fn(scope, cb_mk_anim_number, "", 0, None) {
            install_hidden_val(scope, global, "__diting_svgAnimNumber", f.into());
        }
    }

    if let Some((_, p)) = svg_proto(scope, global, "SVGAnimatedEnumeration") {
        svg_dacc(
            scope,
            p,
            "baseVal",
            cb_anim_enum_get,
            Some(cb_anim_enum_set),
            None,
        );
        svg_dacc(scope, p, "animVal", cb_anim_enum_get, None, None);
        if let Some(f) = make_native_fn(scope, cb_mk_anim_enum, "", 0, None) {
            install_hidden_val(scope, global, "__diting_svgAnimEnum", f.into());
        }
    }

    if let Some((_, p)) = svg_proto(scope, global, "SVGAnimatedString") {
        svg_dacc(
            scope,
            p,
            "baseVal",
            cb_anim_str_get,
            Some(cb_anim_str_set),
            None,
        );
        svg_dacc(scope, p, "animVal", cb_anim_str_get, None, None);
        if let Some(f) = make_native_fn(scope, cb_mk_anim_string, "", 0, None) {
            install_hidden_val(scope, global, "__diting_svgAnimString", f.into());
        }
    }

    install_dual_anim(
        scope,
        global,
        "SVGAnimatedAngle",
        4,
        "__diting_svgAnimAngle",
        cb_mk_anim_angle,
    );
    install_dual_anim(
        scope,
        global,
        "SVGAnimatedTransformList",
        6,
        "__diting_svgAnimTransformList",
        cb_mk_anim_transform_list,
    );
    install_dual_anim(
        scope,
        global,
        "SVGAnimatedLengthList",
        8,
        "__diting_svgAnimLengthList",
        cb_mk_anim_length_list,
    );
    install_dual_anim(
        scope,
        global,
        "SVGAnimatedNumberList",
        10,
        "__diting_svgAnimNumberList",
        cb_mk_anim_number_list,
    );
    install_dual_anim(
        scope,
        global,
        "SVGAnimatedRect",
        12,
        "__diting_svgAnimRect",
        cb_mk_anim_rect,
    );
}
