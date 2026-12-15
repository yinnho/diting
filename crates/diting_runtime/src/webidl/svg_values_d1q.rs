//! Phase D1q: Native SVG scalar/rect value interfaces (`SVGLength`, `SVGAngle`,
//! `SVGNumber`, `SVGRect`) and shared SVG WeakMap / prototype helpers.

use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute,
    PropertyDescriptor, ReturnValue,
};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::convert::new_dom_exception;
use super::crypto_keys_d1p::{set_bool, set_str};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, new_weak_map, wm_get, wm_set, RawCb};
use super::svg_lists_d1q::{len_list_set_tok, len_list_toks, num_list_set_tok, num_list_toks};

pub(crate) use super::svg_geom_d1q::{
    install_svg_point_illegal_ctor, mk_svg_matrix, mk_svg_par, mk_svg_point, mk_svg_rect,
    mk_svg_transform, svg_point_store, xf_apply_matrix_val, xf_read_state, xf_set_state,
};

pub(crate) fn svg_values_external_refs() -> [RawCb; 24] {
    [
        cb_svg_len_unit_type_get,
        cb_svg_len_value_get,
        cb_svg_len_value_set,
        cb_svg_len_visu_get,
        cb_svg_len_visu_set,
        cb_svg_len_vas_get,
        cb_svg_len_vas_set,
        cb_svg_len_new_val,
        cb_svg_len_convert,
        cb_mk_svg_length,
        cb_svg_ang_unit_type_get,
        cb_svg_ang_value_get,
        cb_svg_ang_value_set,
        cb_svg_ang_visu_get,
        cb_svg_ang_visu_set,
        cb_svg_ang_vas_get,
        cb_svg_ang_vas_set,
        cb_svg_ang_new_val,
        cb_svg_ang_convert,
        cb_mk_svg_angle,
        cb_mk_svg_angle_attach,
        cb_svg_num_value_get,
        cb_svg_num_value_set,
        cb_mk_svg_number,
    ]
}

// ---------- Shared SVG WeakMap & descriptor helpers -------------------------

pub(crate) fn svg_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    get_prop(scope, global, "__diting_svg_wm").and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(crate) fn svg_bag_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let wm = svg_wm(scope, global)?;
    wm_get(scope, wm, key)
        .filter(|v| !v.is_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(crate) fn svg_bag_ensure<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) -> Local<'s, v8::Object> {
    if let Some(b) = svg_bag_get(scope, global, key) {
        return b;
    }
    let b = v8::Object::new(scope);
    if let Some(wm) = svg_wm(scope, global) {
        wm_set(scope, wm, key, b.into());
    }
    b
}

pub(crate) fn set_num(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
    val: f64,
) {
    let nv = v8::Number::new(scope, val);
    set_prop(scope, obj, key, nv.into());
}

pub(crate) fn get_num(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
) -> Option<f64> {
    get_prop(scope, obj, key)
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.number_value(scope))
}

pub(crate) fn fmt_num(scope: &mut v8::PinScope<'_, '_>, n: f64) -> String {
    v8::Number::new(scope, n)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| n.to_string())
}

pub(crate) fn svg_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    iface: &str,
) -> Option<(Local<'s, v8::Function>, Local<'s, v8::Object>)> {
    let ctor =
        get_prop(scope, global, iface).and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let co: Local<v8::Object> = ctor.into();
    let proto =
        get_prop(scope, co, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    Some((ctor, proto))
}

pub(crate) fn new_with_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    iface: &str,
) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    if let Some((_, p)) = svg_proto(scope, global, iface) {
        let _ = o.set_prototype(scope, p.into());
    }
    o
}

pub(crate) fn is_proto_in_chain(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    target_proto: Local<'_, v8::Object>,
) -> bool {
    let Ok(mut cur) = Local::<v8::Object>::try_from(val) else {
        return false;
    };
    let tp: Local<v8::Value> = target_proto.into();
    for _ in 0..32 {
        let Some(p) = cur.get_prototype(scope) else {
            return false;
        };
        if p.is_null_or_undefined() {
            return false;
        }
        if p.strict_equals(tp) {
            return true;
        }
        let Ok(po) = Local::<v8::Object>::try_from(p) else {
            return false;
        };
        cur = po;
    }
    false
}

pub(crate) fn check_svg_iface<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this_val: Local<'s, v8::Value>,
    iface: &str,
) -> Option<Local<'s, v8::Object>> {
    let (_, proto) = svg_proto(scope, global, iface)?;
    if !is_proto_in_chain(scope, this_val, proto) {
        svg_throw_type(scope, "Illegal invocation");
        return None;
    }
    Local::<v8::Object>::try_from(this_val).ok()
}

pub(crate) fn svg_dacc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
    name: &str,
    getter: RawCb,
    setter: Option<RawCb>,
    data: Option<Local<'s, v8::Value>>,
) {
    let gname = format!("get {name}");
    let Some(gfn) = make_native_fn(scope, getter, &gname, 0, data) else {
        return;
    };
    let s_val: Local<v8::Value> = if let Some(scb) = setter {
        let sname = format!("set {name}");
        match make_native_fn(scope, scb, &sname, 1, data) {
            Some(sfn) => sfn.into(),
            None => v8::undefined(scope).into(),
        }
    } else {
        v8::undefined(scope).into()
    };
    let mut desc = PropertyDescriptor::new_from_get_set(gfn.into(), s_val);
    desc.set_enumerable(true);
    desc.set_configurable(true);
    let k: Local<Name> = v8_str(scope, name).into();
    let _ = proto.define_property(scope, k, &desc);
}

pub(crate) fn svg_dmth<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
    name: &str,
    arity: i32,
    cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) {
    let Some(f) = make_native_fn(scope, cb, name, arity, data) else {
        return;
    };
    let mut desc = PropertyDescriptor::new_from_value_writable(f.into(), true);
    desc.set_enumerable(true);
    desc.set_configurable(true);
    let k: Local<Name> = v8_str(scope, name).into();
    let _ = proto.define_property(scope, k, &desc);
}

pub(crate) fn svg_dconst(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: i32,
) {
    let k = v8_str(scope, name);
    let v = v8::Integer::new(scope, val);
    let _ = obj.define_own_property(
        scope,
        k.into(),
        v.into(),
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
    );
}

pub(crate) fn svg_throw_dom(scope: &mut v8::PinScope<'_, '_>, msg: &str, name: &str) {
    let ex = new_dom_exception(scope, msg, name);
    scope.throw_exception(ex);
}

pub(crate) fn throw_dom_in_realm(
    scope: &mut v8::PinScope<'_, '_>,
    receiver: Local<'_, v8::Object>,
    msg: &str,
    name: &str,
) {
    let win = get_prop(scope, receiver, "_win")
        .or_else(|| {
            get_prop(scope, receiver, "ownerDocument")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| {
                    get_prop(scope, d, "_win").or_else(|| get_prop(scope, d, "defaultView"))
                })
        })
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(w) = win {
        if let Some(ctor) =
            get_prop(scope, w, "DOMException").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let mv = v8_str(scope, msg);
            let nv = v8_str(scope, name);
            if let Some(ex) = ctor.new_instance(scope, &[mv.into(), nv.into()]) {
                scope.throw_exception(ex.into());
                return;
            }
        }
    }
    svg_throw_dom(scope, msg, name);
}

pub(crate) fn throw_type_in_realm(
    scope: &mut v8::PinScope<'_, '_>,
    receiver: Local<'_, v8::Object>,
    msg: &str,
) {
    let win = get_prop(scope, receiver, "_win")
        .or_else(|| {
            get_prop(scope, receiver, "ownerDocument")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| {
                    get_prop(scope, d, "_win").or_else(|| get_prop(scope, d, "defaultView"))
                })
        })
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(w) = win {
        if let Some(ctor) =
            get_prop(scope, w, "TypeError").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let mv = v8_str(scope, msg);
            if let Some(ex) = ctor.new_instance(scope, &[mv.into()]) {
                scope.throw_exception(ex.into());
                return;
            }
        }
    }
    svg_throw_type(scope, msg);
}

pub(crate) fn svg_throw_type(scope: &mut v8::PinScope<'_, '_>, msg: &str) {
    let m = v8_str(scope, msg);
    let ex = v8::Exception::type_error(scope, m);
    scope.throw_exception(ex);
}

pub(crate) fn svg_throw_syntax(scope: &mut v8::PinScope<'_, '_>, msg: &str) {
    let m = v8_str(scope, msg);
    let ex = v8::Exception::syntax_error(scope, m);
    scope.throw_exception(ex);
}

pub(crate) fn el_get_attr(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    attr: &str,
) -> Option<String> {
    let ak = v8_str(scope, attr);
    let v = if get_prop(scope, el, "_nid").is_some_and(|n| n.is_number()) {
        let global = scope.get_current_context().global(scope);
        super::domcore_elem_d2::get_element_attr_native(scope, global, el, ak.into())?
    } else {
        call_method(scope, el, "getAttribute", &[ak.into()])?
    };
    if v.is_null_or_undefined() {
        return None;
    }
    v.to_string(scope).map(|s| s.to_rust_string_lossy(scope))
}

pub(crate) fn el_get_attr_ns(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    ns: &str,
    local: &str,
) -> Option<String> {
    let nsv = v8_str(scope, ns);
    let lkv = v8_str(scope, local);
    let v = call_method(scope, el, "getAttributeNS", &[nsv.into(), lkv.into()])?;
    if v.is_null_or_undefined() {
        return None;
    }
    v.to_string(scope).map(|s| s.to_rust_string_lossy(scope))
}

pub(crate) fn el_set_attr(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    attr: &str,
    val: &str,
) {
    let ak = v8_str(scope, attr);
    let vv = v8_str(scope, val);
    if get_prop(scope, el, "_nid").is_some_and(|n| n.is_number()) {
        let global = scope.get_current_context().global(scope);
        super::domcore_elem_d2::set_element_attr_native(scope, global, el, ak.into(), vv.into());
    } else {
        let _ = call_method(scope, el, "setAttribute", &[ak.into(), vv.into()]);
    }
}

pub(crate) fn el_rm_attr(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>, attr: &str) {
    let ak = v8_str(scope, attr);
    if get_prop(scope, el, "_nid").is_some_and(|n| n.is_number()) {
        let global = scope.get_current_context().global(scope);
        super::domcore_elem_d2::remove_element_attr_native(scope, global, el, ak.into());
    } else {
        let _ = call_method(scope, el, "removeAttribute", &[ak.into()]);
    }
}

pub(crate) fn el_has_attr(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    attr: &str,
) -> bool {
    let ak = v8_str(scope, attr);
    if get_prop(scope, el, "_nid").is_some_and(|n| n.is_number()) {
        let global = scope.get_current_context().global(scope);
        super::domcore_elem_d2::has_element_attr_native(scope, global, el, ak.into())
    } else {
        call_method(scope, el, "hasAttribute", &[ak.into()])
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
    }
}

// ---------- SVG Number / Length / Angle grammar -----------------------------

pub(crate) fn parse_svg_num(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    if b.is_empty() {
        return None;
    }
    let mut i = 0;
    if b[i] == b'+' || b[i] == b'-' {
        i += 1;
    }
    if i >= b.len() {
        return None;
    }
    let mut has_digits = false;
    while i < b.len() && b[i].is_ascii_digit() {
        has_digits = true;
        i += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let mut frac = false;
        while i < b.len() && b[i].is_ascii_digit() {
            frac = true;
            i += 1;
        }
        if !has_digits && !frac {
            return None;
        }
    } else if !has_digits {
        return None;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return None;
        }
    }
    if i != b.len() {
        return None;
    }
    s.parse::<f64>().ok()
}

pub(crate) fn pxf(u: i32) -> Option<f64> {
    match u {
        1 | 5 => Some(1.0),
        6 => Some(96.0 / 2.54),
        7 => Some(96.0 / 25.4),
        8 => Some(96.0),
        9 => Some(4.0 / 3.0),
        10 => Some(16.0),
        _ => None,
    }
}

pub(crate) fn usuf(u: i32) -> &'static str {
    match u {
        2 => "%",
        3 => "em",
        4 => "ex",
        5 => "px",
        6 => "cm",
        7 => "mm",
        8 => "in",
        9 => "pt",
        10 => "pc",
        _ => "",
    }
}

pub(crate) fn parse_svg_len(s: &str) -> Option<(f64, i32)> {
    let t = s.trim();
    let (num_part, u) = if let Some(p) = t.strip_suffix('%') {
        (p.trim_end(), 2)
    } else if let Some(p) = t.strip_suffix("em") {
        (p.trim_end(), 3)
    } else if let Some(p) = t.strip_suffix("ex") {
        (p.trim_end(), 4)
    } else if let Some(p) = t.strip_suffix("px") {
        (p.trim_end(), 5)
    } else if let Some(p) = t.strip_suffix("cm") {
        (p.trim_end(), 6)
    } else if let Some(p) = t.strip_suffix("mm") {
        (p.trim_end(), 7)
    } else if let Some(p) = t.strip_suffix("in") {
        (p.trim_end(), 8)
    } else if let Some(p) = t.strip_suffix("pt") {
        (p.trim_end(), 9)
    } else if let Some(p) = t.strip_suffix("pc") {
        (p.trim_end(), 10)
    } else {
        (t, 1)
    };
    parse_svg_num(num_part).map(|v| (v, u))
}

fn parse_svg_angle(s: &str) -> Option<(f64, i32)> {
    let t = s.trim();
    let (num_part, u) = if let Some(p) = t.strip_suffix("grad") {
        (p.trim_end(), 4)
    } else if let Some(p) = t.strip_suffix("deg") {
        (p.trim_end(), 2)
    } else if let Some(p) = t.strip_suffix("rad") {
        (p.trim_end(), 3)
    } else {
        (t, 1)
    };
    parse_svg_num(num_part).map(|v| (v, u))
}

fn pct_base(attr: &str) -> f64 {
    if attr == "height" || attr == "y" {
        150.0
    } else {
        300.0
    }
}

// ---------- SVGLength -------------------------------------------------------

pub(crate) fn mk_svg_length<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Option<Local<'_, v8::Object>>,
    attr_name: &str,
    ro: bool,
    def: Option<(f64, i32)>,
    no_pct: bool,
) -> Local<'s, v8::Object> {
    let o = new_with_proto(scope, global, "SVGLength");
    let bag = svg_bag_ensure(scope, global, o.into());
    if let Some(e) = el {
        set_prop(scope, bag, "el", e.into());
    }
    set_str(scope, bag, "attr", attr_name);
    set_num(scope, bag, "v", 0.0);
    set_num(scope, bag, "u", 1.0);
    set_bool(scope, bag, "ro", ro);
    if let Some((dv, du)) = def {
        set_num(scope, bag, "dv", dv);
        set_num(scope, bag, "du", f64::from(du));
    }
    set_bool(scope, bag, "noPct", no_pct);
    o
}

fn len_default(
    bag: Local<'_, v8::Object>,
    scope: &mut v8::PinScope<'_, '_>,
    attr: &str,
) -> (f64, i32) {
    if let (Some(dv), Some(du)) = (get_num(scope, bag, "dv"), get_num(scope, bag, "du")) {
        return (dv, du as i32);
    }
    if attr == "width" || attr == "height" {
        (100.0, 2)
    } else {
        (0.0, 1)
    }
}

fn len_raw(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this_val: Local<'_, v8::Value>,
) -> (f64, i32) {
    let Some(bag) = svg_bag_get(scope, global, this_val) else {
        return (0.0, 1);
    };
    if let Some(lst_o) = get_prop(scope, bag, "lstO")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let idx = get_num(scope, bag, "lstI").unwrap_or(0.0) as usize;
        let toks = len_list_toks(scope, global, lst_o);
        return toks.get(idx).copied().unwrap_or((0.0, 1));
    }
    let attr = get_prop(scope, bag, "attr")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if let Some(el) = get_prop(scope, bag, "el")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let Some(a) = el_get_attr(scope, el, &attr) else {
            return len_default(bag, scope, &attr);
        };
        return parse_svg_len(&a).unwrap_or_else(|| len_default(bag, scope, &attr));
    }
    (
        get_num(scope, bag, "v").unwrap_or(0.0),
        get_num(scope, bag, "u").unwrap_or(1.0) as i32,
    )
}

fn len_is_ro(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this_val: Local<'_, v8::Value>,
) -> bool {
    svg_bag_get(scope, global, this_val)
        .and_then(|b| get_prop(scope, b, "ro"))
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
}

fn len_to_px(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this_val: Local<'_, v8::Value>,
    v: f64,
    u: i32,
) -> Option<f64> {
    if u == 2 {
        let bag = svg_bag_get(scope, global, this_val);
        let no_pct = bag
            .and_then(|b| get_prop(scope, b, "noPct"))
            .map(|x| x.boolean_value(scope))
            .unwrap_or(false);
        if no_pct {
            svg_throw_dom(
                scope,
                "Failed to read the 'value' property from 'SVGLength': Could not resolve relative length.",
                "NotSupportedError",
            );
            return None;
        }
        if let Some(b) = bag {
            let has_el = get_prop(scope, b, "el")
                .map(|x| !x.is_null_or_undefined())
                .unwrap_or(false);
            if has_el {
                let attr = get_prop(scope, b, "attr")
                    .and_then(|x| x.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                return Some(v / 100.0 * pct_base(&attr));
            }
        }
        svg_throw_dom(
            scope,
            "Failed to read the 'value' property from 'SVGLength': Could not resolve relative length.",
            "NotSupportedError",
        );
        return None;
    }
    if u == 3 {
        return Some((v * 16.0) as f32 as f64);
    }
    if u == 4 {
        return Some((v * 8.0) as f32 as f64);
    }
    let factor = pxf(u).unwrap_or(f64::NAN);
    Some((v * factor) as f32 as f64)
}

unsafe extern "C" fn cb_svg_len_unit_type_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let (_, u) = len_raw(scope, global, args.this().into());
    rv.set(v8::Integer::new(scope, u).into());
}

unsafe extern "C" fn cb_svg_len_value_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let (v, u) = len_raw(scope, global, args.this().into());
    if let Some(px) = len_to_px(scope, global, args.this().into(), v, u) {
        rv.set(v8::Number::new(scope, px).into());
    }
}

unsafe extern "C" fn cb_svg_len_value_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this_v: Local<v8::Value> = args.this().into();
    if len_is_ro(scope, global, this_v) {
        svg_throw_dom(
            scope,
            "Failed to set the 'value' property: the object is read-only.",
            "NoModificationAllowedError",
        );
        return;
    }
    let Some(px) = args.get(0).number_value(scope) else {
        return;
    };
    let (v, u) = len_raw(scope, global, this_v);
    let bag = svg_bag_ensure(scope, global, this_v);
    let lst_o = get_prop(scope, bag, "lstO")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(|x| Local::<v8::Object>::try_from(x).ok());
    let el = get_prop(scope, bag, "el")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(|x| Local::<v8::Object>::try_from(x).ok());
    let attr = get_prop(scope, bag, "attr")
        .and_then(|x| x.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let s = if u == 2 && (el.is_some() || lst_o.is_some()) {
        format!("{}%", fmt_num(scope, px / pct_base(&attr) * 100.0))
    } else if u >= 3 && !usuf(u).is_empty() {
        format!("{}{}", fmt_num(scope, px / pxf(u).unwrap_or(1.0)), usuf(u))
    } else {
        fmt_num(scope, px)
    };
    if let Some(lo) = lst_o {
        let idx = get_num(scope, bag, "lstI").unwrap_or(0.0) as usize;
        len_list_set_tok(scope, global, lo, idx, &s);
    } else if let Some(eo) = el {
        el_set_attr(scope, eo, &attr, &s);
    } else {
        let nv = if u == 2 {
            v
        } else {
            px / pxf(u).unwrap_or(1.0)
        };
        set_num(scope, bag, "v", nv);
    }
}

unsafe extern "C" fn cb_svg_len_visu_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let (v, _) = len_raw(scope, global, args.this().into());
    rv.set(v8::Number::new(scope, v).into());
}

unsafe extern "C" fn cb_svg_len_visu_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this_v: Local<v8::Value> = args.this().into();
    if len_is_ro(scope, global, this_v) {
        svg_throw_dom(
            scope,
            "Failed to set the 'valueInSpecifiedUnits' property: the object is read-only.",
            "NoModificationAllowedError",
        );
        return;
    }
    let Some(nv) = args.get(0).number_value(scope) else {
        return;
    };
    let (_, u) = len_raw(scope, global, this_v);
    let bag = svg_bag_ensure(scope, global, this_v);
    let vs = args
        .get(0)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| fmt_num(scope, nv));
    let full = format!("{vs}{}", usuf(u));
    if let Some(lo) = get_prop(scope, bag, "lstO")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
    {
        let idx = get_num(scope, bag, "lstI").unwrap_or(0.0) as usize;
        len_list_set_tok(scope, global, lo, idx, &full);
    } else if let Some(eo) = get_prop(scope, bag, "el")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
    {
        let attr = get_prop(scope, bag, "attr")
            .and_then(|x| x.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        el_set_attr(scope, eo, &attr, &full);
    } else {
        set_num(scope, bag, "v", nv);
    }
}

unsafe extern "C" fn cb_svg_len_vas_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let (v, u) = len_raw(scope, global, args.this().into());
    let s = format!("{}{}", fmt_num(scope, v), usuf(u));
    rv.set(v8_str(scope, &s).into());
}

unsafe extern "C" fn cb_svg_len_vas_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(s_js) = args.get(0).to_string(scope) else {
        return;
    };
    let s = s_js.to_rust_string_lossy(scope);
    let Some((nv, nu)) = parse_svg_len(&s) else {
        svg_throw_syntax(
            scope,
            "Failed to set the 'valueAsString' property from 'SVGLength'.",
        );
        return;
    };
    let global = scope.get_current_context().global(scope);
    let this_v: Local<v8::Value> = args.this().into();
    if len_is_ro(scope, global, this_v) {
        svg_throw_dom(
            scope,
            "Failed to set the value: the object is read-only.",
            "NoModificationAllowedError",
        );
        return;
    }
    let trimmed = s.trim();
    let bag = svg_bag_ensure(scope, global, this_v);
    if let Some(lo) = get_prop(scope, bag, "lstO")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
    {
        let idx = get_num(scope, bag, "lstI").unwrap_or(0.0) as usize;
        len_list_set_tok(scope, global, lo, idx, trimmed);
    } else if let Some(eo) = get_prop(scope, bag, "el")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
    {
        let attr = get_prop(scope, bag, "attr")
            .and_then(|x| x.to_string(scope))
            .map(|st| st.to_rust_string_lossy(scope))
            .unwrap_or_default();
        el_set_attr(scope, eo, &attr, trimmed);
    } else {
        set_num(scope, bag, "v", nv);
        set_num(scope, bag, "u", f64::from(nu));
    }
}

unsafe extern "C" fn cb_svg_len_new_val(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this_v: Local<v8::Value> = args.this().into();
    if len_is_ro(scope, global, this_v) {
        svg_throw_dom(
            scope,
            "Failed to execute 'newValueSpecifiedUnits': the object is read-only.",
            "NoModificationAllowedError",
        );
        return;
    }
    let Some(u_num) = args.get(0).number_value(scope) else {
        return;
    };
    let Some(nv) = args.get(1).number_value(scope) else {
        return;
    };
    let u = u_num as i32;
    let s = format!("{}{}", fmt_num(scope, nv), usuf(u));
    let bag = svg_bag_ensure(scope, global, this_v);
    if let Some(lo) = get_prop(scope, bag, "lstO")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
    {
        let idx = get_num(scope, bag, "lstI").unwrap_or(0.0) as usize;
        len_list_set_tok(scope, global, lo, idx, &s);
    } else if let Some(eo) = get_prop(scope, bag, "el")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
    {
        let attr = get_prop(scope, bag, "attr")
            .and_then(|x| x.to_string(scope))
            .map(|st| st.to_rust_string_lossy(scope))
            .unwrap_or_default();
        el_set_attr(scope, eo, &attr, &s);
    } else {
        set_num(scope, bag, "v", nv);
        set_num(scope, bag, "u", f64::from(u));
    }
}

unsafe extern "C" fn cb_svg_len_convert(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this_v: Local<v8::Value> = args.this().into();
    if len_is_ro(scope, global, this_v) {
        svg_throw_dom(
            scope,
            "Failed to execute 'convertToSpecifiedUnits': the object is read-only.",
            "NoModificationAllowedError",
        );
        return;
    }
    let Some(u2_num) = args.get(0).number_value(scope) else {
        return;
    };
    let u2 = u2_num as i32;
    let (v, u) = len_raw(scope, global, this_v);
    let bag = svg_bag_ensure(scope, global, this_v);
    let el = get_prop(scope, bag, "el")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(|x| Local::<v8::Object>::try_from(x).ok());
    if u == 2 {
        if el.is_some() {
            set_num(scope, bag, "u", f64::from(u2));
        }
        return;
    }
    let Some(px) = len_to_px(scope, global, this_v, v, u) else {
        return;
    };
    let conv = px / pxf(u2).unwrap_or(1.0);
    let s = format!("{}{}", fmt_num(scope, conv), usuf(u2));
    if let Some(lo) = get_prop(scope, bag, "lstO")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
    {
        let idx = get_num(scope, bag, "lstI").unwrap_or(0.0) as usize;
        len_list_set_tok(scope, global, lo, idx, &s);
    } else if let Some(eo) = el {
        let attr = get_prop(scope, bag, "attr")
            .and_then(|x| x.to_string(scope))
            .map(|st| st.to_rust_string_lossy(scope))
            .unwrap_or_default();
        el_set_attr(scope, eo, &attr, &s);
    } else {
        set_num(scope, bag, "v", conv);
        set_num(scope, bag, "u", f64::from(u2));
    }
}

unsafe extern "C" fn cb_mk_svg_length(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let el = Local::<v8::Object>::try_from(args.get(0)).ok();
    let name = if args.get(1).is_null_or_undefined() {
        String::new()
    } else {
        args.get(1)
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default()
    };
    let ro = args.get(2).boolean_value(scope);
    let def = Local::<v8::Array>::try_from(args.get(3))
        .ok()
        .and_then(|arr| {
            let v0 = arr.get_index(scope, 0)?.number_value(scope)?;
            let v1 = arr.get_index(scope, 1)?.int32_value(scope)?;
            Some((v0, v1))
        });
    let no_pct = args.get(4).boolean_value(scope);
    let o = mk_svg_length(scope, global, el, &name, ro, def, no_pct);
    rv.set(o.into());
}

// ---------- SVGAngle --------------------------------------------------------

fn asuf(u: i32) -> &'static str {
    match u {
        2 => "deg",
        3 => "rad",
        4 => "grad",
        _ => "",
    }
}

pub(crate) fn mk_svg_angle<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Option<Local<'_, v8::Object>>,
    attr: Option<&str>,
) -> Local<'s, v8::Object> {
    let o = new_with_proto(scope, global, "SVGAngle");
    let bag = svg_bag_ensure(scope, global, o.into());
    if let Some(e) = el {
        set_prop(scope, bag, "el", e.into());
    }
    if let Some(a) = attr {
        set_str(scope, bag, "attr", a);
    } else {
        set_num(scope, bag, "u", 1.0);
        set_num(scope, bag, "v", 0.0);
    }
    o
}

fn ang_raw(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this_val: Local<'_, v8::Value>,
) -> (f64, i32) {
    let Some(bag) = svg_bag_get(scope, global, this_val) else {
        return (0.0, 1);
    };
    if let Some(el) = get_prop(scope, bag, "el")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
    {
        let attr = get_prop(scope, bag, "attr")
            .and_then(|x| x.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let a = el_get_attr(scope, el, &attr).unwrap_or_default();
        return parse_svg_angle(&a).unwrap_or((0.0, 1));
    }
    (
        get_num(scope, bag, "v").unwrap_or(0.0),
        get_num(scope, bag, "u").unwrap_or(1.0) as i32,
    )
}

fn ang_write(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this_val: Local<'_, v8::Value>,
    v: f64,
    u: i32,
) {
    let bag = svg_bag_ensure(scope, global, this_val);
    if let Some(el) = get_prop(scope, bag, "el")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
    {
        let attr = get_prop(scope, bag, "attr")
            .and_then(|x| x.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let s = format!("{}{}", fmt_num(scope, v), asuf(u));
        el_set_attr(scope, el, &attr, &s);
    } else {
        set_num(scope, bag, "v", v);
        set_num(scope, bag, "u", f64::from(u));
    }
}

unsafe extern "C" fn cb_svg_ang_unit_type_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let (_, u) = ang_raw(scope, global, args.this().into());
    rv.set(v8::Integer::new(scope, u).into());
}

unsafe extern "C" fn cb_svg_ang_value_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let (v, u) = ang_raw(scope, global, args.this().into());
    let deg = match u {
        3 => v * 180.0 / std::f64::consts::PI,
        4 => v * 0.9,
        _ => v,
    };
    rv.set(v8::Number::new(scope, deg).into());
}

unsafe extern "C" fn cb_svg_ang_value_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(deg) = args.get(0).number_value(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let (_, u) = ang_raw(scope, global, args.this().into());
    let conv = match u {
        3 => deg * std::f64::consts::PI / 180.0,
        4 => deg / 0.9,
        _ => deg,
    };
    ang_write(scope, global, args.this().into(), conv, u);
}

unsafe extern "C" fn cb_svg_ang_visu_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let (v, _) = ang_raw(scope, global, args.this().into());
    rv.set(v8::Number::new(scope, v).into());
}

unsafe extern "C" fn cb_svg_ang_visu_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(nv) = args.get(0).number_value(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let (_, u) = ang_raw(scope, global, args.this().into());
    ang_write(scope, global, args.this().into(), nv, u);
}

unsafe extern "C" fn cb_svg_ang_vas_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let (v, u) = ang_raw(scope, global, args.this().into());
    let s = format!("{}{}", fmt_num(scope, v), asuf(u));
    rv.set(v8_str(scope, &s).into());
}

unsafe extern "C" fn cb_svg_ang_vas_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(s_js) = args.get(0).to_string(scope) else {
        return;
    };
    let s = s_js.to_rust_string_lossy(scope);
    let Some((nv, nu)) = parse_svg_angle(&s) else {
        svg_throw_syntax(
            scope,
            "Failed to set the 'valueAsString' property from 'SVGAngle'.",
        );
        return;
    };
    let global = scope.get_current_context().global(scope);
    ang_write(scope, global, args.this().into(), nv, nu);
}

unsafe extern "C" fn cb_svg_ang_new_val(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(u) = args.get(0).number_value(scope) else {
        return;
    };
    let Some(v) = args.get(1).number_value(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    ang_write(scope, global, args.this().into(), v, u as i32);
}

unsafe extern "C" fn cb_svg_ang_convert(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(u2_n) = args.get(0).number_value(scope) else {
        return;
    };
    let u2 = u2_n as i32;
    let global = scope.get_current_context().global(scope);
    let (v, u) = ang_raw(scope, global, args.this().into());
    let deg = match u {
        3 => v * 180.0 / std::f64::consts::PI,
        4 => v * 0.9,
        _ => v,
    };
    let conv = match u2 {
        3 => deg * std::f64::consts::PI / 180.0,
        4 => deg / 0.9,
        _ => deg,
    };
    ang_write(scope, global, args.this().into(), conv, u2);
}

unsafe extern "C" fn cb_mk_svg_angle(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    rv.set(mk_svg_angle(scope, global, None, None).into());
}

unsafe extern "C" fn cb_mk_svg_angle_attach(info: *const FunctionCallbackInfo) {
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
    rv.set(mk_svg_angle(scope, global, el, Some(&attr)).into());
}

// ---------- SVGNumber & SVGRect ---------------------------------------------

pub(crate) fn mk_svg_number<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let o = new_with_proto(scope, global, "SVGNumber");
    let bag = svg_bag_ensure(scope, global, o.into());
    set_num(scope, bag, "v", 0.0);
    o
}

unsafe extern "C" fn cb_svg_num_value_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let v = if let Some(bag) = svg_bag_get(scope, global, args.this().into()) {
        if let Some(lo) = get_prop(scope, bag, "lstO")
            .filter(|x| !x.is_null_or_undefined())
            .and_then(|x| Local::<v8::Object>::try_from(x).ok())
        {
            let idx = get_num(scope, bag, "lstI").unwrap_or(0.0) as usize;
            num_list_toks(scope, global, lo)
                .get(idx)
                .copied()
                .unwrap_or(0.0)
        } else {
            let n = get_num(scope, bag, "v").unwrap_or(0.0);
            if n == 0.0 || n.is_nan() {
                0.0
            } else {
                n
            }
        }
    } else {
        0.0
    };
    rv.set(v8::Number::new(scope, v).into());
}

unsafe extern "C" fn cb_svg_num_value_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(nv) = args.get(0).number_value(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    if let Some(lo) = get_prop(scope, bag, "lstO")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
    {
        let idx = get_num(scope, bag, "lstI").unwrap_or(0.0) as usize;
        num_list_set_tok(scope, global, lo, idx, nv);
    } else {
        set_num(scope, bag, "v", nv);
    }
}

unsafe extern "C" fn cb_mk_svg_number(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    rv.set(mk_svg_number(scope, global).into());
}

// ---------- Installer -------------------------------------------------------

pub(crate) fn install_hidden_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) {
    if let Some(f) = make_native_fn(scope, cb, "", 0, data) {
        install_hidden_val(scope, global, name, f.into());
    }
}

pub(crate) fn install_svg_values(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if let Some(wm) = new_weak_map(scope, global) {
        install_hidden_val(scope, global, "__diting_svg_wm", wm.into());
    }

    if let Some((_, p)) = svg_proto(scope, global, "SVGLength") {
        svg_dacc(scope, p, "unitType", cb_svg_len_unit_type_get, None, None);
        svg_dacc(
            scope,
            p,
            "value",
            cb_svg_len_value_get,
            Some(cb_svg_len_value_set),
            None,
        );
        svg_dacc(
            scope,
            p,
            "valueInSpecifiedUnits",
            cb_svg_len_visu_get,
            Some(cb_svg_len_visu_set),
            None,
        );
        svg_dacc(
            scope,
            p,
            "valueAsString",
            cb_svg_len_vas_get,
            Some(cb_svg_len_vas_set),
            None,
        );
        svg_dmth(
            scope,
            p,
            "newValueSpecifiedUnits",
            2,
            cb_svg_len_new_val,
            None,
        );
        svg_dmth(
            scope,
            p,
            "convertToSpecifiedUnits",
            1,
            cb_svg_len_convert,
            None,
        );
        install_hidden_fn(scope, global, "__diting_svgLength", cb_mk_svg_length, None);
    }

    if let Some((_, p)) = svg_proto(scope, global, "SVGAngle") {
        svg_dacc(scope, p, "unitType", cb_svg_ang_unit_type_get, None, None);
        svg_dacc(
            scope,
            p,
            "value",
            cb_svg_ang_value_get,
            Some(cb_svg_ang_value_set),
            None,
        );
        svg_dacc(
            scope,
            p,
            "valueInSpecifiedUnits",
            cb_svg_ang_visu_get,
            Some(cb_svg_ang_visu_set),
            None,
        );
        svg_dacc(
            scope,
            p,
            "valueAsString",
            cb_svg_ang_vas_get,
            Some(cb_svg_ang_vas_set),
            None,
        );
        svg_dmth(
            scope,
            p,
            "newValueSpecifiedUnits",
            2,
            cb_svg_ang_new_val,
            None,
        );
        svg_dmth(
            scope,
            p,
            "convertToSpecifiedUnits",
            1,
            cb_svg_ang_convert,
            None,
        );
        install_hidden_fn(scope, global, "__diting_svgAngle", cb_mk_svg_angle, None);
        install_hidden_fn(
            scope,
            global,
            "__diting_svgAngleAttach",
            cb_mk_svg_angle_attach,
            None,
        );
    }

    if let Some((_, p)) = svg_proto(scope, global, "SVGNumber") {
        svg_dacc(
            scope,
            p,
            "value",
            cb_svg_num_value_get,
            Some(cb_svg_num_value_set),
            None,
        );
        install_hidden_fn(scope, global, "__diting_svgNumber", cb_mk_svg_number, None);
    }

    super::svg_geom_d1q::install_svg_geom(scope, global);
}
